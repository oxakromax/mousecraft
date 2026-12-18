//! Linux backend: evdev grab + uinput injection + KWin active-window script.
//! See docs/ARCHITECTURE.md, "Linux backend".

mod kwin;
mod translate;

use std::collections::BTreeSet;
use std::io;
use std::mem::MaybeUninit;
use std::os::fd::{AsFd, OwnedFd};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex, MutexGuard};

use evdev::uinput::VirtualDevice;
use evdev::{AttributeSet, Device, EventType, InputEvent, KeyCode, MiscCode, RelativeAxisCode};
use mousecraft_core::{
    Button, Disposition, InputEvent as McInput, OutputEvent, Timestamp, WheelAxis,
};
use rustix::buffer::spare_capacity;
use rustix::event::{EventfdFlags, epoll, eventfd};
use rustix::fs::inotify;
use rustix::io::Errno;
use rustix::time::{
    ClockId, Itimerspec, TimerfdClockId, TimerfdFlags, TimerfdTimerFlags, Timespec, clock_gettime,
    timerfd_create, timerfd_settime,
};

use crate::{BackendStatus, Control, DeviceDescriptor, Hooks, PlatformError};

use translate::{
    FrameSplitter, VIRTUAL_PREFIX, WheelOutputAcc, WheelRole, all_evdev_keys, button_from_evdev,
    button_to_evdev, classic_wheel_delta, classify_wheel_events, device_is_eligible,
    is_own_virtual_name, is_syn_report, key_to_evdev, keys_look_like_keyboard,
};

const INPUT_DIR: &str = "/dev/input";
const RULES_NOTE: &str =
    "install packaging/linux/70-mousecraft.rules and reload udev rules so uaccess applies";

const TOKEN_WAKE: u64 = 0;
const TOKEN_TIMER: u64 = 1;
const TOKEN_INOTIFY: u64 = 2;
const TOKEN_DEVICE_BASE: u64 = 0x1000;

fn now_micros() -> u64 {
    let ts = clock_gettime(ClockId::Monotonic);
    let secs = if ts.tv_sec > 0 { ts.tv_sec as u64 } else { 0 };
    let nsecs = if ts.tv_nsec > 0 { ts.tv_nsec as u64 } else { 0 };
    secs.saturating_mul(1_000_000).saturating_add(nsecs / 1_000)
}

fn now_timestamp() -> Timestamp {
    Timestamp::from_micros(now_micros())
}

fn lock_hooks(hooks: &Arc<Mutex<dyn Hooks>>) -> MutexGuard<'_, dyn Hooks> {
    hooks
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn lock_state(shared: &Shared) -> MutexGuard<'_, SharedState> {
    shared
        .state
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[derive(Default)]
struct SharedState {
    pending_inject: Vec<OutputEvent>,
    pending_active: Vec<kwin::RawActiveWindow>,
    refresh: bool,
    shutdown: bool,
    status: BackendStatus,
    devices: Vec<DeviceDescriptor>,
}

struct Shared {
    wake_fd: OwnedFd,
    state: Mutex<SharedState>,
}

impl Shared {
    fn wake(&self) {
        let one = 1u64.to_ne_bytes();
        let _ = rustix::io::write(&self.wake_fd, &one);
    }

    fn warn(&self, message: String) {
        let mut state = lock_state(self);
        if !state.status.warnings.contains(&message) {
            state.status.warnings.push(message);
        }
    }
}

struct ControlHandle {
    shared: Arc<Shared>,
}

impl Control for ControlHandle {
    fn refresh_devices(&self) {
        lock_state(&self.shared).refresh = true;
        self.shared.wake();
    }

    fn inject(&self, events: Vec<OutputEvent>) {
        if events.is_empty() {
            return;
        }
        lock_state(&self.shared).pending_inject.extend(events);
        self.shared.wake();
    }

    fn wake(&self) {
        self.shared.wake();
    }

    fn status(&self) -> BackendStatus {
        lock_state(&self.shared).status.clone()
    }

    fn list_devices(&self) -> Vec<DeviceDescriptor> {
        lock_state(&self.shared).devices.clone()
    }

    fn shutdown(&self) {
        lock_state(&self.shared).shutdown = true;
        self.shared.wake();
    }
}

struct SharedActiveSink {
    shared: Arc<Shared>,
}

impl kwin::ActiveWindowSink for SharedActiveSink {
    fn active_window(&self, event: kwin::RawActiveWindow) {
        lock_state(&self.shared).pending_active.push(event);
        self.shared.wake();
    }
}

