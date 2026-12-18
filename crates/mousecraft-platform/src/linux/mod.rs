//! Linux backend: evdev grab + uinput injection + KWin active-window script.
//! See docs/ARCHITECTURE.md, "Linux backend".

mod kwin;
mod logind;
mod output;
mod translate;

use std::collections::{BTreeSet, HashSet};
use std::ffi::OsStr;
use std::io;
use std::mem::MaybeUninit;
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex, MutexGuard};

use evdev::uinput::VirtualDevice;
use evdev::{
    AttributeSet, Device, EventType, InputEvent, KeyCode, MiscCode, PropType, RelativeAxisCode,
};
use mousecraft_core::{
    Button, Disposition, InputEvent as McInput, OutputEvent, Timestamp, WheelAxis,
};
use rustix::buffer::spare_capacity;
use rustix::event::{EventfdFlags, epoll, eventfd};
use rustix::fs::inotify;
use rustix::io::{Errno, retry_on_intr};
use rustix::time::{
    ClockId, Itimerspec, TimerfdClockId, TimerfdFlags, TimerfdTimerFlags, Timespec, clock_gettime,
    timerfd_create, timerfd_settime,
};

use crate::{BackendStatus, Control, DeviceDescriptor, Hooks, PlatformError};

use output::{OutputFramer, OutputRouter, OutputTarget, RoutedEvent};
use translate::{
    DeviceTraits, FrameSplitter, VIRTUAL_PREFIX, WheelRole, all_evdev_keys, button_from_evdev,
    button_to_evdev, classic_wheel_delta, classify_wheel_events, device_is_eligible, hi_res_rel,
    is_own_virtual_name, is_syn_report, keys_look_like_keyboard,
};

const INPUT_DIR: &str = "/dev/input";
const RULES_NOTE: &str =
    "install packaging/linux/70-mousecraft.rules and reload udev rules so uaccess applies";

const TOKEN_WAKE: u64 = 0;
const TOKEN_TIMER: u64 = 1;
const TOKEN_INOTIFY: u64 = 2;
const TOKEN_DEVICE_BASE: u64 = 0x1000;
const TOKEN_PENDING_BASE: u64 = 0x8000_0000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct DeviceIdentity {
    rdev: u64,
    ino: u64,
}

struct NodeMeta {
    identity: DeviceIdentity,
    udev_mouse: bool,
    udev_keyboard: bool,
}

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
    pending_kwin_state: Option<(bool, Option<String>)>,
    pending_session_active: Option<bool>,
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
        let _ = retry_on_intr(|| rustix::io::write(&self.wake_fd, &one));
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

struct SharedKwinSink {
    shared: Arc<Shared>,
}

impl kwin::KwinSink for SharedKwinSink {
    fn active_window(&self, event: kwin::RawActiveWindow) {
        lock_state(&self.shared).pending_active.push(event);
        self.shared.wake();
    }

    fn app_detection(&self, enabled: bool, warning: Option<String>) {
        lock_state(&self.shared).pending_kwin_state = Some((enabled, warning));
        self.shared.wake();
    }
}

struct SharedLogindSink {
    shared: Arc<Shared>,
}

impl logind::LogindSink for SharedLogindSink {
    fn session_active(&self, active: bool) {
        lock_state(&self.shared).pending_session_active = Some(active);
        self.shared.wake();
    }
}

trait OutputSink {
    fn emit(&mut self, events: &[InputEvent]) -> io::Result<()>;
}

struct UinputSink(VirtualDevice);

impl OutputSink for UinputSink {
    fn emit(&mut self, events: &[InputEvent]) -> io::Result<()> {
        self.0.emit(events)
    }
}

struct GrabbedDevice {
    id: u64,
    path: PathBuf,
    identity: DeviceIdentity,
    desc: DeviceDescriptor,
    dev: Option<Device>,
    clone: Box<dyn OutputSink>,
    frames: FrameSplitter,
    held: BTreeSet<Button>,
    source_hi: [bool; 2],
}

struct PendingGrab {
    id: u64,
    path: PathBuf,
    identity: DeviceIdentity,
    desc: DeviceDescriptor,
    dev: Device,
}

struct Candidate {
    path: PathBuf,
    identity: DeviceIdentity,
    desc: DeviceDescriptor,
    device: Option<Device>,
    traits: DeviceTraits,
}

#[derive(Default)]
struct InotifyBatch {
    fresh: HashSet<PathBuf>,
    attrib: HashSet<PathBuf>,
}

struct Backend {
    hooks: Arc<Mutex<dyn Hooks>>,
    shared: Arc<Shared>,
    epoll: OwnedFd,
    timer_fd: OwnedFd,
    inotify: Option<OwnedFd>,
    devices: Vec<GrabbedDevice>,
    pending_grabs: Vec<PendingGrab>,
    next_device_id: u64,
    next_pending_id: u64,
    keyboard: Option<Box<dyn OutputSink>>,
    framer: OutputFramer,
    router: OutputRouter,
    static_warnings: Vec<String>,
    uinput_warning: Option<String>,
    device_warnings: Vec<String>,
    kwin_warning: Option<String>,
    session_active: bool,
    kwin: Option<kwin::KWinBridge>,
    logind: Option<logind::LogindWatcher>,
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
        pending_grabs: Vec::new(),
        next_device_id: 1,
        next_pending_id: 1,
        keyboard: None,
        framer: OutputFramer::new(),
        router: OutputRouter::new(),
        static_warnings: Vec::new(),
        uinput_warning: None,
        device_warnings: Vec::new(),
        kwin_warning: None,
        session_active: true,
        kwin: None,
        logind: None,
    };

    match setup_inotify() {
        Ok(fd) => {
            if let Err(e) = epoll_add(&backend.epoll, &fd, TOKEN_INOTIFY) {
                backend.static_warnings.push(format!(
                    "cannot watch /dev/input for hotplug ({e}); devices are only rescanned on refresh"
                ));
            } else {
                backend.inotify = Some(fd);
            }
        }
        Err(e) => {
            backend.static_warnings.push(format!(
                "cannot watch /dev/input for hotplug ({e}); devices are only rescanned on refresh"
            ));
        }
    }

    let logind_sink: Arc<dyn logind::LogindSink> = Arc::new(SharedLogindSink {
        shared: shared.clone(),
    });
    backend.logind = Some(logind::LogindWatcher::start(logind_sink));

    if kwin::disabled_by_env() {
        backend.static_warnings.push(
            "app detection disabled by MOUSECRAFT_DISABLE_APP_DETECTION; per-app profiles are disabled"
                .to_string(),
        );
    } else if !kwin::desktop_is_kde() {
        backend.static_warnings.push(
            "not running in KDE Plasma; per-app profiles are disabled (app_detection = false)"
                .to_string(),
        );
    } else {
        let sink: Arc<dyn kwin::KwinSink> = Arc::new(SharedKwinSink {
            shared: shared.clone(),
        });
        match kwin::KWinBridge::start(sink) {
            Ok(bridge) => backend.kwin = Some(bridge),
            Err(message) => backend.static_warnings.push(message),
        }
    }

    backend.ensure_keyboard();
    backend.reconcile(&HashSet::new(), &HashSet::new());
    backend.sync_deadline();
    backend.flush_frames();

    let control: Arc<dyn Control> = Arc::new(ControlHandle {
        shared: shared.clone(),
    });
    on_ready(control);

    let result = backend.event_loop();
    backend.cleanup();
    result?;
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

