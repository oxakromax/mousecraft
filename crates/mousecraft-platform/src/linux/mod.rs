//! Linux backend: evdev grab + uinput injection + KWin active-window script.
//! See docs/ARCHITECTURE.md, "Linux backend".
//!
//! All output goes through one FIFO queue. Every producer appends to it while it holds
//! the `Hooks` lock (`Control::inject` callers hold it themselves), and the loop writes
//! it to the virtual devices after unlocking, so outputs keep the engine's order.

mod device;
mod kwin;
mod logind;
mod output;
mod spawn;
#[cfg(test)]
mod tests;
mod translate;

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::ffi::OsStr;
use std::io;
use std::mem::MaybeUninit;
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use evdev::{EventType, InputEvent, SynchronizationCode};
use mousecraft_core::{
    Button, Disposition, InputEvent as McInput, Key, OutputEvent, Timestamp, WheelAxis,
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

use device::{Candidate, DeviceIdentity, Host, OutputSink, Source, SystemHost};
use output::{OutputFramer, OutputRouter, OutputTarget, RoutedEvent};
use translate::{
    Backoff, Eligibility, FrameSplitter, WheelRole, button_from_evdev, button_to_evdev,
    classic_wheel_delta, classify_wheel_events, device_eligibility, hi_res_rel,
    is_own_virtual_name, is_syn_report, key_from_evdev,
};

const INPUT_DIR: &str = "/dev/input";
const RULES_NOTE: &str =
    "install packaging/linux/70-mousecraft.rules and reload udev rules so uaccess applies";

const TOKEN_WAKE: u64 = 0;
const TOKEN_TIMER: u64 = 1;
const TOKEN_INOTIFY: u64 = 2;
const TOKEN_DEVICE_BASE: u64 = 0x1000;
const TOKEN_PENDING_BASE: u64 = 0x8000_0000;

const GRAB_RETRY_FIRST: Duration = Duration::from_secs(1);
const GRAB_RETRY_MAX: Duration = Duration::from_secs(60);
/// A grab deferred this long is reported in the status.
const PENDING_WARNING_AFTER_US: u64 = 5_000_000;
/// Delay before rescanning a node that udev had not finished with.
const UDEV_RESCAN_US: u64 = 500_000;
const EBUSY: i32 = 16;

fn now_micros() -> u64 {
    let ts = clock_gettime(ClockId::Monotonic);
    let secs = if ts.tv_sec > 0 { ts.tv_sec as u64 } else { 0 };
    let nsecs = if ts.tv_nsec > 0 { ts.tv_nsec as u64 } else { 0 };
    secs.saturating_mul(1_000_000).saturating_add(nsecs / 1_000)
}

fn now_timestamp() -> Timestamp {
    Timestamp::from_micros(now_micros())
}

fn lock_hooks(hooks: &Mutex<dyn Hooks>) -> MutexGuard<'_, dyn Hooks + 'static> {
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

/// One entry of the output queue.
enum Queued {
    /// An original event to write to the clone of the device it came from.
    Passed { device: u64, event: InputEvent },
    /// A mouse node sent a button or wheel event; following outputs without an
    /// origin belong to it.
    Action(u64),
    Output {
        event: OutputEvent,
        source: Option<u64>,
    },
}

#[derive(Default)]
struct SharedState {
    queue: VecDeque<Queued>,
    pending_active: Vec<kwin::RawActiveWindow>,
    refresh: bool,
    reread_deadline: bool,
    shutdown: bool,
    pending_kwin_state: Option<(bool, Option<String>)>,
    pending_session_active: Option<bool>,
    pending_session_locked: Option<bool>,
    pending_logind_warning: Option<String>,
    status: BackendStatus,
    devices: Vec<DeviceDescriptor>,
}

struct Shared {
    wake_fd: OwnedFd,
    state: Mutex<SharedState>,
}

impl Shared {
    fn new() -> io::Result<Self> {
        Ok(Self {
            wake_fd: eventfd(0, EventfdFlags::NONBLOCK | EventfdFlags::CLOEXEC)?,
            state: Mutex::new(SharedState::default()),
        })
    }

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
        {
            let mut state = lock_state(&self.shared);
            state.refresh = true;
            state.reread_deadline = true;
        }
        self.shared.wake();
    }

    // Never takes the Hooks lock: callers that need ordering hold it already.
    fn inject(&self, events: Vec<OutputEvent>) {
        if events.is_empty() {
            return;
        }
        {
            let mut state = lock_state(&self.shared);
            state
                .queue
                .extend(events.into_iter().map(|event| Queued::Output {
                    event,
                    source: None,
                }));
            state.reread_deadline = true;
        }
        self.shared.wake();
    }

    fn wake(&self) {
        lock_state(&self.shared).reread_deadline = true;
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

    fn session_locked(&self, locked: bool) {
        lock_state(&self.shared).pending_session_locked = Some(locked);
        self.shared.wake();
    }

    fn warning(&self, message: String) {
        lock_state(&self.shared).pending_logind_warning = Some(message);
        self.shared.wake();
    }
}

/// A virtual device plus the key codes it currently has down.
struct VirtualOutput {
    sink: Box<dyn OutputSink>,
    down: BTreeSet<u16>,
}

impl VirtualOutput {
    fn new(sink: Box<dyn OutputSink>) -> Self {
        Self {
            sink,
            down: BTreeSet::new(),
        }
    }

    fn emit(&mut self, events: &[InputEvent]) -> io::Result<()> {
        for event in events {
            if event.event_type() == EventType::KEY {
                if event.value() == 0 {
                    self.down.remove(&event.code());
                } else {
                    self.down.insert(event.code());
                }
            }
        }
        self.sink.emit(events)
    }

    fn release_all(&mut self) {
        if self.down.is_empty() {
            return;
        }
        let releases: Vec<InputEvent> = self
            .down
            .iter()
            .map(|code| InputEvent::new(EventType::KEY.0, *code, 0))
            .collect();
        if let Err(e) = self.emit(&releases) {
            log::warn!("cannot release held keys: {e}");
        }
    }
}

struct GrabbedDevice {
    id: u64,
    path: PathBuf,
    identity: DeviceIdentity,
    desc: DeviceDescriptor,
    source: Box<dyn Source>,
    clone: VirtualOutput,
    frames: FrameSplitter,
    /// Between SYN_DROPPED and the next SYN_REPORT.
    dropping: bool,
    /// Key codes the source has down, as far as we processed them.
    down: BTreeSet<u16>,
    /// Buttons down whose press was passed to the clone: their release is passed too.
    forwarded: BTreeSet<u16>,
    source_hi: [bool; 2],
    /// Key codes whose press went to the engine as a key trigger, and what became of
    /// it. Their release and autorepeat follow the press, whatever `wants_keys` says.
    triggers: BTreeMap<u16, (Key, Disposition)>,
    /// A key node that is no longer wanted: ungrab once its keys are up.
    retiring: bool,
}

struct PendingGrab {
    id: u64,
    path: PathBuf,
    identity: DeviceIdentity,
    desc: DeviceDescriptor,
    source: Box<dyn Source>,
    warn_at: u64,
    warned: bool,
}

struct FailedGrab {
    path: PathBuf,
    backoff: Backoff,
    retry_at: u64,
    warning: String,
    permission: bool,
}

#[derive(Default)]
struct InotifyBatch {
    changed: bool,
    fresh: HashSet<PathBuf>,
    attrib: HashSet<PathBuf>,
}

struct Backend {
    hooks: Arc<Mutex<dyn Hooks>>,
    shared: Arc<Shared>,
    host: Box<dyn Host>,
    allow_virtual: bool,
    epoll: OwnedFd,
    timer_fd: OwnedFd,
    inotify: Option<OwnedFd>,
    own_nodes: HashSet<PathBuf>,
    devices: Vec<GrabbedDevice>,
    pending_grabs: Vec<PendingGrab>,
    failed: HashMap<DeviceIdentity, FailedGrab>,
    udev_rescanned: HashSet<DeviceIdentity>,
    rescan_at: Option<u64>,
    next_device_id: u64,
    next_pending_id: u64,
    keyboard: Option<VirtualOutput>,
    framer: OutputFramer,
    router: OutputRouter,
    /// `next_deadline()` as of the last callback or control call.
    deadline: Option<Timestamp>,
    last_tick_deadline: Option<Timestamp>,
    static_warnings: Vec<String>,
    uinput_warning: Option<String>,
    device_warnings: Vec<String>,
    kwin_warning: Option<String>,
    logind_warning: Option<String>,
    session_active: bool,
    session_locked: bool,
    /// `Hooks::wants_keys` as of the last reconcile, so keys cost no lock without it.
    wants_keys: bool,
    kwin: Option<kwin::KWinBridge>,
    logind: Option<logind::LogindWatcher>,
}

/// Start the backend. `on_ready` receives the [`Control`] handle before the loop
/// starts. Blocks until `Control::shutdown`.
pub fn run(
    hooks: Arc<Mutex<dyn Hooks>>,
    on_ready: Box<dyn FnOnce(Arc<dyn Control>) + Send>,
) -> Result<(), PlatformError> {
    let shared = Arc::new(Shared::new()?);
    let mut backend = Backend::new(hooks, shared.clone(), Box::new(SystemHost))?;
    backend.allow_virtual = std::env::var_os("MOUSECRAFT_ALLOW_VIRTUAL").is_some_and(|v| v == "1");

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
    backend.reconcile(&InotifyBatch::default());
    backend.read_deadline();
    backend.run_timers();

    on_ready(Arc::new(ControlHandle { shared }));

    let result = backend.event_loop();
    backend.cleanup();
    result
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

fn epoll_add_source(epoll_fd: &OwnedFd, source: &dyn Source, token: u64) -> io::Result<()> {
    match source.poll_fd() {
        Some(fd) => epoll_add(epoll_fd, &fd, token),
        None => Ok(()),
    }
}

fn epoll_delete_source(epoll_fd: &OwnedFd, source: &dyn Source) {
    if let Some(fd) = source.poll_fd() {
        let _ = retry_on_intr(|| epoll::delete(epoll_fd, fd));
    }
}

/// Run a blocking wait again when a signal interrupts it.
fn wait_events(wait: impl FnMut() -> rustix::io::Result<usize>) -> rustix::io::Result<usize> {
    retry_on_intr(wait)
}

/// Whether these held codes delay a grab: any key or pointer button.
fn blocks_grab(codes: &[u16]) -> bool {
    !codes.is_empty()
}

fn held_down(source: &dyn Source) -> bool {
    source.keys_down().is_ok_and(|codes| blocks_grab(&codes))
}

/// Read and discard what is queued on a device.
fn discard_input(source: &mut dyn Source) -> io::Result<()> {
    loop {
        match source.read() {
            Ok(events) if events.is_empty() => return Ok(()),
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Ok(()),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
}

impl Backend {
    fn new(
        hooks: Arc<Mutex<dyn Hooks>>,
        shared: Arc<Shared>,
        host: Box<dyn Host>,
    ) -> io::Result<Self> {
        let epoll_fd = epoll::create(epoll::CreateFlags::CLOEXEC)?;
        let timer_fd = timerfd_create(
            TimerfdClockId::Monotonic,
            TimerfdFlags::NONBLOCK | TimerfdFlags::CLOEXEC,
        )?;
        epoll_add(&epoll_fd, &shared.wake_fd, TOKEN_WAKE)?;
        epoll_add(&epoll_fd, &timer_fd, TOKEN_TIMER)?;
        Ok(Self {
            hooks,
            shared,
            host,
            allow_virtual: false,
            epoll: epoll_fd,
            timer_fd,
            inotify: None,
            own_nodes: HashSet::new(),
            devices: Vec::new(),
            pending_grabs: Vec::new(),
            failed: HashMap::new(),
            udev_rescanned: HashSet::new(),
            rescan_at: None,
            next_device_id: 1,
            next_pending_id: 1,
            keyboard: None,
            framer: OutputFramer::new(),
            router: OutputRouter::new(),
            deadline: None,
            last_tick_deadline: None,
            static_warnings: Vec::new(),
            uinput_warning: None,
            device_warnings: Vec::new(),
            kwin_warning: None,
            logind_warning: None,
            session_active: true,
            session_locked: false,
            wants_keys: false,
            kwin: None,
            logind: None,
        })
    }

    /// The clone that takes outputs nothing else claims: a mouse before a key node.
    fn primary_id(&self) -> Option<u64> {
        self.devices
            .iter()
            .find(|d| !d.desc.is_key_node)
            .or_else(|| self.devices.first())
            .map(|d| d.id)
    }

    fn device_index(&self, id: u64) -> Option<usize> {
        self.devices.iter().position(|d| d.id == id)
    }

    /// The clone an output release of `code` goes to: the source's own, else one whose
    /// mouse does not hold the button itself.
    fn clone_holding(&self, code: u16, source: Option<u64>) -> Option<u64> {
        self.devices
            .iter()
            .filter(|d| d.clone.down.contains(&code))
            .min_by_key(|d| (Some(d.id) != source, d.forwarded.contains(&code)))
            .map(|d| d.id)
    }

    /// Release `code` on every clone but `released`'s. The engine counts the holders of a
    /// button across all mice and reports one release, while each clone has its own state:
    /// a remap on one mouse and a click on another can leave the button down on both. A
    /// clone whose own mouse still holds the button keeps it until that mouse lets go.
    fn release_other_clones(&mut self, released: u64, code: u16) {
        if let Some(button) = button_from_evdev(code) {
            self.router.forget_button(button);
        }
        let stale: Vec<u64> = self
            .devices
            .iter()
            .filter(|d| {
                d.id != released && d.clone.down.contains(&code) && !d.forwarded.contains(&code)
            })
            .map(|d| d.id)
            .collect();
        for id in stale {
            let release = InputEvent::new(EventType::KEY.0, code, 0);
            self.emit_framed(OutputTarget::Mouse(id), release);
        }
    }

    fn ensure_keyboard(&mut self) {
        if self.keyboard.is_some() {
            return;
        }
        match self.host.create_keyboard() {
            Ok(sink) => {
                self.keyboard = Some(VirtualOutput::new(sink));
                self.uinput_warning = None;
            }
            Err(e) => {
                log::warn!("cannot create virtual keyboard on /dev/uinput: {e}");
                self.uinput_warning = Some(format!(
                    "cannot create virtual keyboard on /dev/uinput: {e}; {RULES_NOTE}"
                ));
            }
        }
        self.publish_warnings();
    }

    fn publish_warnings(&self) {
        let mut failed: Vec<&FailedGrab> = self.failed.values().collect();
        failed.sort_by(|a, b| a.path.cmp(&b.path));
        let pending = self.pending_grabs.iter().filter(|p| p.warned).map(|p| {
            let held = if p.desc.is_key_node {
                "keys"
            } else {
                "buttons"
            };
            format!(
                "{} is not grabbed yet: waiting for its {held} to be released",
                p.desc.name
            )
        });
        let mut warnings: Vec<String> = Vec::new();
        for warning in self
            .static_warnings
            .iter()
            .chain(&self.uinput_warning)
            .chain(&self.kwin_warning)
            .chain(&self.logind_warning)
            .chain(&self.device_warnings)
            .chain(failed.iter().map(|f| &f.warning))
            .cloned()
            .chain(pending)
        {
            if !warnings.contains(&warning) {
                warnings.push(warning);
            }
        }
        lock_state(&self.shared).status.warnings = warnings;
    }

    fn publish_grabbed(&self) {
        lock_state(&self.shared).status.grabbed_devices =
            self.devices.iter().map(|d| d.desc.name.clone()).collect();
    }

    fn wants(&self, descriptor: &DeviceDescriptor) -> bool {
        lock_hooks(&self.hooks).wants_device(descriptor)
    }

    /// Bring grabs in line with the devices present and what the hooks want.
    fn reconcile(&mut self, batch: &InotifyBatch) {
        self.ensure_keyboard();
        self.device_warnings.clear();
        let mut candidates = self.host.enumerate();
        for c in &mut candidates {
            c.desc.is_key_node =
                !c.is_virtual && device_eligibility(c.traits) == Eligibility::KeyNode;
        }
        self.wants_keys = lock_hooks(&self.hooks).wants_keys();
        let allow_virtual = self.allow_virtual;
        let usable =
            |c: &Candidate| !is_own_virtual_name(&c.desc.name) && (allow_virtual || !c.is_virtual);
        lock_state(&self.shared).devices = candidates
            .iter()
            .filter(|c| usable(c))
            .map(|c| c.desc.clone())
            .collect();

        // A re-added node starts over; new permissions clear permission failures.
        self.failed.retain(|_, f| {
            !batch.fresh.contains(&f.path) && !(f.permission && batch.attrib.contains(&f.path))
        });

        let now = now_micros();
        self.udev_rescanned
            .retain(|id| candidates.iter().any(|c| c.identity == *id));
        let mut wanted = Vec::new();
        for candidate in candidates.iter().filter(|c| usable(c)) {
            if !candidate.udev_ready {
                if self.udev_rescanned.insert(candidate.identity) {
                    self.rescan_at = Some(now + UDEV_RESCAN_US);
                }
                continue;
            }
            if !self.session_active || !self.wants(&candidate.desc) {
                continue;
            }
            match device_eligibility(candidate.traits) {
                Eligibility::Eligible => wanted.push(candidate.clone()),
                // Never a virtual one, so not listed above means not a key node.
                Eligibility::KeyNode if candidate.desc.is_key_node => {
                    wanted.push(candidate.clone());
                }
                Eligibility::KeyNode => {}
                Eligibility::CombinedNotAllowed => self.device_warnings.push(format!(
                    "skipped {}: combined mouse and keyboard node; see packaging/linux/README.md \
                     to add your mouse",
                    candidate.desc.name
                )),
                Eligibility::NotAMouse => {}
            }
        }
        let is_wanted = |id: DeviceIdentity| wanted.iter().any(|c| c.identity == id);
        self.failed.retain(|id, _| is_wanted(*id));

        let mut i = 0;
        while i < self.pending_grabs.len() {
            if is_wanted(self.pending_grabs[i].identity) {
                i += 1;
            } else {
                let pending = self.pending_grabs.remove(i);
                epoll_delete_source(&self.epoll, pending.source.as_ref());
            }
        }
        let mut i = 0;
        while i < self.devices.len() {
            let device = &mut self.devices[i];
            let wanted_now = is_wanted(device.identity);
            // Like the grab, the ungrab of a key node waits for its keys: the desktop
            // never saw the press of a consumed one.
            device.retiring = !wanted_now
                && self.session_active
                && device.desc.is_key_node
                && !device.down.is_empty()
                && candidates.iter().any(|c| c.identity == device.identity);
            if wanted_now || device.retiring {
                i += 1;
            } else {
                let identity = self.devices[i].identity;
                if candidates.iter().any(|c| c.identity == identity) {
                    self.release_device_at(i, "no longer wanted");
                } else {
                    self.release_gone_device(i, "device removed");
                }
            }
        }

        for candidate in wanted {
            let id = candidate.identity;
            if self.devices.iter().any(|d| d.identity == id)
                || self.pending_grabs.iter().any(|p| p.identity == id)
                || self.failed.get(&id).is_some_and(|f| f.retry_at > now)
            {
                continue;
            }
            let fresh =
                batch.fresh.contains(&candidate.path) && !batch.attrib.contains(&candidate.path);
            self.grab_candidate(candidate, fresh);
        }

        self.publish_grabbed();
        self.router.set_primary(self.primary_id());
        self.publish_warnings();
    }

    fn grab_failed(
        &mut self,
        identity: DeviceIdentity,
        path: &Path,
        warning: String,
        permission: bool,
    ) {
        log::warn!("{warning}");
        let failed = self.failed.entry(identity).or_insert_with(|| FailedGrab {
            path: path.to_path_buf(),
            backoff: Backoff::new(GRAB_RETRY_FIRST, GRAB_RETRY_MAX),
            retry_at: 0,
            warning: String::new(),
            permission,
        });
        failed.retry_at = now_micros() + failed.backoff.next_delay().as_micros() as u64;
        failed.warning = warning;
        failed.permission = permission;
    }

    fn grab_candidate(&mut self, candidate: Candidate, fresh: bool) {
        let Candidate {
            path,
            identity,
            desc,
            ..
        } = candidate;
        let mut source = match self.host.open(&path) {
            Ok(source) => source,
            Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
                // udev applies the ACL shortly after creating a node: wait for ATTRIB.
                if !fresh {
                    let warning =
                        format!("permission denied opening {}; {RULES_NOTE}", path.display());
                    self.grab_failed(identity, &path, warning, true);
                }
                return;
            }
            Err(e) => {
                let warning = format!("cannot open {}: {e}", desc.name);
                self.grab_failed(identity, &path, warning, false);
                return;
            }
        };
        // Try the grab even with a button down: a device held by another program sends us
        // no events, so deferring it would wait forever and forget the retries.
        if held_down(source.as_ref()) && source.grab().is_ok() {
            let _ = source.ungrab();
            self.defer_grab(source, path, identity, desc);
        } else {
            self.finish_grab(source, path, identity, desc);
        }
    }

    fn defer_grab(
        &mut self,
        source: Box<dyn Source>,
        path: PathBuf,
        identity: DeviceIdentity,
        desc: DeviceDescriptor,
    ) {
        let id = self.next_pending_id;
        self.next_pending_id += 1;
        if let Err(e) = epoll_add_source(&self.epoll, source.as_ref(), TOKEN_PENDING_BASE + id) {
            let warning = format!("cannot watch {}: {e}", desc.name);
            self.grab_failed(identity, &path, warning, false);
            return;
        }
        log::info!(
            "deferring grab of {} until its keys and buttons are released",
            desc.name
        );
        self.failed.remove(&identity);
        self.pending_grabs.push(PendingGrab {
            id,
            path,
            identity,
            desc,
            source,
            warn_at: now_micros() + PENDING_WARNING_AFTER_US,
            warned: false,
        });
    }

    /// Grab first, then create the clone: a device held by another program must not
    /// make a uinput device appear and disappear.
    fn finish_grab(
        &mut self,
        mut source: Box<dyn Source>,
        path: PathBuf,
        identity: DeviceIdentity,
        desc: DeviceDescriptor,
    ) {
        if let Err(e) = source.grab() {
            let warning = if e.raw_os_error() == Some(EBUSY) {
                format!("{} is in use by another program", desc.name)
            } else {
                format!("cannot grab {}: {e}", desc.name)
            };
            let permission = e.kind() == io::ErrorKind::PermissionDenied;
            self.grab_failed(identity, &path, warning, permission);
            return;
        }
        // A press between the key check and the grab was also seen by the desktop.
        if let Err(e) = discard_input(source.as_mut()) {
            let _ = source.ungrab();
            let warning = format!("cannot read {}: {e}", desc.name);
            self.grab_failed(identity, &path, warning, false);
            return;
        }
        if held_down(source.as_ref()) {
            let _ = source.ungrab();
            self.defer_grab(source, path, identity, desc);
            return;
        }
        let clone = match source.create_clone(&desc.name) {
            Ok(clone) => clone,
            Err(e) => {
                let _ = source.ungrab();
                let warning = format!(
                    "cannot create uinput clone for {}: {e}; {RULES_NOTE}",
                    desc.name
                );
                self.grab_failed(identity, &path, warning, false);
                return;
            }
        };
        let id = self.next_device_id;
        if let Err(e) = epoll_add_source(&self.epoll, source.as_ref(), TOKEN_DEVICE_BASE + id) {
            let _ = source.ungrab();
            let warning = format!("cannot watch {}: {e}", desc.name);
            self.grab_failed(identity, &path, warning, false);
            return;
        }
        self.next_device_id += 1;
        self.failed.remove(&identity);
        log::info!("grabbed {} ({})", desc.name, path.display());
        let source_hi = source.hi_res();
        self.devices.push(GrabbedDevice {
            id,
            path,
            identity,
            desc,
            source,
            clone: VirtualOutput::new(clone),
            frames: FrameSplitter::new(),
            dropping: false,
            forwarded: BTreeSet::new(),
            down: BTreeSet::new(),
            source_hi,
            triggers: BTreeMap::new(),
            retiring: false,
        });
        self.router.set_primary(self.primary_id());
    }

    fn handle_pending_readable(&mut self, pending_id: u64) {
        let Some(idx) = self.pending_grabs.iter().position(|p| p.id == pending_id) else {
            return;
        };
        // Pre-grab input is discarded: the desktop already received it.
        let ready = discard_input(self.pending_grabs[idx].source.as_mut())
            .and_then(|()| self.pending_grabs[idx].source.keys_down())
            .map(|codes| !blocks_grab(&codes));
        if matches!(ready, Ok(false)) {
            return;
        }
        let pending = self.pending_grabs.remove(idx);
        epoll_delete_source(&self.epoll, pending.source.as_ref());
        if ready.is_ok() {
            self.finish_grab(pending.source, pending.path, pending.identity, pending.desc);
        }
        self.publish_grabbed();
        self.publish_warnings();
    }

    /// Call `on_input` and queue the passed originals and outputs under the same lock.
    fn call_on_input(
        &mut self,
        device: u64,
        input: McInput,
        originals: &[InputEvent],
    ) -> Disposition {
        self.call_on_input_forwarding(device, input, originals, false)
    }

    /// Like [`Self::call_on_input`]; with `always_forward` the originals are queued
    /// as passed even when `on_input` consumes them.
    fn call_on_input_forwarding(
        &mut self,
        device: u64,
        input: McInput,
        originals: &[InputEvent],
        always_forward: bool,
    ) -> Disposition {
        let mut hooks = lock_hooks(&self.hooks);
        let now = now_timestamp();
        let (disposition, outputs) = hooks.on_input(input, now);
        let deadline = hooks.next_deadline();
        let mut state = lock_state(&self.shared);
        if always_forward || disposition == Disposition::Pass {
            state
                .queue
                .extend(originals.iter().map(|event| Queued::Passed {
                    device,
                    event: *event,
                }));
        }
        // A key node has no pointer: its outputs go to the mouse that acted last.
        let origin = self
            .devices
            .iter()
            .any(|d| d.id == device && !d.desc.is_key_node)
            .then_some(device);
        state
            .queue
            .extend(outputs.into_iter().map(|event| Queued::Output {
                event,
                source: origin,
            }));
        drop(state);
        drop(hooks);
        self.deadline = deadline;
        disposition
    }

    /// Queue an event the engine never sees. Does not take the Hooks lock.
    fn pass(&self, device: u64, event: InputEvent) {
        lock_state(&self.shared)
            .queue
            .push_back(Queued::Passed { device, event });
    }

    /// Write everything queued to the virtual devices, in order.
    fn drain_queue(&mut self) {
        let queued = std::mem::take(&mut lock_state(&self.shared).queue);
        if !self.session_active {
            return;
        }
        for item in queued {
            match item {
                Queued::Passed { device, event } => {
                    self.emit_framed(OutputTarget::Mouse(device), event);
                    if event.event_type() == EventType::KEY
                        && event.value() == 0
                        && button_from_evdev(event.code()).is_some()
                    {
                        self.release_other_clones(device, event.code());
                    }
                }
                Queued::Action(device) => self.router.note_action(device),
                Queued::Output {
                    event: OutputEvent::Spawn { argv },
                    ..
                } => spawn::spawn_detached(argv),
                Queued::Output { event, source } => {
                    let clone_holder = match &event {
                        OutputEvent::Button {
                            button,
                            pressed: false,
                        } => button_to_evdev(*button)
                            .and_then(|code| self.clone_holding(code.0, source)),
                        _ => None,
                    };
                    for RoutedEvent { target, event } in
                        self.router.route_with_holder(event, source, clone_holder)
                    {
                        self.emit_framed(target, event);
                        if let OutputTarget::Mouse(device) = target
                            && event.event_type() == EventType::KEY
                            && event.value() == 0
                        {
                            self.release_other_clones(device, event.code());
                        }
                    }
                }
            }
        }
        self.flush_frames();
    }

    fn release_device_at(&mut self, idx: usize, reason: &str) {
        let id = self.devices[idx].id;
        epoll_delete_source(&self.epoll, self.devices[idx].source.as_ref());
        self.release_source_buttons(idx);
        self.devices[idx].clone.release_all();

        let mut removed = self.devices.remove(idx);
        self.router.forget_device(id);
        self.router.set_primary(self.primary_id());
        log::info!(
            "released {} ({}, {reason})",
            removed.desc.name,
            removed.path.display()
        );
        let _ = removed.source.ungrab();
        self.publish_grabbed();
    }

    /// Release a grabbed device that disappeared, which also ends every macro.
    fn release_gone_device(&mut self, idx: usize, reason: &str) {
        self.release_source_buttons(idx);
        self.stop_macros();
        self.release_device_at(idx, reason);
    }

    /// Stop every macro and inject what releases it.
    fn stop_macros(&mut self) {
        {
            let mut hooks = lock_hooks(&self.hooks);
            let outputs = hooks.stop_macros(now_timestamp());
            self.deadline = hooks.next_deadline();
            self.queue_outputs(outputs);
        }
        self.drain_queue();
    }

    /// Tell the engine that every button the device holds was released.
    fn release_source_buttons(&mut self, idx: usize) {
        let id = self.devices[idx].id;
        self.devices[idx].forwarded.clear();
        for code in std::mem::take(&mut self.devices[idx].down) {
            if let Some(button) = button_from_evdev(code) {
                let release = InputEvent::new(EventType::KEY.0, code, 0);
                self.call_on_input(id, McInput::ButtonUp(button), &[release]);
            }
        }
        let triggers = std::mem::take(&mut self.devices[idx].triggers);
        let mut released = Vec::new();
        for &(key, _) in triggers.values() {
            if released.contains(&key) {
                continue;
            }
            released.push(key);
            let originals: Vec<InputEvent> = triggers
                .iter()
                .filter(|(_, (k, d))| *k == key && *d == Disposition::Pass)
                .map(|(code, _)| InputEvent::new(EventType::KEY.0, *code, 0))
                .collect();
            let forward = !originals.is_empty();
            self.call_on_input_forwarding(
                id,
                McInput::ButtonUp(Button::Key(key)),
                &originals,
                forward,
            );
        }
        self.drain_queue();
    }

    fn set_session_active(&mut self, active: bool) {
        if active == self.session_active {
            return;
        }
        if active {
            self.session_active = true;
            self.reconcile(&InotifyBatch::default());
            return;
        }
        self.drain_queue();
        for idx in 0..self.devices.len() {
            self.release_source_buttons(idx);
        }
        self.stop_macros();
        // Release everything on every virtual device before giving up any grab.
        for device in &mut self.devices {
            device.clone.release_all();
        }
        if let Some(keyboard) = &mut self.keyboard {
            keyboard.release_all();
        }
        while let Some(last) = self.devices.len().checked_sub(1) {
            self.release_device_at(last, "session inactive");
        }
        for pending in std::mem::take(&mut self.pending_grabs) {
            epoll_delete_source(&self.epoll, pending.source.as_ref());
        }
        self.failed.clear();
        self.session_active = false;
        self.publish_warnings();
    }

    fn set_session_locked(&mut self, locked: bool) {
        if locked == self.session_locked {
            return;
        }
        self.session_locked = locked;
        if locked {
            self.stop_macros();
        }
    }

    fn event_loop(&mut self) -> Result<(), PlatformError> {
        let mut events: Vec<epoll::Event> = Vec::with_capacity(32);
        loop {
            if self.handle_shared_actions() {
                return Ok(());
            }
            events.clear();
            let n = wait_events(|| epoll::wait(&self.epoll, spare_capacity(&mut events), None))
                .map_err(|e| PlatformError::Io(io::Error::from(e)))?;
            let tokens: Vec<u64> = events.iter().take(n).map(|e| e.data.u64()).collect();

            for token in tokens {
                match token {
                    TOKEN_WAKE => clear_fd(&self.shared.wake_fd),
                    TOKEN_TIMER => clear_fd(&self.timer_fd),
                    TOKEN_INOTIFY => {
                        let batch = self.drain_inotify();
                        if batch.changed {
                            self.reconcile(&batch);
                        }
                    }
                    token if token >= TOKEN_PENDING_BASE => {
                        self.handle_pending_readable(token - TOKEN_PENDING_BASE);
                    }
                    token if token >= TOKEN_DEVICE_BASE => {
                        if let Some(idx) = self.device_index(token - TOKEN_DEVICE_BASE) {
                            self.handle_device_readable(idx);
                        }
                    }
                    _ => {}
                }
                if self.handle_shared_actions() {
                    return Ok(());
                }
            }
        }
    }

    /// Drain commands queued by [`Control`] and D-Bus/logind callbacks, then run due
    /// timers. Returns true on shutdown.
    fn handle_shared_actions(&mut self) -> bool {
        let (active, refresh, reread, shutdown, kwin_state, session, locked, logind_warning) = {
            let mut state = lock_state(&self.shared);
            (
                std::mem::take(&mut state.pending_active),
                std::mem::take(&mut state.refresh),
                std::mem::take(&mut state.reread_deadline),
                state.shutdown,
                state.pending_kwin_state.take(),
                state.pending_session_active.take(),
                state.pending_session_locked.take(),
                state.pending_logind_warning.take(),
            )
        };

        // Before the session change: releases queued in the same wake-up must land.
        self.drain_queue();
        if let Some((enabled, warning)) = kwin_state {
            log::debug!("app_detection={enabled} warning={warning:?}");
            lock_state(&self.shared).status.app_detection = enabled;
            self.kwin_warning = warning;
            self.publish_warnings();
        }
        if let Some(warning) = logind_warning {
            self.logind_warning = Some(warning);
            self.publish_warnings();
        }
        if let Some(active) = session {
            self.set_session_active(active);
        }
        if let Some(locked) = locked {
            self.set_session_locked(locked);
        }
        if shutdown {
            return true;
        }
        for raw in active {
            let app = kwin::app_info_from_event(&raw);
            {
                let mut hooks = lock_hooks(&self.hooks);
                let outputs = hooks.on_active_app(app, now_timestamp());
                self.deadline = hooks.next_deadline();
                self.queue_outputs(outputs);
            }
            self.drain_queue();
        }
        if refresh {
            self.reconcile(&InotifyBatch::default());
        }
        if reread {
            self.read_deadline();
        }
        self.run_timers();
        false
    }

    /// Queue outputs that have no source device. Call with the Hooks lock held.
    fn queue_outputs(&self, outputs: Vec<OutputEvent>) {
        lock_state(&self.shared)
            .queue
            .extend(outputs.into_iter().map(|event| Queued::Output {
                event,
                source: None,
            }));
    }

    fn read_deadline(&mut self) {
        self.deadline = lock_hooks(&self.hooks).next_deadline();
    }

    /// Tick the engine, retry grabs and raise delayed warnings, then arm the timer.
    fn run_timers(&mut self) {
        let now = now_micros();
        if let Some(deadline) = self.deadline
            && deadline.as_micros() <= now
        {
            {
                let mut hooks = lock_hooks(&self.hooks);
                let outputs = hooks.on_tick(Timestamp::from_micros(now));
                self.deadline = hooks.next_deadline();
                self.queue_outputs(outputs);
            }
            self.last_tick_deadline = Some(deadline);
            self.drain_queue();
        }

        let rescan = self.rescan_at.is_some_and(|at| at <= now);
        if rescan || self.failed.values().any(|f| f.retry_at <= now) {
            if rescan {
                self.rescan_at = None;
            }
            self.reconcile(&InotifyBatch::default());
        }

        let mut warn = false;
        for pending in &mut self.pending_grabs {
            if !pending.warned && pending.warn_at <= now {
                pending.warned = true;
                warn = true;
            }
        }
        if warn {
            self.publish_warnings();
        }
        self.arm_timer(self.next_wakeup(now));
    }

    /// Microseconds (monotonic) of the next timed task.
    fn next_wakeup(&self, now: u64) -> Option<u64> {
        let tick = self.deadline.map(|deadline| {
            // An engine that keeps the same past deadline is retried every millisecond.
            if deadline.as_micros() <= now && self.last_tick_deadline == Some(deadline) {
                now + 1_000
            } else {
                deadline.as_micros()
            }
        });
        tick.into_iter()
            .chain(self.rescan_at)
            .chain(self.failed.values().map(|f| f.retry_at))
            .chain(
                self.pending_grabs
                    .iter()
                    .filter(|p| !p.warned)
                    .map(|p| p.warn_at),
            )
            .min()
    }

    fn arm_timer(&self, at: Option<u64>) {
        // A zero `it_value` disarms the timer.
        let wait_us = at.map_or(0, |at| at.saturating_sub(now_micros()).max(1));
        let spec = Itimerspec {
            it_interval: Timespec {
                tv_sec: 0,
                tv_nsec: 0,
            },
            it_value: Timespec {
                tv_sec: (wait_us / 1_000_000) as _,
                tv_nsec: ((wait_us % 1_000_000) * 1_000) as _,
            },
        };
        if let Err(e) =
            retry_on_intr(|| timerfd_settime(&self.timer_fd, TimerfdTimerFlags::empty(), &spec))
        {
            log::warn!("timerfd_settime failed: {e}");
        }
    }

    fn drain_inotify(&mut self) -> InotifyBatch {
        let mut changes = Vec::new();
        if let Some(fd) = self.inotify.as_ref() {
            let mut buf = [MaybeUninit::<u8>::uninit(); 4096];
            let mut reader = inotify::Reader::new(fd, &mut buf);
            loop {
                match reader.next() {
                    Ok(event) => {
                        if let Some(name) = event.file_name() {
                            let file_name = OsStr::from_bytes(name.to_bytes());
                            changes.push((Path::new(INPUT_DIR).join(file_name), event.events()));
                        }
                    }
                    Err(Errno::INTR) => continue,
                    Err(_) => break,
                }
            }
        }
        self.filter_inotify(changes)
    }

    /// Drop the events of our own virtual devices.
    fn filter_inotify(&mut self, changes: Vec<(PathBuf, inotify::ReadFlags)>) -> InotifyBatch {
        use inotify::ReadFlags as Flags;
        let mut batch = InotifyBatch::default();
        for (path, flags) in changes {
            if flags.intersects(Flags::DELETE | Flags::MOVED_FROM) {
                if self.own_nodes.remove(&path) {
                    continue;
                }
            } else if self.host.is_own_node(&path) {
                self.own_nodes.insert(path);
                continue;
            }
            batch.changed = true;
            if flags.intersects(Flags::CREATE | Flags::MOVED_TO) {
                batch.fresh.insert(path.clone());
            }
            if flags.contains(Flags::ATTRIB) {
                batch.attrib.insert(path);
            }
        }
        batch
    }

    fn handle_device_readable(&mut self, idx: usize) {
        loop {
            match self.devices[idx].source.read() {
                Ok(events) if events.is_empty() => break,
                Ok(events) => {
                    for event in events {
                        if self.process_event(idx, event) {
                            break;
                        }
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => {
                    log::warn!("read failed on {}: {e}", self.devices[idx].path.display());
                    self.release_gone_device(idx, "read error / device disappeared");
                    return;
                }
            }
        }
        let device = &self.devices[idx];
        if device.retiring && device.down.is_empty() {
            self.release_device_at(idx, "no longer wanted");
            self.publish_warnings();
        }
    }

    /// Returns true after a resync: the rest of the batch is stale.
    fn process_event(&mut self, idx: usize, event: InputEvent) -> bool {
        let device = &mut self.devices[idx];
        if device.dropping {
            if is_syn_report(&event) {
                device.dropping = false;
                self.resync(idx);
                return true;
            }
        } else if event.event_type() == EventType::SYNCHRONIZATION
            && event.code() == SynchronizationCode::SYN_DROPPED.0
        {
            device.dropping = true;
            device.frames.clear();
        } else {
            for frame in device.frames.push([event]) {
                self.process_frame(idx, frame);
            }
        }
        false
    }

    /// The kernel dropped events: feed the releases that were lost.
    fn resync(&mut self, idx: usize) {
        // EVIOCGKEY deletes queued key events, so empty the queue first.
        if discard_input(self.devices[idx].source.as_mut()).is_err() {
            return;
        }
        let Ok(actual) = self.devices[idx].source.keys_down() else {
            return;
        };
        let lost: Vec<InputEvent> = self.devices[idx]
            .down
            .iter()
            .filter(|code| !actual.contains(code))
            .map(|code| InputEvent::new(EventType::KEY.0, *code, 0))
            .collect();
        if !lost.is_empty() {
            self.process_frame(idx, lost);
        }
    }

    fn process_frame(&mut self, idx: usize, frame: Vec<InputEvent>) {
        if !self.session_active {
            return;
        }
        let id = self.devices[idx].id;
        let source_hi = self.devices[idx].source_hi;
        let roles = classify_wheel_events(&frame);
        let note_action = !self.devices[idx].desc.is_key_node
            && frame.iter().zip(&roles).any(|(event, role)| {
                event.event_type() == EventType::KEY || !matches!(role, WheelRole::Other)
            });
        if note_action {
            lock_state(&self.shared).queue.push_back(Queued::Action(id));
        }
        let mut hi_disposition: [Option<Disposition>; 2] = [None, None];
        let mut deferred_low: Vec<(InputEvent, WheelAxis)> = Vec::new();

        for (event, role) in frame.into_iter().zip(roles) {
            match role {
                WheelRole::HiRes(axis) => {
                    let delta = event.value();
                    let disposition =
                        self.call_on_input(id, McInput::Wheel { axis, delta }, &[event]);
                    hi_disposition[axis_idx(axis)] = Some(disposition);
                }
                WheelRole::PairedLowRes(axis) => match hi_disposition[axis_idx(axis)] {
                    Some(Disposition::Pass) => self.pass(id, event),
                    Some(Disposition::Consume) => {}
                    None => deferred_low.push((event, axis)),
                },
                WheelRole::ClassicLowRes(axis) => {
                    let delta = classic_wheel_delta(event.value());
                    let hi = InputEvent::new(EventType::RELATIVE.0, hi_res_rel(axis).0, delta);
                    let both = [hi, event];
                    let originals = if source_hi[axis_idx(axis)] {
                        &both[1..]
                    } else {
                        &both[..]
                    };
                    self.call_on_input(id, McInput::Wheel { axis, delta }, originals);
                }
                WheelRole::Other => match event.event_type() {
                    EventType::SYNCHRONIZATION if is_syn_report(&event) => {}
                    EventType::KEY => {
                        let pressed = event.value() == 1;
                        if pressed {
                            self.devices[idx].down.insert(event.code());
                        } else if event.value() == 0 {
                            self.devices[idx].down.remove(&event.code());
                        }
                        match button_from_evdev(event.code()) {
                            Some(button) if pressed || event.value() == 0 => {
                                let input = if pressed {
                                    McInput::ButtonDown(button)
                                } else {
                                    McInput::ButtonUp(button)
                                };
                                let disposition = self.call_on_input(id, input, &[event]);
                                let forwarded = &mut self.devices[idx].forwarded;
                                if pressed && disposition == Disposition::Pass {
                                    forwarded.insert(event.code());
                                } else {
                                    forwarded.remove(&event.code());
                                }
                            }
                            // Autorepeat of a button: its press may have been consumed.
                            Some(_) => {}
                            None => self.process_key(idx, event),
                        }
                    }
                    _ => self.pass(id, event),
                },
            }
        }

        for (event, axis) in deferred_low {
            if hi_disposition[axis_idx(axis)] == Some(Disposition::Pass) {
                self.pass(id, event);
            }
        }
        self.drain_queue();
    }

    /// A keyboard key: a key trigger while `wants_keys`, else forwarded without a lock.
    /// The same key on both sides of the keyboard is one trigger, down while either is.
    fn process_key(&mut self, idx: usize, event: InputEvent) {
        let id = self.devices[idx].id;
        let code = event.code();
        match (
            event.value(),
            self.devices[idx].triggers.get(&code).copied(),
        ) {
            (1, None) if self.wants_keys => {
                let Some(key) = key_from_evdev(code) else {
                    return self.pass(id, event);
                };
                let other = self.devices[idx].triggers.values().find(|(k, _)| *k == key);
                let disposition = match other.map(|&(_, d)| d) {
                    Some(disposition) => {
                        if disposition == Disposition::Pass {
                            self.pass(id, event);
                        }
                        disposition
                    }
                    None => {
                        let input = McInput::ButtonDown(Button::Key(key));
                        self.call_on_input(id, input, &[event])
                    }
                };
                self.devices[idx].triggers.insert(code, (key, disposition));
            }
            (0, Some((key, disposition))) => {
                self.devices[idx].triggers.remove(&code);
                if !self.devices[idx].triggers.values().any(|(k, _)| *k == key) {
                    self.call_on_input_forwarding(
                        id,
                        McInput::ButtonUp(Button::Key(key)),
                        &[event],
                        disposition == Disposition::Pass,
                    );
                } else if disposition == Disposition::Pass {
                    self.pass(id, event);
                }
            }
            // Autorepeat of a consumed press.
            (_, Some((_, Disposition::Consume))) => {}
            _ => self.pass(id, event),
        }
    }

    fn emit_framed(&mut self, target: OutputTarget, event: InputEvent) {
        for (frame_target, events) in self.framer.push(target, event) {
            self.write_frame(frame_target, &events);
        }
    }

    fn flush_frames(&mut self) {
        for (target, events) in self.framer.flush() {
            self.write_frame(target, &events);
        }
    }

    fn write_frame(&mut self, target: OutputTarget, events: &[InputEvent]) {
        match target {
            OutputTarget::Keyboard => {
                self.ensure_keyboard();
                if let Some(keyboard) = self.keyboard.as_mut()
                    && let Err(e) = keyboard.emit(events)
                {
                    log::warn!("failed to inject keyboard events: {e}");
                }
            }
            OutputTarget::Mouse(id) => {
                let idx = self
                    .device_index(id)
                    .or_else(|| (!self.devices.is_empty()).then_some(0));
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

    fn cleanup(&mut self) {
        self.drain_queue();
        while let Some(last) = self.devices.len().checked_sub(1) {
            self.release_device_at(last, "shutdown");
        }
        for pending in std::mem::take(&mut self.pending_grabs) {
            epoll_delete_source(&self.epoll, pending.source.as_ref());
        }
        if let Some(keyboard) = &mut self.keyboard {
            keyboard.release_all();
        }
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