struct GrabbedDevice {
    id: u64,
    path: PathBuf,
    desc: DeviceDescriptor,
    dev: Device,
    clone: VirtualDevice,
    frames: FrameSplitter,
    held: BTreeSet<Button>,
    wheel_out: WheelOutputAcc,
}

struct Backend {
    hooks: Arc<Mutex<dyn Hooks>>,
    shared: Arc<Shared>,
    epoll: OwnedFd,
    timer_fd: OwnedFd,
    inotify: Option<OwnedFd>,
    devices: Vec<GrabbedDevice>,
    next_device_id: u64,
    keyboard: Option<VirtualDevice>,
    mouse_batch: Vec<InputEvent>,
    mouse_batch_target: Option<u64>,
    key_batch: Vec<InputEvent>,
    app_detection: Option<kwin::AppDetection>,
}

struct Candidate {
    path: PathBuf,
    desc: DeviceDescriptor,
    keyboard: bool,
    device: Option<Device>,
}

/// Start the backend. `on_ready` receives the [`Control`] handle before the loop
/// starts. Blocks until `Control::shutdown`.
pub fn run(
    hooks: Arc<Mutex<dyn Hooks>>,
    on_ready: Box<dyn FnOnce(Arc<dyn Control>) + Send>,
) -> Result<(), PlatformError> {
    let wake_fd = eventfd(0, EventfdFlags::NONBLOCK | EventfdFlags::CLOEXEC)
        .map_err(|e| PlatformError::Io(io::Error::from(e)))?;
    let shared = Arc::new(Shared {
        wake_fd,
        state: Mutex::new(SharedState::default()),
    });

    let epoll_fd = epoll::create(epoll::CreateFlags::CLOEXEC)
        .map_err(|e| PlatformError::Io(io::Error::from(e)))?;
    let timer_fd = timerfd_create(
        TimerfdClockId::Monotonic,
        TimerfdFlags::NONBLOCK | TimerfdFlags::CLOEXEC,
    )
    .map_err(|e| PlatformError::Io(io::Error::from(e)))?;

    epoll::add(
        &epoll_fd,
        &shared.wake_fd,
        epoll::EventData::new_u64(TOKEN_WAKE),
        epoll::EventFlags::IN,
    )
    .map_err(|e| PlatformError::Io(io::Error::from(e)))?;
    epoll::add(
        &epoll_fd,
        &timer_fd,
        epoll::EventData::new_u64(TOKEN_TIMER),
        epoll::EventFlags::IN,
    )
    .map_err(|e| PlatformError::Io(io::Error::from(e)))?;

    let mut backend = Backend {
        hooks,
        shared: shared.clone(),
        epoll: epoll_fd,
        timer_fd,
        inotify: None,
        devices: Vec::new(),
        next_device_id: 1,
        keyboard: None,
        mouse_batch: Vec::new(),
        mouse_batch_target: None,
        key_batch: Vec::new(),
        app_detection: None,
    };

    match setup_inotify() {
        Ok(fd) => {
            if let Err(e) = epoll::add(
                &backend.epoll,
                &fd,
                epoll::EventData::new_u64(TOKEN_INOTIFY),
                epoll::EventFlags::IN,
            ) {
                backend.shared.warn(format!(
                    "cannot watch /dev/input for hotplug ({e}); devices are only rescanned on refresh"
                ));
            } else {
                backend.inotify = Some(fd);
            }
        }
        Err(e) => {
            backend.shared.warn(format!(
                "cannot watch /dev/input for hotplug ({e}); devices are only rescanned on refresh"
            ));
        }
    }

    backend.ensure_keyboard();

    if kwin::disabled_by_env() {
        backend.shared.warn(
            "app detection disabled by MOUSECRAFT_DISABLE_APP_DETECTION; per-app profiles are disabled"
                .to_string(),
        );
    } else if !kwin::desktop_is_kde() {
        backend.shared.warn(
            "not running in KDE Plasma; per-app profiles are disabled (app_detection = false)"
                .to_string(),
        );
    } else {
        let sink: Arc<dyn kwin::ActiveWindowSink> = Arc::new(SharedActiveSink {
            shared: shared.clone(),
        });
        match kwin::start(sink) {
            Ok(detection) => {
                backend.app_detection = Some(detection);
                lock_state(&backend.shared).status.app_detection = true;
            }
            Err(message) => backend.shared.warn(message),
        }
    }

    backend.reconcile();
    backend.sync_deadline(backend.primary_id());
    backend.flush_batches();

    let control: Arc<dyn Control> = Arc::new(ControlHandle {
        shared: shared.clone(),
    });
    on_ready(control);

    backend.event_loop()?;
    backend.cleanup();
    Ok(())
}