fn epoll_add(epoll_fd: &OwnedFd, fd: &impl AsFd, token: u64) -> io::Result<()> {
    retry_on_intr(|| {
        epoll::add(
            epoll_fd,
            fd,
            epoll::EventData::new_u64(token),
            epoll::EventFlags::IN,
        )
    })
    .map_err(io::Error::from)
}

fn epoll_delete(epoll_fd: &OwnedFd, fd: &impl AsFd) {
    let _ = retry_on_intr(|| epoll::delete(epoll_fd, fd));
}

impl Backend {
    fn primary_id(&self) -> Option<u64> {
        self.devices.first().map(|d| d.id)
    }

    fn device_index(&self, id: u64) -> Option<usize> {
        self.devices.iter().position(|d| d.id == id)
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
            Ok(kb) => {
                self.keyboard = Some(Box::new(UinputSink(kb)));
                self.uinput_warning = None;
            }
            Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
                self.uinput_warning = Some(format!(
                    "permission denied opening /dev/uinput; {RULES_NOTE} (/dev/uinput needs uaccess)"
                ));
            }
            Err(e) => {
                log::warn!("cannot create virtual keyboard on /dev/uinput: {e}");
                self.uinput_warning = Some(format!(
                    "cannot create virtual keyboard on /dev/uinput: {e}; {RULES_NOTE}"
                ));
            }
        }
        self.rebuild_warnings();
    }

    fn rebuild_warnings(&mut self) {
        let mut warnings = self.static_warnings.clone();
        if let Some(warning) = &self.uinput_warning {
            warnings.push(warning.clone());
        }
        if let Some(warning) = &self.kwin_warning {
            warnings.push(warning.clone());
        }
        warnings.extend(self.device_warnings.iter().cloned());
        let mut deduped = Vec::new();
        for warning in warnings {
            if !deduped.contains(&warning) {
                deduped.push(warning);
            }
        }
        lock_state(&self.shared).status.warnings = deduped;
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

    fn candidate_wanted(&self, candidates: &[Candidate], identity: DeviceIdentity) -> bool {
        let Some(candidate) = candidates
            .iter()
            .find(|candidate| candidate.identity == identity)
        else {
            return false;
        };
        self.session_active
            && !is_own_virtual_name(&candidate.desc.name)
            && self.wants(&candidate.desc)
            && device_is_eligible(candidate.traits)
    }

    fn reconcile(&mut self, fresh: &HashSet<PathBuf>, attrib: &HashSet<PathBuf>) {
        if self.keyboard.is_none() {
            self.ensure_keyboard();
        }
        self.device_warnings.clear();
        let mut candidates = enumerate_candidates();
        let descriptors: Vec<DeviceDescriptor> = candidates
            .iter()
            .filter(|candidate| !is_own_virtual_name(&candidate.desc.name))
            .map(|candidate| candidate.desc.clone())
            .collect();

        let mut i = 0;
        while i < self.pending_grabs.len() {
            let identity = self.pending_grabs[i].identity;
            if self.candidate_wanted(&candidates, identity) {
                i += 1;
            } else {
                self.remove_pending_grab(i);
            }
        }

        let mut i = 0;
        while i < self.devices.len() {
            let identity = self.devices[i].identity;
            if self.candidate_wanted(&candidates, identity) {
                i += 1;
            } else {
                self.release_device_at(i, "device removed or no longer wanted");
            }
        }

        for candidate in candidates.drain(..) {
            if self
                .devices
                .iter()
                .any(|device| device.identity == candidate.identity)
                || self
                    .pending_grabs
                    .iter()
                    .any(|pending| pending.identity == candidate.identity)
            {
                continue;
            }
            if is_own_virtual_name(&candidate.desc.name) {
                continue;
            }
            if !self.wants(&candidate.desc) {
                continue;
            }
            if !device_is_eligible(candidate.traits) {
                continue;
            }
            if !self.session_active {
                continue;
            }
            self.grab_candidate(candidate, fresh, attrib);
        }

        self.publish_devices(descriptors);
        self.router.set_primary(self.primary_id());
        self.rebuild_warnings();
    }

    fn grab_candidate(
        &mut self,
        candidate: Candidate,
        fresh: &HashSet<PathBuf>,
        attrib: &HashSet<PathBuf>,
    ) -> bool {
        let Candidate {
            path,
            identity,
            desc,
            mut device,
            ..
        } = candidate;

        let dev = match device.take() {
            Some(dev) => dev,
            None => match Device::open(&path) {
                Ok(dev) => dev,
                Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
                    let is_fresh = fresh.contains(&path) && !attrib.contains(&path);
                    if !is_fresh {
                        self.device_warnings.push(format!(
                            "permission denied opening {}; {RULES_NOTE}",
                            path.display()
                        ));
                    }
                    return false;
                }
                Err(e) => {
                    log::debug!("cannot open {}: {e}", path.display());
                    return false;
                }
            },
        };

        if let Err(e) = dev.set_nonblocking(true) {
            log::warn!("cannot set {} nonblocking: {e}", path.display());
            return false;
        }
        if keys_down(&dev) {
            return self.defer_grab(dev, path, identity, desc);
        }
        self.finish_grab(dev, path, identity, desc)
    }

    fn defer_grab(
        &mut self,
        dev: Device,
        path: PathBuf,
        identity: DeviceIdentity,
        desc: DeviceDescriptor,
    ) -> bool {
        let id = self.next_pending_id;
        self.next_pending_id += 1;
        if let Err(e) = epoll_add(&self.epoll, &dev, TOKEN_PENDING_BASE + id) {
            log::warn!("cannot watch pending device {}: {e}", path.display());
            return false;
        }
        log::info!(
            "deferring grab of {} until its buttons are released",
            desc.name
        );
        self.pending_grabs.push(PendingGrab {
            id,
            path,
            identity,
            desc,
            dev,
        });
        false
    }

    fn finish_grab(
        &mut self,
        mut dev: Device,
        path: PathBuf,
        identity: DeviceIdentity,
        desc: DeviceDescriptor,
    ) -> bool {
        let clone = match create_clone(&dev, &desc.name) {
            Ok(clone) => clone,
            Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
                self.device_warnings.push(format!(
                    "permission denied opening /dev/uinput for {}; {RULES_NOTE}",
                    desc.name
                ));
                return false;
            }
            Err(e) => {
                log::warn!("cannot create uinput clone for {}: {e}", desc.name);
                self.device_warnings
                    .push(format!("cannot create uinput clone for {}: {e}", desc.name));
                return false;
            }
        };

        if keys_down(&dev) {
            drop(clone);
            return self.defer_grab(dev, path, identity, desc);
        }
        if let Err(e) = dev.grab() {
            if e.kind() == io::ErrorKind::PermissionDenied {
                self.device_warnings.push(format!(
                    "permission denied grabbing {}; {RULES_NOTE}",
                    path.display()
                ));
            } else {
                log::warn!("cannot grab {}: {e}", path.display());
            }
            return false;
        }

        let axes = dev.supported_relative_axes();
        let source_hi = [
            axes.is_some_and(|axes| axes.contains(RelativeAxisCode::REL_WHEEL_HI_RES)),
            axes.is_some_and(|axes| axes.contains(RelativeAxisCode::REL_HWHEEL_HI_RES)),
        ];

        let id = self.next_device_id;
        self.next_device_id += 1;
        if let Err(e) = epoll_add(&self.epoll, &dev, TOKEN_DEVICE_BASE + id) {
            log::warn!("cannot watch {}: {e}", path.display());
            let _ = dev.ungrab();
            return false;
        }

        log::info!("grabbed {} ({})", desc.name, path.display());
        self.devices.push(GrabbedDevice {
            id,
            path,
            identity,
            desc,
            dev: Some(dev),
            clone: Box::new(UinputSink(clone)),
            frames: FrameSplitter::new(),
            held: BTreeSet::new(),
            source_hi,
        });
        self.router.set_primary(self.primary_id());
        true
    }

    fn remove_pending_grab(&mut self, idx: usize) {
        let pending = self.pending_grabs.remove(idx);
        epoll_delete(&self.epoll, &pending.dev);
    }

    fn handle_pending_readable(&mut self, pending_id: u64) {
        let Some(idx) = self
            .pending_grabs
            .iter()
            .position(|pending| pending.id == pending_id)
        else {
            return;
        };
        loop {
            let result = match self.pending_grabs[idx].dev.fetch_events() {
                Ok(iter) => Ok(iter.collect::<Vec<_>>()),
                Err(e) => Err(e),
            };
            match result {
                Ok(events) => {
                    if events.is_empty() {
                        break;
                    }
                    // Discard pre-grab input; the desktop already received it.
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock || e.raw_os_error() == Some(11) => {
                    break;
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(_) => {
                    self.remove_pending_grab(idx);
                    return;
                }
            }
        }
        let all_up = match self.pending_grabs[idx].dev.get_key_state() {
            Ok(state) => state.iter().next().is_none(),
            Err(_) => {
                self.remove_pending_grab(idx);
                return;
            }
        };
        if all_up {
            let pending = self.pending_grabs.remove(idx);
            epoll_delete(&self.epoll, &pending.dev);
            self.finish_grab(pending.dev, pending.path, pending.identity, pending.desc);
        }
    }

    fn call_on_input(
        &mut self,
        input: McInput,
        source: Option<u64>,
    ) -> (Disposition, Vec<OutputEvent>) {
        let deadline_before = {
            let hooks = lock_hooks(&self.hooks);
            hooks.next_deadline()
        };
        let now = now_timestamp();
        let (disposition, outputs) = {
            let mut hooks = lock_hooks(&self.hooks);
            hooks.on_input(input, now)
        };
        let deadline_after = {
            let hooks = lock_hooks(&self.hooks);
            hooks.next_deadline()
        };
        if let Some(source) = source
            && (!outputs.is_empty()
                || (disposition == Disposition::Consume && deadline_after != deadline_before))
        {
            self.router.note_action(source);
        }
        (disposition, outputs)
    }

    fn release_device_at(&mut self, idx: usize, reason: &str) {
        let id = self.devices[idx].id;
        let path = self.devices[idx].path.clone();
        let name = self.devices[idx].desc.name.clone();
        if let Some(dev) = self.devices[idx].dev.as_ref() {
            epoll_delete(&self.epoll, dev);
        }

        let held: Vec<Button> = std::mem::take(&mut self.devices[idx].held)
            .into_iter()
            .collect();
        for button in held {
            let (disposition, outputs) = self.call_on_input(McInput::ButtonUp(button), Some(id));
            if disposition == Disposition::Pass
                && let Some(code) = button_to_evdev(button)
            {
                self.emit_framed_event(
                    OutputTarget::Mouse(id),
                    InputEvent::new(EventType::KEY.0, code.0, 0),
                );
            }
            self.apply_outputs(outputs, Some(id));
            self.sync_deadline();
        }
        self.flush_frames();

        let mut removed = self.devices.remove(idx);
        self.router.forget_device(id);
        self.router.set_primary(self.primary_id());
        log::info!("released {} ({})", name, reason);
        if let Some(dev) = removed.dev.as_mut() {
            let _ = dev.ungrab();
        }
        self.remove_shared_device(&path);
        self.rebuild_warnings();
    }

    fn set_session_active(&mut self, active: bool) {
        if active == self.session_active {
            return;
        }
        if active {
            self.session_active = true;
            self.reconcile(&HashSet::new(), &HashSet::new());
        } else {
            while !self.devices.is_empty() {
                let last = self.devices.len() - 1;
                self.release_device_at(last, "session inactive");
            }
            while !self.pending_grabs.is_empty() {
                self.remove_pending_grab(0);
            }
            self.flush_frames();
            self.session_active = false;
            self.rebuild_warnings();
        }
    }

    fn event_loop(&mut self) -> Result<(), PlatformError> {
        let mut events: Vec<epoll::Event> = Vec::with_capacity(32);
        loop {
            if self.handle_shared_actions() {
                break;
            }
            events.clear();
            let n = retry_on_intr(|| epoll::wait(&self.epoll, spare_capacity(&mut events), None))
                .map_err(|e| PlatformError::Io(io::Error::from(e)))?;
            let tokens: Vec<u64> = events.iter().take(n).map(|e| e.data.u64()).collect();

            let mut stop = false;
            for token in tokens {
                match token {
                    TOKEN_WAKE => clear_fd(&self.shared.wake_fd),
                    TOKEN_TIMER => clear_fd(&self.timer_fd),
                    TOKEN_INOTIFY => {
                        let batch = self.drain_inotify();
                        self.reconcile(&batch.fresh, &batch.attrib);
                    }
                    token if token >= TOKEN_PENDING_BASE => {
                        self.handle_pending_readable(token - TOKEN_PENDING_BASE);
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
            self.sync_deadline();
            self.flush_frames();
        }
        Ok(())
    }

    /// Drain commands queued by [`Control`] and D-Bus/logind callbacks. Returns true
    /// on shutdown.
    fn handle_shared_actions(&mut self) -> bool {
        let (inject, active, refresh, shutdown, kwin_state, session_update) = {
            let mut state = lock_state(&self.shared);
            (
                std::mem::take(&mut state.pending_inject),
                std::mem::take(&mut state.pending_active),
                std::mem::take(&mut state.refresh),
                state.shutdown,
                state.pending_kwin_state.take(),
                state.pending_session_active.take(),
            )
        };

        if let Some((enabled, warning)) = kwin_state {
            log::debug!("app_detection={enabled} warning={warning:?}");
            lock_state(&self.shared).status.app_detection = enabled;
            self.kwin_warning = warning;
        }
        if let Some(active) = session_update {
            self.set_session_active(active);
        }
        self.rebuild_warnings();

        if !inject.is_empty() {
            self.apply_outputs(inject, None);
            self.flush_frames();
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
            self.flush_frames();
            self.sync_deadline();
            self.flush_frames();
        }

        if refresh {
            self.reconcile(&HashSet::new(), &HashSet::new());
        }

        self.sync_deadline();
        self.flush_frames();
        false
    }

    fn drain_inotify(&mut self) -> InotifyBatch {
        let mut batch = InotifyBatch::default();
        let Some(fd) = self.inotify.as_ref() else {
            return batch;
        };
        let mut buf = [MaybeUninit::<u8>::uninit(); 4096];
        let mut reader = inotify::Reader::new(fd, &mut buf);
        loop {
            match reader.next() {
                Ok(event) => {
                    if let Some(name) = event.file_name() {
                        let file_name = OsStr::from_bytes(name.to_bytes());
                        let path = Path::new(INPUT_DIR).join(file_name);
                        let flags = event.events();
                        if flags.contains(inotify::ReadFlags::CREATE)
                            || flags.contains(inotify::ReadFlags::MOVED_TO)
                        {
                            batch.fresh.insert(path.clone());
                        }
                        if flags.contains(inotify::ReadFlags::ATTRIB) {
                            batch.attrib.insert(path);
                        }
                    }
                }
                Err(Errno::INTR) => continue,
                Err(e) if e == Errno::AGAIN || e == Errno::WOULDBLOCK => break,
                Err(_) => break,
            }
        }
        batch
    }

    #[allow(clippy::while_let_loop)]
    fn handle_device_readable(&mut self, idx: usize) {
        loop {
            let result = match self.devices[idx].dev.as_mut() {
                Some(dev) => match dev.fetch_events() {
                    Ok(iter) => Ok(iter.collect::<Vec<_>>()),
                    Err(e) => Err(e),
                },
                None => break,
            };
            match result {
                Ok(events) => {
                    if events.is_empty() {
                        break;
                    }
                    let frames = self.devices[idx].frames.push(events);
                    for frame in frames {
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
        if !self.session_active {
            return;
        }
        let target_id = self.devices[idx].id;
        let source_hi = self.devices[idx].source_hi;
        let roles = classify_wheel_events(&frame);
        let mut hi_disposition: [Option<Disposition>; 2] = [None, None];
        let mut deferred_low: Vec<(InputEvent, WheelAxis)> = Vec::new();

        for (event, role) in frame.into_iter().zip(roles) {
            match role {
                WheelRole::HiRes(axis) => {
                    let delta = event.value();
                    let (disposition, outputs) =
                        self.call_on_input(McInput::Wheel { axis, delta }, Some(target_id));
                    hi_disposition[axis_idx(axis)] = Some(disposition);
                    if disposition == Disposition::Pass {
                        self.emit_framed_event(OutputTarget::Mouse(target_id), event);
                    }
                    self.apply_outputs(outputs, Some(target_id));
                    self.sync_deadline();
                }
                WheelRole::PairedLowRes(axis) => {
                    if let Some(disposition) = hi_disposition[axis_idx(axis)] {
                        if disposition == Disposition::Pass {
                            self.emit_framed_event(OutputTarget::Mouse(target_id), event);
                        }
                    } else {
                        deferred_low.push((event, axis));
                    }
                }
                WheelRole::ClassicLowRes(axis) => {
                    let delta = classic_wheel_delta(event.value());
                    let (disposition, outputs) =
                        self.call_on_input(McInput::Wheel { axis, delta }, Some(target_id));
                    if disposition == Disposition::Pass {
                        if !source_hi[axis_idx(axis)] {
                            let hi =
                                InputEvent::new(EventType::RELATIVE.0, hi_res_rel(axis).0, delta);
                            self.emit_framed_event(OutputTarget::Mouse(target_id), hi);
                        }
                        self.emit_framed_event(OutputTarget::Mouse(target_id), event);
                    }
                    self.apply_outputs(outputs, Some(target_id));
                    self.sync_deadline();
                }
                WheelRole::Other => match event.event_type() {
                    EventType::SYNCHRONIZATION => {
                        if is_syn_report(&event) {
                            continue;
                        }
                        self.emit_framed_event(OutputTarget::Mouse(target_id), event);
                    }
                    EventType::KEY => {
                        let Some(button) = button_from_evdev(event.code()) else {
                            self.emit_framed_event(OutputTarget::Mouse(target_id), event);
                            continue;
                        };
                        let value = event.value();
                        if value != 0 && value != 1 {
                            self.emit_framed_event(OutputTarget::Mouse(target_id), event);
                            continue;
                        }
                        let input = if value == 1 {
                            self.devices[idx].held.insert(button);
                            McInput::ButtonDown(button)
                        } else {
                            self.devices[idx].held.remove(&button);
                            McInput::ButtonUp(button)
                        };
                        let (disposition, outputs) = self.call_on_input(input, Some(target_id));
                        if disposition == Disposition::Pass {
                            self.emit_framed_event(OutputTarget::Mouse(target_id), event);
                        }
                        self.apply_outputs(outputs, Some(target_id));
                        self.sync_deadline();
                    }
                    _ => self.emit_framed_event(OutputTarget::Mouse(target_id), event),
                },
            }
        }

        for (event, axis) in deferred_low {
            if hi_disposition[axis_idx(axis)] == Some(Disposition::Pass) {
                self.emit_framed_event(OutputTarget::Mouse(target_id), event);
            }
        }
        self.flush_frames();
    }

    fn sync_deadline(&mut self) {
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
                        self.arm_timer(Some(now.plus_micros(1_000)));
                        return;
                    }
                    let outputs = {
                        let mut hooks = lock_hooks(&self.hooks);
                        hooks.on_tick(now)
                    };
                    self.apply_outputs(outputs, None);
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
        if let Err(e) =
            retry_on_intr(|| timerfd_settime(&self.timer_fd, TimerfdTimerFlags::empty(), &spec))
        {
            log::warn!("timerfd_settime failed: {e}");
        }
    }

    fn emit_framed_event(&mut self, target: OutputTarget, event: InputEvent) {
        let flushed = self.framer.push(target, event);
        for (frame_target, events) in flushed {
            self.write_frame(frame_target, &events);
        }
    }

    fn emit_routed(&mut self, routed: RoutedEvent) {
        self.emit_framed_event(routed.target, routed.event);
    }

    fn flush_frames(&mut self) {
        let flushed = self.framer.flush();
        for (target, events) in flushed {
            self.write_frame(target, &events);
        }
    }

    fn write_frame(&mut self, target: OutputTarget, events: &[InputEvent]) {
        match target {
            OutputTarget::Keyboard => {
                if self.keyboard.is_none() {
                    self.ensure_keyboard();
                }
                if let Some(keyboard) = self.keyboard.as_mut()
                    && let Err(e) = keyboard.emit(events)
                {
                    log::warn!("failed to inject keyboard events: {e}");
                }
            }
            OutputTarget::Mouse(id) => {
                let idx = self
                    .device_index(id)
                    .or_else(|| self.primary_id().and_then(|id| self.device_index(id)));
                if let Some(idx) = idx
                    && let Err(e) = self.devices[idx].clone.emit(events)
                {
                    log::warn!(
                        "failed to inject mouse events into clone of {}: {e}",
                        self.devices[idx].desc.name
                    );
                }
            }
        }
    }

    fn apply_outputs(&mut self, outputs: Vec<OutputEvent>, explicit: Option<u64>) {
        if !self.session_active {
            return;
        }
        for output in outputs {
            if let OutputEvent::Spawn { argv } = output {
                spawn_detached(&argv);
                continue;
            }
            let routed = self.router.route(output, explicit);
            for event in routed {
                self.emit_routed(event);
            }
        }
    }

    fn cleanup(&mut self) {
        while !self.devices.is_empty() {
            let last = self.devices.len() - 1;
            self.release_device_at(last, "shutdown");
        }
        while !self.pending_grabs.is_empty() {
            self.remove_pending_grab(0);
        }
        self.flush_frames();
        if let Some(detection) = self.kwin.take() {
            detection.shutdown();
        }
        if let Some(logind) = self.logind.take() {
            logind.shutdown();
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
    while let Err(Errno::INTR) = rustix::io::read(fd, &mut buf[..]) {}
}

fn keys_down(device: &Device) -> bool {
    device
        .get_key_state()
        .map(|state| state.iter().next().is_some())
        .unwrap_or(false)
}

fn find_in_path(program: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path) {
        let candidate = dir.join(program);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

fn build_spawn_command(argv: &[String]) -> Option<Command> {
    let (program, args) = argv.split_first()?;
    if std::env::var_os("INVOCATION_ID").is_some()
        && let Some(systemd_run) = find_in_path("systemd-run")
    {
        let mut command = Command::new(systemd_run);
        command
            .args(["--user", "--scope", "--collect", "--quiet", "--"])
            .arg(program)
            .args(args);
        return Some(command);
    }
    let mut command = Command::new(program);
    command.args(args);
    Some(command)
}

fn spawn_detached(argv: &[String]) {
    let Some(mut command) = build_spawn_command(argv) else {
        return;
    };
    command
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
        Err(e) => log::warn!("cannot spawn {argv:?}: {e}"),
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

    let mut properties = AttributeSet::<PropType>::new();
    for property in device.properties().iter() {
        properties.insert(property);
    }

    let clone_name = format!("{VIRTUAL_PREFIX} {name}");
    let mut builder = VirtualDevice::builder()?
        .name(&clone_name)
        .input_id(device.input_id())
        .with_keys(&keys)?
        .with_relative_axes(&axes)?;

    if properties.iter().next().is_some() {
        builder = builder.with_properties(&properties)?;
    }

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

fn node_meta(path: &Path) -> Option<NodeMeta> {
    let metadata = std::fs::metadata(path).ok()?;
    let rdev = metadata.rdev();
    let major = rustix::fs::major(rdev);
    let minor = rustix::fs::minor(rdev);
    let udev =
        std::fs::read_to_string(format!("/run/udev/data/c{major}:{minor}")).unwrap_or_default();
    let udev_mouse = udev.lines().any(|line| line == "E:ID_INPUT_MOUSE=1");
    let udev_keyboard = udev.lines().any(|line| line == "E:ID_INPUT_KEYBOARD=1");
    Some(NodeMeta {
        identity: DeviceIdentity {
            rdev,
            ino: metadata.ino(),
        },
        udev_mouse,
        udev_keyboard,
    })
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

fn bitmap_any_set(text: &str) -> bool {
    text.split_whitespace()
        .filter_map(|word| u64::from_str_radix(word, 16).ok())
        .any(|word| word != 0)
}

fn sysfs_metadata(
    event_path: &Path,
    udev_mouse: bool,
    udev_keyboard: bool,
) -> Option<(DeviceDescriptor, DeviceTraits)> {
    let file_name = event_path.file_name()?.to_str()?;
    let dir = Path::new("/sys/class/input").join(file_name).join("device");
    let name = read_sysfs_trimmed(&dir.join("name"))?;
    let keys = std::fs::read_to_string(dir.join("capabilities/key")).unwrap_or_default();
    let rels = std::fs::read_to_string(dir.join("capabilities/rel")).unwrap_or_default();
    let abs = std::fs::read_to_string(dir.join("capabilities/abs")).unwrap_or_default();
    let props = std::fs::read_to_string(dir.join("properties")).unwrap_or_default();
    let vendor_id = read_sysfs_hex_u16(&dir.join("id/vendor")).unwrap_or(0);
    let product_id = read_sysfs_hex_u16(&dir.join("id/product")).unwrap_or(0);

    let has_button = (KeyCode::BTN_LEFT.0..=KeyCode::BTN_TASK.0).any(|bit| bitmap_has(&keys, bit));
    let has_wheel = translate::WHEEL_AXES
        .iter()
        .any(|axis| bitmap_has(&rels, axis.0));
    let keyboard =
        udev_keyboard || (KeyCode::KEY_A.0..=KeyCode::KEY_Z.0).any(|bit| bitmap_has(&keys, bit));
    let traits = DeviceTraits {
        udev_mouse,
        keyboard,
        has_abs: bitmap_any_set(&abs),
        direct: bitmap_has(&props, PropType::DIRECT.0),
        buttonpad: bitmap_has(&props, PropType::BUTTONPAD.0),
        semi_mt: bitmap_has(&props, PropType::SEMI_MT.0),
        top_button_pad: bitmap_has(&props, PropType::TOPBUTTONPAD.0),
    };
    Some((
        DeviceDescriptor {
            name,
            path: event_path.to_string_lossy().into_owned(),
            vendor_id,
            product_id,
            is_pointer: has_button || has_wheel,
        },
        traits,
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

fn traits_from_device(device: &Device, udev_mouse: bool, udev_keyboard: bool) -> DeviceTraits {
    let keyboard = udev_keyboard
        || device
            .supported_keys()
            .is_some_and(|keys| keys_look_like_keyboard(keys.iter().map(|key| key.0)));
    let properties = device.properties();
    DeviceTraits {
        udev_mouse,
        keyboard,
        has_abs: device.supported_events().contains(EventType::ABSOLUTE),
        direct: properties.contains(PropType::DIRECT),
        buttonpad: properties.contains(PropType::BUTTONPAD),
        semi_mt: properties.contains(PropType::SEMI_MT),
        top_button_pad: properties.contains(PropType::TOPBUTTONPAD),
    }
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
    paths.sort_by_key(|path| event_number(path));
    Ok(paths)
}

fn event_number(path: &Path) -> u32 {
    path.file_name()
        .and_then(|name| name.to_str())
        .and_then(|name| name.strip_prefix("event"))
        .and_then(|n| n.parse::<u32>().ok())
        .unwrap_or(u32::MAX)
}

fn enumerate_candidates() -> Vec<Candidate> {
    let mut candidates = Vec::new();
    let mut seen_paths = BTreeSet::new();

    for (path, device) in evdev::enumerate() {
        let Some(meta) = node_meta(&path) else {
            continue;
        };
        let descriptor = descriptor_from_device(&device, &path);
        let traits = traits_from_device(&device, meta.udev_mouse, meta.udev_keyboard);
        seen_paths.insert(path.clone());
        candidates.push(Candidate {
            path,
            identity: meta.identity,
            desc: descriptor,
            device: Some(device),
            traits,
        });
    }

    if let Ok(paths) = input_event_paths() {
        for path in paths {
            if seen_paths.contains(&path) {
                continue;
            }
            let Some(meta) = node_meta(&path) else {
                continue;
            };
            if let Some((desc, traits)) = sysfs_metadata(&path, meta.udev_mouse, meta.udev_keyboard)
            {
                candidates.push(Candidate {
                    path,
                    identity: meta.identity,
                    desc,
                    device: None,
                    traits,
                });
            } else if let Ok(device) = Device::open(&path) {
                let desc = descriptor_from_device(&device, &path);
                let traits = traits_from_device(&device, meta.udev_mouse, meta.udev_keyboard);
                candidates.push(Candidate {
                    path,
                    identity: meta.identity,
                    desc,
                    device: Some(device),
                    traits,
                });
            }
        }
    }

    candidates.sort_by_key(|candidate| event_number(&candidate.path));
    candidates
}

#[cfg(test)]
mod tests {
    use super::*;
    use mousecraft_core::{AppInfo, Key};

    struct TestState {
        wants: bool,
        deadline: Option<Timestamp>,
        on_input: Box<dyn FnMut(McInput) -> (Disposition, Vec<OutputEvent>) + Send>,
        on_tick: Box<dyn FnMut(Timestamp) -> Vec<OutputEvent> + Send>,
        seen: Vec<McInput>,
    }

    impl TestState {
        fn new() -> Self {
            Self {
                wants: true,
                deadline: None,
                on_input: Box::new(|_| (Disposition::Pass, Vec::new())),
                on_tick: Box::new(|_| Vec::new()),
                seen: Vec::new(),
            }
        }
    }

    struct TestHooks {
        state: Arc<Mutex<TestState>>,
    }

    impl Hooks for TestHooks {
        fn on_input(&mut self, event: McInput, _now: Timestamp) -> (Disposition, Vec<OutputEvent>) {
            let mut state = self.state.lock().unwrap();
            state.seen.push(event);
            (state.on_input)(event)
        }

        fn on_tick(&mut self, now: Timestamp) -> Vec<OutputEvent> {
            let mut state = self.state.lock().unwrap();
            (state.on_tick)(now)
        }

        fn next_deadline(&self) -> Option<Timestamp> {
            self.state.lock().unwrap().deadline
        }

        fn on_active_app(&mut self, _app: AppInfo, _now: Timestamp) -> Vec<OutputEvent> {
            Vec::new()
        }

        fn wants_device(&self, _device: &DeviceDescriptor) -> bool {
            self.state.lock().unwrap().wants
        }
    }

    type RecordedFrames = Arc<Mutex<Vec<Vec<InputEvent>>>>;
    type TestHookState = Arc<Mutex<TestState>>;

    struct RecordingSink {
        frames: RecordedFrames,
    }

    impl OutputSink for RecordingSink {
        fn emit(&mut self, events: &[InputEvent]) -> io::Result<()> {
            self.frames.lock().unwrap().push(events.to_vec());
            Ok(())
        }
    }

    fn test_backend() -> (Backend, TestHookState, RecordedFrames) {
        let state = Arc::new(Mutex::new(TestState::new()));
        let hooks: Arc<Mutex<dyn Hooks>> = Arc::new(Mutex::new(TestHooks {
            state: state.clone(),
        }));
        let wake_fd = eventfd(0, EventfdFlags::NONBLOCK | EventfdFlags::CLOEXEC).unwrap();
        let shared = Arc::new(Shared {
            wake_fd,
            state: Mutex::new(SharedState::default()),
        });
        let epoll = epoll::create(epoll::CreateFlags::CLOEXEC).unwrap();
        let timer_fd = timerfd_create(
            TimerfdClockId::Monotonic,
            TimerfdFlags::NONBLOCK | TimerfdFlags::CLOEXEC,
        )
        .unwrap();
        let keyboard_frames = Arc::new(Mutex::new(Vec::new()));
        let backend = Backend {
            hooks,
            shared,
            epoll,
            timer_fd,
            inotify: None,
            devices: Vec::new(),
            pending_grabs: Vec::new(),
            next_device_id: 1,
            next_pending_id: 1,
            keyboard: Some(Box::new(RecordingSink {
                frames: keyboard_frames.clone(),
            })),
            framer: OutputFramer::new(),
            router: OutputRouter::new(),
            static_warnings: Vec::new(),
            uinput_warning: None,
            device_warnings: Vec::new(),
            kwin_warning: None,
            session_active: true,
            kwin: None,
            logind: None,
        };
        (backend, state, keyboard_frames)
    }

    fn add_test_device(backend: &mut Backend, id: u64, source_hi: [bool; 2]) -> RecordedFrames {
        let frames = Arc::new(Mutex::new(Vec::new()));
        let path = format!("/dev/input/event{id}");
        backend.devices.push(GrabbedDevice {
            id,
            path: PathBuf::from(&path),
            identity: DeviceIdentity { rdev: id, ino: id },
            desc: DeviceDescriptor {
                name: format!("test mouse {id}"),
                path,
                vendor_id: 0,
                product_id: 0,
                is_pointer: true,
            },
            dev: None,
            clone: Box::new(RecordingSink {
                frames: frames.clone(),
            }),
            frames: FrameSplitter::new(),
            held: BTreeSet::new(),
            source_hi,
        });
        backend.router.set_primary(backend.primary_id());
        frames
    }

    fn key(code: KeyCode, value: i32) -> InputEvent {
        InputEvent::new(EventType::KEY.0, code.0, value)
    }

    fn rel(code: RelativeAxisCode, value: i32) -> InputEvent {
        InputEvent::new(EventType::RELATIVE.0, code.0, value)
    }

    fn syn() -> InputEvent {
        InputEvent::new(EventType::SYNCHRONIZATION.0, 0, 0)
    }

    #[test]
    fn process_frame_hi_res_pairing_respects_disposition() {
        let (mut backend, state, _keyboard) = test_backend();
        let mouse = add_test_device(&mut backend, 1, [true, true]);
        let hi = rel(RelativeAxisCode::REL_WHEEL_HI_RES, 120);
        let lo = rel(RelativeAxisCode::REL_WHEEL, 1);

        state.lock().unwrap().on_input = Box::new(|event| match event {
            McInput::Wheel { .. } => (Disposition::Consume, Vec::new()),
            _ => (Disposition::Pass, Vec::new()),
        });
        backend.process_frame(0, vec![hi, lo, syn()]);
        assert!(mouse.lock().unwrap().is_empty());
        assert_eq!(
            state.lock().unwrap().seen,
            vec![McInput::Wheel {
                axis: WheelAxis::Vertical,
                delta: 120
            }]
        );

        state.lock().unwrap().seen.clear();
        state.lock().unwrap().on_input = Box::new(|_| (Disposition::Pass, Vec::new()));
        backend.process_frame(0, vec![hi, lo, syn()]);
        let frames = mouse.lock().unwrap().clone();
        assert_eq!(frames, vec![vec![hi, lo]]);
        assert_eq!(
            state.lock().unwrap().seen,
            vec![McInput::Wheel {
                axis: WheelAxis::Vertical,
                delta: 120
            }]
        );
    }

    #[test]
    fn classic_wheel_passthrough_synthesizes_hires() {
        let (mut backend, state, _keyboard) = test_backend();
        let mouse = add_test_device(&mut backend, 1, [false, false]);
        let low = rel(RelativeAxisCode::REL_WHEEL, 1);
        let expected_hi = rel(RelativeAxisCode::REL_WHEEL_HI_RES, 120);

        backend.process_frame(0, vec![low, syn()]);
        assert_eq!(mouse.lock().unwrap().clone(), vec![vec![expected_hi, low]]);

        mouse.lock().unwrap().clear();
        state.lock().unwrap().seen.clear();
        state.lock().unwrap().on_input = Box::new(|_| (Disposition::Consume, Vec::new()));
        backend.process_frame(0, vec![low, syn()]);
        assert!(mouse.lock().unwrap().is_empty());
        assert_eq!(
            state.lock().unwrap().seen,
            vec![McInput::Wheel {
                axis: WheelAxis::Vertical,
                delta: 120
            }]
        );
    }

    #[test]
    fn double_click_produces_four_frames_on_the_clone() {
        let (mut backend, state, _keyboard) = test_backend();
        let mouse = add_test_device(&mut backend, 1, [true, true]);
        state.lock().unwrap().on_input = Box::new(|event| match event {
            McInput::ButtonDown(Button::Back) => (
                Disposition::Consume,
                vec![
                    OutputEvent::Button {
                        button: Button::Left,
                        pressed: true,
                    },
                    OutputEvent::Button {
                        button: Button::Left,
                        pressed: false,
                    },
                    OutputEvent::Button {
                        button: Button::Left,
                        pressed: true,
                    },
                    OutputEvent::Button {
                        button: Button::Left,
                        pressed: false,
                    },
                ],
            ),
            _ => (Disposition::Consume, Vec::new()),
        });
        backend.process_frame(0, vec![key(KeyCode::BTN_SIDE, 1), syn()]);
        let frames = mouse.lock().unwrap().clone();
        assert_eq!(frames.len(), 4);
        for (index, frame) in frames.iter().enumerate() {
            assert_eq!(frame.len(), 1);
            assert_eq!(frame[0].code(), KeyCode::BTN_LEFT.0);
            assert_eq!(frame[0].value(), if index % 2 == 0 { 1 } else { 0 });
        }
    }

    #[test]
    fn keyboard_mouse_order_and_frames_are_preserved() {
        let (mut backend, state, keyboard) = test_backend();
        let mouse = add_test_device(&mut backend, 1, [true, true]);
        state.lock().unwrap().on_input = Box::new(|event| match event {
            McInput::ButtonDown(Button::Back) => (
                Disposition::Consume,
                vec![
                    OutputEvent::Key {
                        key: Key::Ctrl,
                        pressed: true,
                    },
                    OutputEvent::Button {
                        button: Button::Left,
                        pressed: true,
                    },
                    OutputEvent::Button {
                        button: Button::Left,
                        pressed: false,
                    },
                    OutputEvent::Key {
                        key: Key::Ctrl,
                        pressed: false,
                    },
                ],
            ),
            _ => (Disposition::Consume, Vec::new()),
        });
        backend.process_frame(0, vec![key(KeyCode::BTN_SIDE, 1), syn()]);
        let keyboard_frames = keyboard.lock().unwrap().clone();
        let mouse_frames = mouse.lock().unwrap().clone();
        assert_eq!(
            keyboard_frames,
            vec![
                vec![key(KeyCode::KEY_LEFTCTRL, 1)],
                vec![key(KeyCode::KEY_LEFTCTRL, 0)]
            ]
        );
        assert_eq!(
            mouse_frames,
            vec![
                vec![key(KeyCode::BTN_LEFT, 1)],
                vec![key(KeyCode::BTN_LEFT, 0)]
            ]
        );
    }

    #[test]
    fn output_origin_follows_two_fake_devices_for_inject_and_tick() {
        let (mut backend, state, _keyboard) = test_backend();
        let first = add_test_device(&mut backend, 1, [true, true]);
        let second = add_test_device(&mut backend, 2, [true, true]);

        state.lock().unwrap().on_input = Box::new(|event| match event {
            McInput::ButtonDown(Button::Back) => (
                Disposition::Consume,
                vec![OutputEvent::Button {
                    button: Button::Middle,
                    pressed: true,
                }],
            ),
            _ => (Disposition::Pass, Vec::new()),
        });
        backend.process_frame(1, vec![key(KeyCode::BTN_SIDE, 1), syn()]);
        assert_eq!(
            second.lock().unwrap().clone(),
            vec![vec![key(KeyCode::BTN_MIDDLE, 1)]]
        );
        assert!(first.lock().unwrap().is_empty());

        backend
            .shared
            .state
            .lock()
            .unwrap()
            .pending_inject
            .push(OutputEvent::Button {
                button: Button::Middle,
                pressed: false,
            });
        backend.handle_shared_actions();
        assert_eq!(
            second.lock().unwrap().clone(),
            vec![
                vec![key(KeyCode::BTN_MIDDLE, 1)],
                vec![key(KeyCode::BTN_MIDDLE, 0)]
            ]
        );
        assert!(first.lock().unwrap().is_empty());

        {
            let mut state = state.lock().unwrap();
            state.deadline = Some(Timestamp::from_micros(0));
            state.on_tick = Box::new(|_| {
                vec![OutputEvent::Wheel {
                    axis: WheelAxis::Vertical,
                    delta: 60,
                }]
            });
        }
        backend.sync_deadline();
        backend.flush_frames();
        assert_eq!(second.lock().unwrap().len(), 3);
        assert_eq!(
            second.lock().unwrap()[2],
            vec![rel(RelativeAxisCode::REL_WHEEL_HI_RES, 60)]
        );
        assert!(first.lock().unwrap().is_empty());
    }

    #[test]
    fn removal_mid_press_releases_held_outputs() {
        let (mut backend, state, keyboard) = test_backend();
        let _mouse = add_test_device(&mut backend, 1, [true, true]);
        state.lock().unwrap().on_input = Box::new(|event| match event {
            McInput::ButtonDown(Button::Back) => (
                Disposition::Consume,
                vec![OutputEvent::Key {
                    key: Key::A,
                    pressed: true,
                }],
            ),
            McInput::ButtonUp(Button::Back) => (
                Disposition::Consume,
                vec![OutputEvent::Key {
                    key: Key::A,
                    pressed: false,
                }],
            ),
            _ => (Disposition::Pass, Vec::new()),
        });
        backend.process_frame(0, vec![key(KeyCode::BTN_SIDE, 1), syn()]);
        backend.release_device_at(0, "test removal");
        assert!(backend.devices.is_empty());
        assert_eq!(
            keyboard.lock().unwrap().clone(),
            vec![vec![key(KeyCode::KEY_A, 1)], vec![key(KeyCode::KEY_A, 0)]]
        );
        let seen = state.lock().unwrap().seen.clone();
        assert!(seen.contains(&McInput::ButtonDown(Button::Back)));
        assert!(seen.contains(&McInput::ButtonUp(Button::Back)));
    }

    #[test]
    fn warnings_are_rebuilt_from_current_sources() {
        let (mut backend, _state, _keyboard) = test_backend();
        backend.static_warnings.push("static".into());
        backend.uinput_warning = Some("uinput".into());
        backend.kwin_warning = Some("kwin".into());
        backend.device_warnings.push("device".into());
        backend.rebuild_warnings();
        assert_eq!(
            backend.shared.state.lock().unwrap().status.warnings,
            vec![
                "static".to_string(),
                "uinput".to_string(),
                "kwin".to_string(),
                "device".to_string()
            ]
        );

        backend.uinput_warning = None;
        backend.kwin_warning = None;
        backend.device_warnings.clear();
        backend.rebuild_warnings();
        assert_eq!(
            backend.shared.state.lock().unwrap().status.warnings,
            vec!["static".to_string()]
        );
    }
}