fn setup_inotify() -> io::Result<OwnedFd> {
    let fd = inotify::init(inotify::CreateFlags::NONBLOCK | inotify::CreateFlags::CLOEXEC)
        .map_err(io::Error::from)?;
    inotify::add_watch(
        &fd,
        INPUT_DIR,
        inotify::WatchFlags::CREATE
            | inotify::WatchFlags::DELETE
            | inotify::WatchFlags::ATTRIB
            | inotify::WatchFlags::MOVED_TO
            | inotify::WatchFlags::MOVED_FROM,
    )
    .map_err(io::Error::from)?;
    Ok(fd)
}

impl Backend {
    fn primary_id(&self) -> Option<u64> {
        self.devices.first().map(|d| d.id)
    }

    fn device_index(&self, id: u64) -> Option<usize> {
        self.devices.iter().position(|d| d.id == id)
    }

    fn resolve_target(&self, target: Option<u64>) -> Option<u64> {
        if let Some(id) = target
            && self.device_index(id).is_some()
        {
            return Some(id);
        }
        self.primary_id()
    }

    fn ensure_keyboard(&mut self) {
        if self.keyboard.is_some() {
            return;
        }
        let mut keys = AttributeSet::<KeyCode>::new();
        for key in all_evdev_keys() {
            keys.insert(key);
        }
        let name = format!("{VIRTUAL_PREFIX} keyboard");
        let result = VirtualDevice::builder()
            .and_then(|b| b.name(&name).with_keys(&keys))
            .and_then(|b| b.build());
        match result {
            Ok(kb) => self.keyboard = Some(kb),
            Err(e) if e.kind() == io::ErrorKind::PermissionDenied => self.shared.warn(format!(
                "permission denied opening /dev/uinput; {RULES_NOTE} (/dev/uinput needs uaccess)"
            )),
            Err(e) => {
                log::warn!("cannot create virtual keyboard on /dev/uinput: {e}");
                self.shared.warn(format!(
                    "cannot create virtual keyboard on /dev/uinput: {e}; {RULES_NOTE}"
                ));
            }
        }
    }

    fn publish_devices(&self, descriptors: Vec<DeviceDescriptor>) {
        let mut state = lock_state(&self.shared);
        state.devices = descriptors;
        state.status.grabbed_devices = self.devices.iter().map(|d| d.desc.name.clone()).collect();
    }

    fn remove_shared_device(&mut self, path: &Path) {
        let mut state = lock_state(&self.shared);
        state.devices.retain(|d| d.path != path.to_string_lossy());
        state.status.grabbed_devices = self.devices.iter().map(|d| d.desc.name.clone()).collect();
    }

    fn wants(&self, descriptor: &DeviceDescriptor) -> bool {
        let hooks = lock_hooks(&self.hooks);
        hooks.wants_device(descriptor)
    }

    fn reconcile(&mut self) {
        let mut candidates = enumerate_candidates();
        let descriptors: Vec<DeviceDescriptor> = candidates
            .iter()
            .filter(|c| !is_own_virtual_name(&c.desc.name))
            .map(|c| c.desc.clone())
            .collect();

        // Release grabbed devices that vanished, stopped being eligible, or are no
        // longer wanted by the hooks.
        let mut i = 0;
        while i < self.devices.len() {
            let path = self.devices[i].path.clone();
            let keep = candidates.iter().find(|c| c.path == path).is_some_and(|c| {
                !is_own_virtual_name(&c.desc.name)
                    && self.wants(&c.desc)
                    && device_is_eligible(&c.desc, c.keyboard)
            });
            if keep {
                i += 1;
            } else {
                self.release_device_at(i, "device removed or no longer wanted");
            }
        }

        for candidate in candidates.drain(..) {
            if self.devices.iter().any(|d| d.path == candidate.path) {
                continue;
            }
            if is_own_virtual_name(&candidate.desc.name) {
                continue;
            }
            if !self.wants(&candidate.desc) {
                continue;
            }
            if !device_is_eligible(&candidate.desc, candidate.keyboard) {
                continue;
            }
            self.grab_candidate(candidate);
        }
        self.publish_devices(descriptors);
    }

    fn grab_candidate(&mut self, candidate: Candidate) -> bool {
        let Candidate {
            path,
            desc,
            mut device,
            ..
        } = candidate;

        let mut dev = match device.take() {
            Some(dev) => dev,
            None => match Device::open(&path) {
                Ok(dev) => dev,
                Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
                    self.shared.warn(format!(
                        "permission denied opening {}; {RULES_NOTE}",
                        path.display()
                    ));
                    return false;
                }
                Err(e) => {
                    log::debug!("cannot open {}: {e}", path.display());
                    return false;
                }
            },
        };

        let clone = match create_clone(&dev, &desc.name) {
            Ok(clone) => clone,
            Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
                self.shared.warn(format!(
                    "permission denied creating a uinput clone for {}; {RULES_NOTE}",
                    desc.name
                ));
                return false;
            }
            Err(e) => {
                log::warn!("cannot create uinput clone for {}: {e}", desc.name);
                self.shared
                    .warn(format!("cannot create uinput clone for {}: {e}", desc.name));
                return false;
            }
        };

        if let Err(e) = dev.set_nonblocking(true) {
            log::warn!("cannot set {} nonblocking: {e}", path.display());
            return false;
        }
        if let Err(e) = dev.grab() {
            if e.kind() == io::ErrorKind::PermissionDenied {
                self.shared.warn(format!(
                    "permission denied grabbing {}; {RULES_NOTE}",
                    path.display()
                ));
            } else {
                log::warn!("cannot grab {}: {e}", path.display());
            }
            return false;
        }

        let id = self.next_device_id;
        self.next_device_id += 1;
        let token = TOKEN_DEVICE_BASE + id;
        if let Err(e) = epoll::add(
            &self.epoll,
            &dev,
            epoll::EventData::new_u64(token),
            epoll::EventFlags::IN,
        ) {
            log::warn!("cannot watch {}: {e}", path.display());
            let _ = dev.ungrab();
            return false;
        }

        log::info!("grabbed {} ({})", desc.name, path.display());
        self.devices.push(GrabbedDevice {
            id,
            path,
            desc,
            dev,
            clone,
            frames: FrameSplitter::new(),
            held: BTreeSet::new(),
            wheel_out: WheelOutputAcc::default(),
        });
        true
    }

    fn release_device_at(&mut self, idx: usize, reason: &str) {
        let id = self.devices[idx].id;
        let path = self.devices[idx].path.clone();
        let name = self.devices[idx].desc.name.clone();
        let _ = epoll::delete(&self.epoll, &self.devices[idx].dev);

        let held: Vec<Button> = std::mem::take(&mut self.devices[idx].held)
            .into_iter()
            .collect();
        for button in held {
            let now = now_timestamp();
            let (disposition, outputs) = {
                let mut hooks = lock_hooks(&self.hooks);
                hooks.on_input(McInput::ButtonUp(button), now)
            };
            if disposition == Disposition::Pass
                && let Some(code) = button_to_evdev(button)
            {
                self.push_mouse_event_to(id, InputEvent::new(EventType::KEY.0, code.0, 0));
            }
            self.apply_outputs(outputs, Some(id));
            self.sync_deadline(Some(id));
        }
        self.flush_batches();

        let mut removed = self.devices.remove(idx);
        log::info!("released {} ({})", name, reason);
        let _ = removed.dev.ungrab();
        self.remove_shared_device(&path);
    }

    fn event_loop(&mut self) -> Result<(), PlatformError> {
        let mut events: Vec<epoll::Event> = Vec::with_capacity(32);
        loop {
            if self.handle_shared_actions() {
                break;
            }
            events.clear();
            let n = epoll::wait(&self.epoll, spare_capacity(&mut events), None)
                .map_err(|e| PlatformError::Io(io::Error::from(e)))?;
            let tokens: Vec<u64> = events.iter().take(n).map(|e| e.data.u64()).collect();

            let mut stop = false;
            for token in tokens {
                match token {
                    TOKEN_WAKE => {
                        clear_fd(&self.shared.wake_fd);
                    }
                    TOKEN_TIMER => {
                        clear_fd(&self.timer_fd);
                    }
                    TOKEN_INOTIFY => {
                        self.drain_inotify();
                        self.reconcile();
                    }
                    token if token >= TOKEN_DEVICE_BASE => {
                        let id = token - TOKEN_DEVICE_BASE;
                        if let Some(idx) = self.device_index(id) {
                            self.handle_device_readable(idx);
                        }
                    }
                    _ => {}
                }
                if self.handle_shared_actions() {
                    stop = true;
                    break;
                }
            }
            if stop {
                break;
            }
            let target = self.primary_id();
            self.sync_deadline(target);
            self.flush_batches();
        }
        Ok(())
    }

    /// Drain commands queued by [`Control`] and D-Bus callbacks. Returns true on shutdown.
    fn handle_shared_actions(&mut self) -> bool {
        let (inject, active, refresh, shutdown) = {
            let mut state = lock_state(&self.shared);
            (
                std::mem::take(&mut state.pending_inject),
                std::mem::take(&mut state.pending_active),
                std::mem::take(&mut state.refresh),
                state.shutdown,
            )
        };

        if !inject.is_empty() {
            self.apply_outputs(inject, None);
            self.flush_batches();
        }
        if shutdown {
            return true;
        }

        for raw in active {
            let app = kwin::app_info_from_event(&raw);
            let now = now_timestamp();
            let outputs = {
                let mut hooks = lock_hooks(&self.hooks);
                hooks.on_active_app(app, now)
            };
            self.apply_outputs(outputs, None);
            self.flush_batches();
            let target = self.primary_id();
            self.sync_deadline(target);
            self.flush_batches();
        }

        if refresh {
            self.reconcile();
        }

        // Control::wake only wakes this loop to re-read next_deadline.
        let target = self.primary_id();
        self.sync_deadline(target);
        self.flush_batches();
        false
    }

    fn drain_inotify(&mut self) {
        let Some(fd) = self.inotify.as_ref() else {
            return;
        };
        let mut buf = [MaybeUninit::<u8>::uninit(); 4096];
        let mut reader = inotify::Reader::new(fd, &mut buf);
        loop {
            match reader.next() {
                Ok(_) => continue,
                Err(e) if e == Errno::AGAIN || e == Errno::WOULDBLOCK => break,
                Err(_) => break,
            }
        }
    }

    fn handle_device_readable(&mut self, idx: usize) {
        loop {
            let result = {
                let dev = &mut self.devices[idx].dev;
                match dev.fetch_events() {
                    Ok(iter) => Ok(iter.collect::<Vec<_>>()),
                    Err(e) => Err(e),
                }
            };
            match result {
                Ok(events) => {
                    if events.is_empty() {
                        break;
                    }
                    let frames = self.devices[idx].frames.push(events);
                    for frame in frames {
                        // Processing a frame never removes devices.
                        self.process_frame(idx, frame);
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock || e.raw_os_error() == Some(11) => {
                    break;
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => {
                    log::warn!("read failed on {}: {e}", self.devices[idx].path.display());
                    self.release_device_at(idx, "read error / device disappeared");
                    return;
                }
            }
        }
    }

    fn process_frame(&mut self, idx: usize, frame: Vec<InputEvent>) {
        let target_id = self.devices[idx].id;

        let roles = classify_wheel_events(&frame);
        let mut hi_disposition: [Option<Disposition>; 2] = [None, None];
        let mut deferred_low: Vec<(InputEvent, WheelAxis)> = Vec::new();

        for (event, role) in frame.into_iter().zip(roles) {
            match role {
                WheelRole::HiRes(axis) => {
                    let delta = event.value();
                    let now = now_timestamp();
                    let (disposition, outputs) = {
                        let mut hooks = lock_hooks(&self.hooks);
                        hooks.on_input(McInput::Wheel { axis, delta }, now)
                    };
                    hi_disposition[axis_idx(axis)] = Some(disposition);
                    if disposition == Disposition::Pass {
                        self.push_mouse_event_to(target_id, event);
                    }
                    self.apply_outputs(outputs, Some(target_id));
                    self.sync_deadline(Some(target_id));
                }
                WheelRole::PairedLowRes(axis) => {
                    if let Some(disposition) = hi_disposition[axis_idx(axis)] {
                        if disposition == Disposition::Pass {
                            self.push_mouse_event_to(target_id, event);
                        }
                    } else {
                        deferred_low.push((event, axis));
                    }
                }
                WheelRole::ClassicLowRes(axis) => {
                    let delta = classic_wheel_delta(event.value());
                    let now = now_timestamp();
                    let (disposition, outputs) = {
                        let mut hooks = lock_hooks(&self.hooks);
                        hooks.on_input(McInput::Wheel { axis, delta }, now)
                    };
                    if disposition == Disposition::Pass {
                        self.push_mouse_event_to(target_id, event);
                    }
                    self.apply_outputs(outputs, Some(target_id));
                    self.sync_deadline(Some(target_id));
                }
                WheelRole::Other => match event.event_type() {
                    EventType::SYNCHRONIZATION => {
                        if is_syn_report(&event) {
                            continue;
                        }
                        self.push_mouse_event_to(target_id, event);
                    }
                    EventType::KEY => {
                        let Some(button) = button_from_evdev(event.code()) else {
                            self.push_mouse_event_to(target_id, event);
                            continue;
                        };
                        let value = event.value();
                        if value != 0 && value != 1 {
                            self.push_mouse_event_to(target_id, event);
                            continue;
                        }
                        let input = if value == 1 {
                            self.devices[idx].held.insert(button);
                            McInput::ButtonDown(button)
                        } else {
                            self.devices[idx].held.remove(&button);
                            McInput::ButtonUp(button)
                        };
                        let now = now_timestamp();
                        let (disposition, outputs) = {
                            let mut hooks = lock_hooks(&self.hooks);
                            hooks.on_input(input, now)
                        };
                        if disposition == Disposition::Pass {
                            self.push_mouse_event_to(target_id, event);
                        }
                        self.apply_outputs(outputs, Some(target_id));
                        self.sync_deadline(Some(target_id));
                    }
                    _ => self.push_mouse_event_to(target_id, event),
                },
            }
        }

        for (event, axis) in deferred_low {
            if hi_disposition[axis_idx(axis)] == Some(Disposition::Pass) {
                self.push_mouse_event_to(target_id, event);
            }
        }
        self.flush_batches();
    }

    fn sync_deadline(&mut self, target: Option<u64>) {
        let mut previous: Option<Timestamp> = None;
        loop {
            let deadline = {
                let hooks = lock_hooks(&self.hooks);
                hooks.next_deadline()
            };
            let now = now_timestamp();
            match deadline {
                Some(deadline) if deadline <= now => {
                    if previous == Some(deadline) {
                        // The engine did not advance its deadline; avoid spinning.
                        self.arm_timer(Some(now.plus_micros(1_000)));
                        return;
                    }
                    let outputs = {
                        let mut hooks = lock_hooks(&self.hooks);
                        hooks.on_tick(now)
                    };
                    self.apply_outputs(outputs, target);
                    previous = Some(deadline);
                }
                Some(deadline) => {
                    self.arm_timer(Some(deadline));
                    return;
                }
                None => {
                    self.arm_timer(None);
                    return;
                }
            }
        }
    }

    fn arm_timer(&self, deadline: Option<Timestamp>) {
        let spec = match deadline {
            Some(deadline) => {
                let now = now_micros();
                let wait_us = deadline.as_micros().saturating_sub(now).max(1);
                Itimerspec {
                    it_interval: Timespec {
                        tv_sec: 0,
                        tv_nsec: 0,
                    },
                    it_value: Timespec {
                        tv_sec: (wait_us / 1_000_000) as _,
                        tv_nsec: ((wait_us % 1_000_000) * 1_000) as _,
                    },
                }
            }
            None => Itimerspec {
                it_interval: Timespec {
                    tv_sec: 0,
                    tv_nsec: 0,
                },
                it_value: Timespec {
                    tv_sec: 0,
                    tv_nsec: 0,
                },
            },
        };
        if let Err(e) = timerfd_settime(&self.timer_fd, TimerfdTimerFlags::empty(), &spec) {
            log::warn!("timerfd_settime failed: {e}");
        }
    }

    fn push_mouse_event_to(&mut self, target_id: u64, event: InputEvent) {
        if self.mouse_batch_target != Some(target_id) {
            if !self.mouse_batch.is_empty() {
                self.flush_mouse_batch();
            }
            self.mouse_batch_target = Some(target_id);
        }
        self.mouse_batch.push(event);
    }

    fn apply_outputs(&mut self, outputs: Vec<OutputEvent>, target: Option<u64>) {
        for output in outputs {
            self.apply_output(output, target);
        }
    }

    fn apply_output(&mut self, output: OutputEvent, target: Option<u64>) {
        match output {
            OutputEvent::Button { button, pressed } => {
                let Some(code) = button_to_evdev(button) else {
                    return;
                };
                let Some(id) = self.resolve_target(target) else {
                    return;
                };
                let event = InputEvent::new(EventType::KEY.0, code.0, i32::from(pressed));
                self.push_mouse_event_to(id, event);
            }
            OutputEvent::Key { key, pressed } => {
                let code = key_to_evdev(key);
                self.key_batch.push(InputEvent::new(
                    EventType::KEY.0,
                    code.0,
                    i32::from(pressed),
                ));
            }
            OutputEvent::Wheel { axis, delta } => {
                let Some(id) = self.resolve_target(target) else {
                    return;
                };
                let Some(idx) = self.device_index(id) else {
                    return;
                };
                let hi =
                    InputEvent::new(EventType::RELATIVE.0, translate::hi_res_rel(axis).0, delta);
                let notches = self.devices[idx].wheel_out.push(axis, delta);
                self.push_mouse_event_to(id, hi);
                for notch in notches {
                    let low = InputEvent::new(
                        EventType::RELATIVE.0,
                        translate::low_res_rel(axis).0,
                        notch,
                    );
                    self.push_mouse_event_to(id, low);
                }
            }
            OutputEvent::Spawn { argv } => spawn_detached(&argv),
        }
    }

    fn flush_batches(&mut self) {
        self.flush_mouse_batch();
        self.flush_key_batch();
    }

    fn flush_mouse_batch(&mut self) {
        if self.mouse_batch.is_empty() {
            self.mouse_batch_target = None;
            return;
        }
        let events = std::mem::take(&mut self.mouse_batch);
        let target = self.mouse_batch_target.take();
        let idx = target
            .and_then(|id| self.device_index(id))
            .or(self.devices.first().map(|_| 0));
        if let Some(idx) = idx
            && let Err(e) = self.devices[idx].clone.emit(&events)
        {
            log::warn!(
                "failed to inject mouse events into clone of {}: {e}",
                self.devices[idx].desc.name
            );
        }
    }

    fn flush_key_batch(&mut self) {
        if self.key_batch.is_empty() {
            return;
        }
        if self.keyboard.is_none() {
            self.ensure_keyboard();
        }
        let events = std::mem::take(&mut self.key_batch);
        if let Some(keyboard) = self.keyboard.as_mut()
            && let Err(e) = keyboard.emit(&events)
        {
            log::warn!("failed to inject keyboard events: {e}");
        }
    }

    fn cleanup(&mut self) {
        while !self.devices.is_empty() {
            let last = self.devices.len() - 1;
            self.release_device_at(last, "shutdown");
        }
        self.flush_batches();
        if let Some(detection) = self.app_detection.take() {
            detection.shutdown();
        }
        self.inotify.take();
        self.keyboard.take();
    }
}

fn axis_idx(axis: WheelAxis) -> usize {
    match axis {
        WheelAxis::Vertical => 0,
        WheelAxis::Horizontal => 1,
    }
}

fn clear_fd(fd: &impl AsFd) {
    let mut buf = [0u8; 8];
    let _ = rustix::io::read(fd, &mut buf[..]);
}

fn spawn_detached(argv: &[String]) {
    let Some((program, args)) = argv.split_first() else {
        return;
    };
    let mut command = Command::new(program);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    use std::os::unix::process::CommandExt;
    command.process_group(0);
    match command.spawn() {
        Ok(mut child) => {
            std::thread::spawn(move || {
                let _ = child.wait();
            });
        }
        Err(e) => log::warn!("cannot spawn {program:?}: {e}"),
    }
}

fn create_clone(device: &Device, name: &str) -> io::Result<VirtualDevice> {
    let mut keys = AttributeSet::<KeyCode>::new();
    if let Some(source) = device.supported_keys() {
        for key in source.iter() {
            keys.insert(key);
        }
    }
    for key in translate::POINTER_BUTTONS {
        keys.insert(key);
    }

    let mut axes = AttributeSet::<RelativeAxisCode>::new();
    if let Some(source) = device.supported_relative_axes() {
        for axis in source.iter() {
            axes.insert(axis);
        }
    }
    for axis in translate::WHEEL_AXES {
        axes.insert(axis);
    }

    let clone_name = format!("{VIRTUAL_PREFIX} {name}");
    let mut builder = VirtualDevice::builder()?
        .name(&clone_name)
        .input_id(device.input_id())
        .with_keys(&keys)?
        .with_relative_axes(&axes)?;

    if let Some(misc) = device.misc_properties() {
        let mut misc_set = AttributeSet::<MiscCode>::new();
        for code in misc.iter() {
            misc_set.insert(code);
        }
        if misc_set.iter().next().is_some() {
            builder = builder.with_msc(&misc_set)?;
        }
    }

    builder.build()
}

fn read_sysfs_trimmed(path: &Path) -> Option<String> {
    std::fs::read_to_string(path)
        .ok()
        .map(|s| s.trim().to_string())
}

fn read_sysfs_hex_u16(path: &Path) -> Option<u16> {
    let text = read_sysfs_trimmed(path)?;
    let text = text.trim_start_matches("0x");
    u16::from_str_radix(text, 16).ok()
}

fn bitmap_has(text: &str, bit: u16) -> bool {
    let words: Vec<u64> = text
        .split_whitespace()
        .filter_map(|word| u64::from_str_radix(word, 16).ok())
        .collect();
    if words.is_empty() {
        return false;
    }
    let word_bits = usize::BITS as usize;
    let word_idx = usize::from(bit) / word_bits;
    if word_idx >= words.len() {
        return false;
    }
    let word = words[words.len() - 1 - word_idx];
    let bit_in_word = usize::from(bit) % word_bits;
    (word >> bit_in_word) & 1 != 0
}

fn sysfs_metadata(event_path: &Path) -> Option<(DeviceDescriptor, bool)> {
    let file_name = event_path.file_name()?.to_str()?;
    let dir = Path::new("/sys/class/input").join(file_name).join("device");
    let name = read_sysfs_trimmed(&dir.join("name"))?;
    let keys = std::fs::read_to_string(dir.join("capabilities/key")).unwrap_or_default();
    let rels = std::fs::read_to_string(dir.join("capabilities/rel")).unwrap_or_default();
    let vendor_id = read_sysfs_hex_u16(&dir.join("id/vendor")).unwrap_or(0);
    let product_id = read_sysfs_hex_u16(&dir.join("id/product")).unwrap_or(0);

    let has_button = (KeyCode::BTN_LEFT.0..=KeyCode::BTN_TASK.0).any(|bit| bitmap_has(&keys, bit));
    let has_wheel = translate::WHEEL_AXES
        .iter()
        .any(|axis| bitmap_has(&rels, axis.0));
    let keyboard = (KeyCode::KEY_A.0..=KeyCode::KEY_Z.0).any(|bit| bitmap_has(&keys, bit));

    Some((
        DeviceDescriptor {
            name,
            path: event_path.to_string_lossy().into_owned(),
            vendor_id,
            product_id,
            is_pointer: has_button || has_wheel,
        },
        keyboard,
    ))
}

fn descriptor_from_device(device: &Device, path: &Path) -> DeviceDescriptor {
    let name = device.name().unwrap_or("").to_string();
    let id = device.input_id();
    let has_button = device.supported_keys().is_some_and(|keys| {
        keys.iter()
            .any(|key| (KeyCode::BTN_LEFT.0..=KeyCode::BTN_TASK.0).contains(&key.0))
    });
    let has_wheel = device.supported_relative_axes().is_some_and(|axes| {
        axes.iter()
            .any(|axis| translate::WHEEL_AXES.contains(&axis))
    });
    DeviceDescriptor {
        name,
        path: path.to_string_lossy().into_owned(),
        vendor_id: id.vendor(),
        product_id: id.product(),
        is_pointer: has_button || has_wheel,
    }
}

fn device_looks_like_keyboard(device: &Device) -> bool {
    device
        .supported_keys()
        .is_some_and(|keys| keys_look_like_keyboard(keys.iter().map(|key| key.0)))
}

fn input_event_paths() -> io::Result<Vec<PathBuf>> {
    let mut paths = Vec::new();
    for entry in std::fs::read_dir(INPUT_DIR)? {
        let entry = match entry {
            Ok(entry) => entry,
            Err(_) => continue,
        };
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        if name_str.starts_with("event") {
            paths.push(entry.path());
        }
    }
    paths.sort_by_key(|path| {
        path.file_name()
            .and_then(|name| name.to_str())
            .and_then(|name| name.strip_prefix("event"))
            .and_then(|n| n.parse::<u32>().ok())
            .unwrap_or(u32::MAX)
    });
    Ok(paths)
}

fn enumerate_candidates() -> Vec<Candidate> {
    let mut candidates = Vec::new();
    let mut seen = BTreeSet::new();

    // Prefer evdev for accessible devices; this also enumerates /dev/input/event*.
    for (path, device) in evdev::enumerate() {
        let desc = descriptor_from_device(&device, &path);
        let keyboard = device_looks_like_keyboard(&device);
        seen.insert(path.clone());
        candidates.push(Candidate {
            path,
            desc,
            keyboard,
            device: Some(device),
        });
    }

    // Devices we cannot open (typically missing the udev uaccess rule) are still listed
    // from sysfs so they show up in list_devices and produce a helpful warning when
    // wanted.
    if let Ok(paths) = input_event_paths() {
        for path in paths {
            if seen.contains(&path) {
                continue;
            }
            if let Some((desc, keyboard)) = sysfs_metadata(&path) {
                candidates.push(Candidate {
                    path,
                    desc,
                    keyboard,
                    device: None,
                });
            } else if let Ok(device) = Device::open(&path) {
                let desc = descriptor_from_device(&device, &path);
                let keyboard = device_looks_like_keyboard(&device);
                candidates.push(Candidate {
                    path,
                    desc,
                    keyboard,
                    device: Some(device),
                });
            }
        }
    }

    candidates.sort_by_key(|candidate| {
        candidate
            .path
            .file_name()
            .and_then(|name| name.to_str())
            .and_then(|name| name.strip_prefix("event"))
            .and_then(|n| n.parse::<u32>().ok())
            .unwrap_or(u32::MAX)
    });
    candidates
}
