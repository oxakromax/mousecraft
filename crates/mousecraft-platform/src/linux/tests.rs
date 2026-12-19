//! Loop decisions, exercised with fake devices.

mod grab_rules;
mod lock;

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::mpsc;

use evdev::{KeyCode, RelativeAxisCode};
use mousecraft_core::{AppInfo, Button, Key};

use super::translate::{DeviceTraits, EXTRA_BUTTONS};
use super::*;

type Frames = Rc<RefCell<Vec<Vec<InputEvent>>>>;
type InputFn = Box<dyn FnMut(McInput) -> (Disposition, Vec<OutputEvent>) + Send>;
type TickFn = Box<dyn FnMut(Timestamp) -> Vec<OutputEvent> + Send>;

struct State {
    wants: bool,
    wants_keys: bool,
    /// Returned by the next `stop_macros`.
    macro_releases: Vec<OutputEvent>,
    stops: usize,
    deadline: Option<Timestamp>,
    on_input: InputFn,
    on_tick: TickFn,
    seen: Vec<McInput>,
}

impl Default for State {
    fn default() -> Self {
        Self {
            wants: true,
            wants_keys: false,
            macro_releases: Vec::new(),
            stops: 0,
            deadline: None,
            on_input: Box::new(|_| (Disposition::Pass, Vec::new())),
            on_tick: Box::new(|_| Vec::new()),
            seen: Vec::new(),
        }
    }
}

struct TestHooks(Arc<Mutex<State>>);

impl Hooks for TestHooks {
    fn on_input(&mut self, event: McInput, _now: Timestamp) -> (Disposition, Vec<OutputEvent>) {
        let mut state = self.0.lock().unwrap();
        state.seen.push(event);
        (state.on_input)(event)
    }

    fn on_tick(&mut self, now: Timestamp) -> Vec<OutputEvent> {
        (self.0.lock().unwrap().on_tick)(now)
    }

    fn next_deadline(&self) -> Option<Timestamp> {
        self.0.lock().unwrap().deadline
    }

    fn on_active_app(&mut self, _app: AppInfo, _now: Timestamp) -> Vec<OutputEvent> {
        Vec::new()
    }

    fn wants_device(&self, _device: &DeviceDescriptor) -> bool {
        self.0.lock().unwrap().wants
    }

    fn wants_keys(&self) -> bool {
        self.0.lock().unwrap().wants_keys
    }

    fn stop_macros(&mut self, _now: Timestamp) -> Vec<OutputEvent> {
        let mut state = self.0.lock().unwrap();
        state.stops += 1;
        std::mem::take(&mut state.macro_releases)
    }
}

struct Sink {
    frames: Frames,
    log: Rc<RefCell<Vec<String>>>,
    name: String,
}

impl OutputSink for Sink {
    fn emit(&mut self, events: &[InputEvent]) -> io::Result<()> {
        self.frames.borrow_mut().push(events.to_vec());
        for event in events {
            self.log
                .borrow_mut()
                .push(format!("{} {}={}", self.name, event.code(), event.value()));
        }
        Ok(())
    }
}

impl Drop for Sink {
    fn drop(&mut self) {
        self.log.borrow_mut().push(format!("{} dropped", self.name));
    }
}

/// What a fake device does, shared between the test and the backend.
#[derive(Default)]
struct Fake {
    reads: VecDeque<Vec<InputEvent>>,
    keys_down: Vec<u16>,
    /// Keys reported down once grabbed.
    keys_after_grab: Option<Vec<u16>>,
    open_errno: Option<i32>,
    grab_errno: Option<i32>,
    grabbed: bool,
    disconnected: bool,
    hi_res: [bool; 2],
}

struct FakeSource {
    name: String,
    fake: Rc<RefCell<Fake>>,
    world: Rc<World>,
}

impl Source for FakeSource {
    fn poll_fd(&self) -> Option<std::os::fd::BorrowedFd<'_>> {
        None
    }
    fn read(&mut self) -> io::Result<Vec<InputEvent>> {
        let mut fake = self.fake.borrow_mut();
        if fake.disconnected {
            return Err(io::Error::from_raw_os_error(19));
        }
        Ok(fake.reads.pop_front().unwrap_or_default())
    }
    fn keys_down(&self) -> io::Result<Vec<u16>> {
        let mut fake = self.fake.borrow_mut();
        // Like EVIOCGKEY, which deletes the queued key events of this client.
        for batch in &mut fake.reads {
            batch.retain(|event| event.event_type() != EventType::KEY);
        }
        Ok(fake.keys_down.clone())
    }
    fn grab(&mut self) -> io::Result<()> {
        self.world.log(format!("{} grab", self.name));
        let mut fake = self.fake.borrow_mut();
        if let Some(errno) = fake.grab_errno {
            return Err(io::Error::from_raw_os_error(errno));
        }
        fake.grabbed = true;
        if let Some(keys) = fake.keys_after_grab.take() {
            fake.keys_down = keys;
        }
        Ok(())
    }
    fn ungrab(&mut self) -> io::Result<()> {
        self.world.log(format!("{} ungrab", self.name));
        self.fake.borrow_mut().grabbed = false;
        Ok(())
    }
    fn hi_res(&self) -> [bool; 2] {
        self.fake.borrow().hi_res
    }
    fn create_clone(&self, _name: &str) -> io::Result<Box<dyn OutputSink>> {
        self.world.log(format!("{} clone", self.name));
        let frames = Frames::default();
        self.world
            .clones
            .borrow_mut()
            .insert(self.name.clone(), frames.clone());
        Ok(Box::new(Sink {
            frames,
            log: self.world.events.clone(),
            name: self.name.clone(),
        }))
    }
}

#[derive(Default)]
struct World {
    candidates: RefCell<Vec<Candidate>>,
    fakes: RefCell<HashMap<PathBuf, Rc<RefCell<Fake>>>>,
    clones: RefCell<HashMap<String, Frames>>,
    keyboard: Frames,
    events: Rc<RefCell<Vec<String>>>,
    own: RefCell<HashSet<PathBuf>>,
}

impl World {
    fn log(&self, line: String) {
        self.events.borrow_mut().push(line);
    }
}

struct FakeHost(Rc<World>);

impl Host for FakeHost {
    fn enumerate(&mut self) -> Vec<Candidate> {
        self.0.candidates.borrow().clone()
    }
    fn open(&mut self, path: &Path) -> io::Result<Box<dyn Source>> {
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        if let Some(errno) = self.0.fakes.borrow()[path].borrow().open_errno {
            return Err(io::Error::from_raw_os_error(errno));
        }
        Ok(Box::new(FakeSource {
            name,
            fake: self.0.fakes.borrow()[path].clone(),
            world: self.0.clone(),
        }))
    }
    fn create_keyboard(&mut self) -> io::Result<Box<dyn OutputSink>> {
        Ok(Box::new(Sink {
            frames: self.0.keyboard.clone(),
            log: self.0.events.clone(),
            name: "kbd".into(),
        }))
    }
    fn is_own_node(&self, path: &Path) -> bool {
        self.0.own.borrow().contains(path)
    }
}

struct Rig {
    backend: Backend,
    state: Arc<Mutex<State>>,
    world: Rc<World>,
}

fn path(n: u64) -> PathBuf {
    PathBuf::from(format!("/dev/input/event{n}"))
}

impl Rig {
    fn new() -> Self {
        let state = Arc::new(Mutex::new(State::default()));
        let hooks: Arc<Mutex<dyn Hooks>> = Arc::new(Mutex::new(TestHooks(state.clone())));
        let world = Rc::new(World::default());
        let shared = Arc::new(Shared::new().unwrap());
        let backend = Backend::new(hooks, shared, Box::new(FakeHost(world.clone()))).unwrap();
        Self {
            backend,
            state,
            world,
        }
    }

    /// Plug in a fake mouse `event<n>` without telling the backend.
    fn plug(&self, n: u64, fake: Fake) -> Rc<RefCell<Fake>> {
        let fake = Rc::new(RefCell::new(fake));
        self.world.fakes.borrow_mut().insert(path(n), fake.clone());
        self.world.candidates.borrow_mut().push(Candidate {
            path: path(n),
            identity: DeviceIdentity { rdev: n, ino: n },
            desc: DeviceDescriptor {
                name: format!("event{n}"),
                path: path(n).display().to_string(),
                vendor_id: 0,
                product_id: 0,
                is_pointer: true,
                is_key_node: false,
            },
            traits: DeviceTraits {
                udev_mouse: true,
                relative_pointer: true,
                ..Default::default()
            },
            is_virtual: false,
            udev_ready: true,
        });
        fake
    }

    /// Plug in a fake keyboard interface of a gaming mouse.
    fn plug_key_node(&self, n: u64, fake: Fake) -> Rc<RefCell<Fake>> {
        let fake = self.plug(n, fake);
        let mut candidates = self.world.candidates.borrow_mut();
        let candidate = candidates.last_mut().unwrap();
        candidate.desc.is_pointer = false;
        candidate.traits = DeviceTraits {
            udev_keyboard: true,
            mouse_keys: true,
            ..Default::default()
        };
        fake
    }

    /// Flip `wants_keys` the way the daemon does: change it, then refresh.
    fn set_wants_keys(&mut self, wants_keys: bool) {
        self.state.lock().unwrap().wants_keys = wants_keys;
        self.reconcile();
    }

    fn seen(&self) -> Vec<McInput> {
        self.state.lock().unwrap().seen.clone()
    }

    fn add(&mut self, n: u64, hi_res: [bool; 2]) -> Rc<RefCell<Fake>> {
        let fake = self.plug(
            n,
            Fake {
                hi_res,
                ..Default::default()
            },
        );
        self.reconcile();
        fake
    }

    fn reconcile(&mut self) {
        self.backend.reconcile(&InotifyBatch::default());
    }

    fn clone_frames(&self, n: u64) -> Vec<Vec<InputEvent>> {
        self.world.clones.borrow()[&format!("event{n}")]
            .borrow()
            .clone()
    }

    fn keyboard(&self) -> Vec<(u16, i32)> {
        flat(&self.world.keyboard.borrow())
    }

    fn frame(&mut self, idx: usize, events: &[InputEvent]) {
        let mut frame = events.to_vec();
        frame.push(syn());
        self.backend.process_frame(idx, frame);
    }

    fn on_input(&self, f: impl FnMut(McInput) -> (Disposition, Vec<OutputEvent>) + Send + 'static) {
        self.state.lock().unwrap().on_input = Box::new(f);
    }

    fn inject(&self, events: Vec<OutputEvent>) {
        ControlHandle {
            shared: self.backend.shared.clone(),
        }
        .inject(events);
    }

    fn warnings(&self) -> Vec<String> {
        lock_state(&self.backend.shared).status.warnings.clone()
    }

    fn count(&self, line: &str) -> usize {
        self.world
            .events
            .borrow()
            .iter()
            .filter(|l| *l == line)
            .count()
    }
}

fn flat(frames: &[Vec<InputEvent>]) -> Vec<(u16, i32)> {
    frames
        .iter()
        .flatten()
        .map(|e| (e.code(), e.value()))
        .collect()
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

fn out_key(key: Key, pressed: bool) -> OutputEvent {
    OutputEvent::Key { key, pressed }
}

fn out_button(button: Button, pressed: bool) -> OutputEvent {
    OutputEvent::Button { button, pressed }
}

fn consume(outputs: Vec<OutputEvent>) -> (Disposition, Vec<OutputEvent>) {
    (Disposition::Consume, outputs)
}

const HI: [bool; 2] = [true, true];

// Wheel framing.

#[test]
fn hi_res_pairs_follow_the_hi_res_disposition_in_either_order() {
    let mut rig = Rig::new();
    rig.add(1, HI);
    let hi = rel(RelativeAxisCode::REL_WHEEL_HI_RES, 120);
    let lo = rel(RelativeAxisCode::REL_WHEEL, 1);

    rig.on_input(|_| consume(Vec::new()));
    rig.frame(0, &[hi, lo]);
    rig.frame(0, &[lo, hi]);
    assert!(rig.clone_frames(1).is_empty());

    rig.on_input(|_| (Disposition::Pass, Vec::new()));
    rig.frame(0, &[hi, lo]);
    rig.frame(0, &[lo, hi]);
    assert_eq!(rig.clone_frames(1), vec![vec![hi, lo], vec![hi, lo]]);
    assert_eq!(rig.state.lock().unwrap().seen.len(), 4);
}

#[test]
fn hi_res_is_synthesized_only_for_the_axis_that_lacks_it() {
    let mut rig = Rig::new();
    rig.add(1, [true, false]);
    let v = rel(RelativeAxisCode::REL_WHEEL, 1);
    let h = rel(RelativeAxisCode::REL_HWHEEL, -1);
    rig.frame(0, &[v]);
    rig.frame(0, &[h]);
    assert_eq!(
        rig.clone_frames(1),
        vec![
            vec![v],
            vec![rel(RelativeAxisCode::REL_HWHEEL_HI_RES, -120), h]
        ]
    );
}

#[test]
fn double_click_produces_four_frames_on_the_clone() {
    let mut rig = Rig::new();
    rig.add(1, HI);
    rig.on_input(|event| match event {
        McInput::ButtonDown(Button::Back) => consume(
            [true, false, true, false]
                .map(|p| out_button(Button::Left, p))
                .to_vec(),
        ),
        _ => consume(Vec::new()),
    });
    rig.frame(0, &[key(KeyCode::BTN_SIDE, 1)]);
    let expected: Vec<_> = [1, 0, 1, 0]
        .map(|v| vec![key(KeyCode::BTN_LEFT, v)])
        .to_vec();
    assert_eq!(rig.clone_frames(1), expected);
}

// Ordering of the output queue.

#[test]
fn queued_inject_release_lands_before_a_newer_press() {
    let mut rig = Rig::new();
    rig.add(1, HI);
    rig.on_input(|event| match event {
        McInput::ButtonDown(_) => consume(vec![out_key(Key::A, true)]),
        _ => consume(Vec::new()),
    });
    rig.frame(0, &[key(KeyCode::BTN_SIDE, 1)]);
    rig.inject(vec![out_key(Key::A, false)]);
    rig.frame(0, &[key(KeyCode::BTN_EXTRA, 1)]);
    rig.backend.handle_shared_actions();
    let values: Vec<i32> = rig.keyboard().iter().map(|k| k.1).collect();
    assert_eq!(values, [1, 0, 1]);
}

#[test]
fn queued_inject_release_goes_to_the_older_mouse() {
    let mut rig = Rig::new();
    rig.add(1, HI);
    rig.add(2, HI);
    rig.on_input(|event| match event {
        McInput::ButtonDown(_) => consume(vec![out_button(Button::Middle, true)]),
        McInput::ButtonUp(Button::Forward) => consume(vec![out_button(Button::Middle, false)]),
        _ => consume(Vec::new()),
    });
    rig.frame(0, &[key(KeyCode::BTN_SIDE, 1)]);
    rig.inject(vec![out_button(Button::Middle, false)]);
    rig.frame(1, &[key(KeyCode::BTN_EXTRA, 1)]);
    rig.frame(1, &[key(KeyCode::BTN_EXTRA, 0)]);
    let middle = KeyCode::BTN_MIDDLE.0;
    assert_eq!(flat(&rig.clone_frames(1)), [(middle, 1), (middle, 0)]);
    assert_eq!(flat(&rig.clone_frames(2)), [(middle, 1), (middle, 0)]);
}

#[test]
fn two_mice_on_one_output_button_both_release() {
    let mut rig = Rig::new();
    rig.add(1, HI);
    rig.add(2, HI);
    rig.on_input(|event| match event {
        McInput::ButtonDown(_) => consume(vec![out_button(Button::Middle, true)]),
        McInput::ButtonUp(_) => consume(vec![out_button(Button::Middle, false)]),
        _ => (Disposition::Pass, Vec::new()),
    });
    rig.frame(0, &[key(KeyCode::BTN_SIDE, 1)]);
    rig.frame(1, &[key(KeyCode::BTN_EXTRA, 1)]);
    rig.frame(0, &[key(KeyCode::BTN_SIDE, 0)]);
    rig.frame(1, &[key(KeyCode::BTN_EXTRA, 0)]);
    let middle = KeyCode::BTN_MIDDLE.0;
    assert_eq!(flat(&rig.clone_frames(1)), [(middle, 1), (middle, 0)]);
    assert_eq!(flat(&rig.clone_frames(2)), [(middle, 1), (middle, 0)]);
}

#[test]
fn background_output_follows_the_last_device_that_acted() {
    let mut rig = Rig::new();
    rig.add(1, HI);
    rig.add(2, HI);
    rig.on_input(|event| match event {
        McInput::ButtonDown(Button::Back) => consume(vec![out_key(Key::A, true)]),
        _ => (Disposition::Pass, Vec::new()),
    });
    rig.frame(1, &[key(KeyCode::BTN_SIDE, 1)]);
    // A passed click without outputs is not an action.
    rig.frame(0, &[key(KeyCode::BTN_LEFT, 1)]);
    {
        let mut state = rig.state.lock().unwrap();
        state.deadline = Some(Timestamp::from_micros(0));
        state.on_tick = Box::new(|_| {
            vec![OutputEvent::Wheel {
                axis: WheelAxis::Vertical,
                delta: 60,
            }]
        });
    }
    rig.backend.read_deadline();
    rig.backend.run_timers();
    assert_eq!(
        rig.clone_frames(2),
        vec![vec![rel(RelativeAxisCode::REL_WHEEL_HI_RES, 60)]]
    );
}

#[test]
fn motion_does_not_wait_for_the_hooks_lock() {
    let mut rig = Rig::new();
    let fake = rig.add(1, HI);
    let motion = rel(RelativeAxisCode::REL_X, 1);
    fake.borrow_mut().reads.push_back(vec![motion, syn()]);
    let hooks = rig.backend.hooks.clone();
    let (locked_tx, locked) = mpsc::channel();
    let (release, released) = mpsc::channel::<()>();
    let holder = std::thread::spawn(move || {
        let _guard = hooks.lock().unwrap();
        locked_tx.send(()).unwrap();
        // Times out only if the loop blocks on the lock.
        released.recv_timeout(Duration::from_secs(5)).is_ok()
    });
    locked.recv().unwrap();
    rig.backend.handle_device_readable(0);
    rig.backend.handle_shared_actions();
    let _ = release.send(());
    assert!(holder.join().unwrap(), "the loop waited for the Hooks lock");
    assert_eq!(rig.clone_frames(1), vec![vec![motion]]);
}

// Session.

#[test]
fn deactivation_releases_everything_before_ungrabbing() {
    let mut rig = Rig::new();
    let fake = rig.add(1, HI);
    rig.on_input(|event| match event {
        McInput::ButtonDown(Button::Back) => consume(vec![out_key(Key::Ctrl, true)]),
        McInput::ButtonUp(Button::Back) => consume(Vec::new()),
        _ => (Disposition::Pass, Vec::new()),
    });
    // Ctrl is held by an output, KEY_A by passthrough.
    rig.frame(0, &[key(KeyCode::BTN_SIDE, 1), key(KeyCode::KEY_A, 1)]);
    rig.backend.set_session_active(false);

    let ctrl = KeyCode::KEY_LEFTCTRL.0;
    assert_eq!(rig.keyboard(), [(ctrl, 1), (ctrl, 0)]);
    let a = KeyCode::KEY_A.0;
    assert_eq!(flat(&rig.clone_frames(1)), [(a, 1), (a, 0)]);
    assert!(!fake.borrow().grabbed);
    let events = rig.world.events.borrow().clone();
    let position = |line: String| events.iter().position(|l| *l == line).unwrap();
    assert!(position(format!("kbd {ctrl}=0")) < position("event1 ungrab".into()));
    assert!(position(format!("event1 {a}=0")) < position("event1 ungrab".into()));
}

#[test]
fn nothing_is_injected_while_inactive_and_queued_releases_land_first() {
    let mut rig = Rig::new();
    rig.add(1, HI);
    rig.on_input(|event| match event {
        McInput::ButtonDown(Button::Back) => consume(vec![out_key(Key::A, true)]),
        _ => consume(Vec::new()),
    });
    rig.frame(0, &[key(KeyCode::BTN_SIDE, 1)]);
    rig.inject(vec![out_key(Key::A, false), out_key(Key::B, true)]);
    lock_state(&rig.backend.shared).pending_session_active = Some(false);
    rig.backend.handle_shared_actions();
    let (a, b) = (KeyCode::KEY_A.0, KeyCode::KEY_B.0);
    assert_eq!(rig.keyboard(), [(a, 1), (a, 0), (b, 1), (b, 0)]);

    rig.inject(vec![out_key(Key::C, true)]);
    rig.backend.handle_shared_actions();
    assert_eq!(rig.keyboard().len(), 4);
}

// Removal.

#[test]
fn removal_releases_outputs_and_passed_buttons_before_dropping_the_clone() {
    let mut rig = Rig::new();
    rig.add(1, HI);
    rig.on_input(|event| match event {
        McInput::ButtonDown(Button::Back) => consume(vec![out_key(Key::A, true)]),
        McInput::ButtonUp(Button::Back) => consume(vec![out_key(Key::A, false)]),
        McInput::ButtonUp(Button::Left) => {
            (Disposition::Pass, vec![out_button(Button::Middle, false)])
        }
        _ => (Disposition::Pass, Vec::new()),
    });
    rig.frame(0, &[key(KeyCode::BTN_SIDE, 1), key(KeyCode::BTN_LEFT, 1)]);
    rig.backend.release_device_at(0, "test");

    let a = KeyCode::KEY_A.0;
    assert_eq!(rig.keyboard(), [(a, 1), (a, 0)]);
    let left = KeyCode::BTN_LEFT.0;
    let middle = KeyCode::BTN_MIDDLE.0;
    assert_eq!(
        flat(&rig.clone_frames(1)),
        [(left, 1), (left, 0), (middle, 0)]
    );
    let seen = rig.state.lock().unwrap().seen.clone();
    assert!(seen.contains(&McInput::ButtonUp(Button::Back)));
    assert!(seen.contains(&McInput::ButtonUp(Button::Left)));
}

#[test]
fn a_passed_key_is_released_when_the_device_disappears() {
    let mut rig = Rig::new();
    let fake = rig.add(1, HI);
    rig.frame(0, &[key(KeyCode::KEY_A, 1)]);
    fake.borrow_mut().disconnected = true;
    rig.backend.handle_device_readable(0);
    let a = KeyCode::KEY_A.0;
    assert_eq!(flat(&rig.clone_frames(1)), [(a, 1), (a, 0)]);
    assert!(rig.backend.devices.is_empty());
}

#[test]
fn syn_dropped_feeds_the_lost_releases() {
    let mut rig = Rig::new();
    let fake = rig.add(1, HI);
    let dropped = InputEvent::new(
        EventType::SYNCHRONIZATION.0,
        SynchronizationCode::SYN_DROPPED.0,
        0,
    );
    fake.borrow_mut().reads.extend([
        vec![key(KeyCode::BTN_SIDE, 1), key(KeyCode::KEY_A, 1), syn()],
        // Partial frames around the gap are discarded.
        vec![rel(RelativeAxisCode::REL_X, 1), dropped],
        vec![rel(RelativeAxisCode::REL_Y, 1), syn()],
    ]);
    rig.backend.handle_device_readable(0);
    assert_eq!(
        rig.state.lock().unwrap().seen,
        [
            McInput::ButtonDown(Button::Back),
            McInput::ButtonUp(Button::Back)
        ]
    );
    let (side, a) = (KeyCode::BTN_SIDE.0, KeyCode::KEY_A.0);
    assert_eq!(
        flat(&rig.clone_frames(1)),
        [(side, 1), (a, 1), (a, 0), (side, 0)]
    );
}

#[test]
fn resync_does_not_leave_a_button_stuck() {
    let mut rig = Rig::new();
    let fake = rig.add(1, HI);
    let dropped = InputEvent::new(
        EventType::SYNCHRONIZATION.0,
        SynchronizationCode::SYN_DROPPED.0,
        0,
    );
    // The press is already read when the gap ends; its release is still queued.
    fake.borrow_mut().reads.extend([
        vec![dropped, syn(), key(KeyCode::BTN_SIDE, 1), syn()],
        vec![key(KeyCode::BTN_SIDE, 0), syn()],
    ]);
    rig.backend.handle_device_readable(0);
    assert!(rig.state.lock().unwrap().seen.is_empty());
    assert!(rig.clone_frames(1).is_empty());
}

#[test]
fn autorepeat_is_dropped_for_buttons_and_kept_for_keys() {
    let mut rig = Rig::new();
    rig.add(1, HI);
    rig.on_input(|event| match event {
        McInput::ButtonDown(Button::Back) => consume(Vec::new()),
        _ => (Disposition::Pass, Vec::new()),
    });
    for value in [1, 2] {
        rig.frame(0, &[key(KeyCode::BTN_SIDE, value)]);
        rig.frame(0, &[key(KeyCode::BTN_LEFT, value)]);
        rig.frame(0, &[key(KeyCode::KEY_A, value)]);
    }
    let (left, a) = (KeyCode::BTN_LEFT.0, KeyCode::KEY_A.0);
    assert_eq!(flat(&rig.clone_frames(1)), [(left, 1), (a, 1), (a, 2)]);
}

// Grabbing.

#[test]
fn a_busy_device_gets_no_clone_and_backs_off() {
    let mut rig = Rig::new();
    let fake = rig.plug(
        1,
        Fake {
            grab_errno: Some(EBUSY),
            ..Default::default()
        },
    );
    let id = DeviceIdentity { rdev: 1, ino: 1 };
    let retry_in = |rig: &Rig| rig.backend.failed[&id].retry_at - now_micros();
    for _ in 0..3 {
        rig.reconcile();
    }
    assert_eq!(rig.count("event1 grab"), 1);
    assert_eq!(rig.count("event1 clone"), 0);
    assert_eq!(rig.warnings(), ["event1 is in use by another program"]);
    assert!((900_000..=1_000_000).contains(&retry_in(&rig)));

    rig.backend.failed.get_mut(&id).unwrap().retry_at = 0;
    rig.backend.run_timers();
    assert_eq!(rig.count("event1 grab"), 2);
    assert!((1_900_000..=2_000_000).contains(&retry_in(&rig)));

    // Re-adding the node starts over.
    fake.borrow_mut().grab_errno = None;
    let batch = InotifyBatch {
        fresh: [path(1)].into(),
        ..Default::default()
    };
    rig.backend.reconcile(&batch);
    assert_eq!(rig.count("event1 grab"), 3);
    assert_eq!(rig.count("event1 clone"), 1);
    assert!(rig.warnings().is_empty());
}

#[test]
fn a_held_pointer_button_defers_the_grab_and_warns_later() {
    let mut rig = Rig::new();
    let fake = rig.plug(
        1,
        Fake {
            keys_down: vec![KeyCode::BTN_LEFT.0],
            ..Default::default()
        },
    );
    rig.reconcile();
    // Only a probe for another program's grab, given up at once.
    assert_eq!(rig.count("event1 grab"), 1);
    assert_eq!(rig.count("event1 ungrab"), 1);
    assert_eq!(rig.count("event1 clone"), 0);
    assert!(rig.warnings().is_empty());
    rig.backend.pending_grabs[0].warn_at = 0;
    rig.backend.run_timers();
    assert!(rig.warnings()[0].contains("waiting for its buttons"));

    fake.borrow_mut().keys_down.clear();
    rig.backend.handle_pending_readable(1);
    assert_eq!(rig.count("event1 grab"), 2);
    assert!(rig.warnings().is_empty());
}

#[test]
fn a_busy_device_stays_busy_and_retried_during_a_click() {
    let mut rig = Rig::new();
    let fake = rig.plug(
        1,
        Fake {
            grab_errno: Some(EBUSY),
            keys_down: vec![KeyCode::BTN_LEFT.0],
            ..Default::default()
        },
    );
    let id = DeviceIdentity { rdev: 1, ino: 1 };
    let busy = ["event1 is in use by another program"];
    rig.reconcile();
    assert_eq!(rig.warnings(), busy);
    rig.backend.failed.get_mut(&id).unwrap().retry_at = 0;
    rig.backend.run_timers();
    assert!(rig.backend.pending_grabs.is_empty());
    assert!(rig.backend.failed[&id].retry_at > now_micros());
    assert_eq!(rig.warnings(), busy);

    // Freed while still clicking: wait for the release as usual.
    fake.borrow_mut().grab_errno = None;
    rig.backend.failed.get_mut(&id).unwrap().retry_at = 0;
    rig.backend.run_timers();
    assert_eq!(rig.backend.pending_grabs.len(), 1);
    assert!(rig.warnings().is_empty());
}

#[test]
fn a_held_keyboard_key_defers_the_grab() {
    let mut rig = Rig::new();
    let fake = rig.plug(
        1,
        Fake {
            keys_down: vec![KeyCode::KEY_A.0],
            ..Default::default()
        },
    );
    rig.reconcile();
    assert_eq!(rig.count("event1 clone"), 0);
    fake.borrow_mut().keys_down.clear();
    rig.backend.handle_pending_readable(1);
    assert_eq!(rig.count("event1 clone"), 1);
}

#[test]
fn a_press_during_the_grab_ungrabs_and_defers() {
    let mut rig = Rig::new();
    let fake = rig.plug(
        1,
        Fake {
            keys_after_grab: Some(vec![KeyCode::BTN_LEFT.0]),
            ..Default::default()
        },
    );
    rig.reconcile();
    assert_eq!(rig.count("event1 ungrab"), 1);
    assert_eq!(rig.count("event1 clone"), 0);
    assert!(!fake.borrow().grabbed);
    assert_eq!(rig.backend.pending_grabs.len(), 1);
}

#[test]
fn skipped_nodes() {
    let mut rig = Rig::new();
    for n in 1..=4 {
        rig.plug(n, Fake::default());
    }
    {
        let mut candidates = rig.world.candidates.borrow_mut();
        candidates[0].is_virtual = true;
        candidates[1].traits.udev_keyboard = true;
        candidates[2].udev_ready = false;
        candidates[3].desc.name = "mousecraft: event4".into();
    }
    rig.reconcile();
    assert!(rig.backend.devices.is_empty());
    assert!(rig.warnings()[0].starts_with("skipped event2: combined"));
    assert!(rig.backend.rescan_at.is_some());

    // One delayed rescan once udev has finished.
    rig.world.candidates.borrow_mut()[2].udev_ready = true;
    rig.backend.rescan_at = Some(0);
    rig.backend.run_timers();
    assert_eq!(rig.backend.devices.len(), 1);
    assert_eq!(rig.backend.rescan_at, None);

    rig.backend.allow_virtual = true;
    rig.reconcile();
    assert_eq!(rig.backend.devices.len(), 2);
}

#[test]
fn inotify_events_of_our_own_nodes_are_ignored() {
    use inotify::ReadFlags as Flags;
    let mut rig = Rig::new();
    rig.world.own.borrow_mut().insert(path(9));
    let own = rig
        .backend
        .filter_inotify(vec![(path(9), Flags::CREATE), (path(9), Flags::ATTRIB)]);
    assert!(!own.changed);
    rig.world.own.borrow_mut().clear();
    assert!(
        !rig.backend
            .filter_inotify(vec![(path(9), Flags::DELETE)])
            .changed
    );
    let other = rig.backend.filter_inotify(vec![(path(1), Flags::CREATE)]);
    assert!(other.changed && other.fresh.contains(&path(1)));
}

#[test]
fn interrupted_wait_is_retried() {
    let mut calls = 0;
    let result = wait_events(|| {
        calls += 1;
        if calls == 1 { Err(Errno::INTR) } else { Ok(1) }
    });
    assert_eq!(result, Ok(1));
}

#[test]
fn warnings_are_rebuilt_from_current_sources() {
    let mut rig = Rig::new();
    rig.backend.static_warnings.push("static".into());
    rig.backend.uinput_warning = Some("uinput".into());
    rig.backend.kwin_warning = Some("kwin".into());
    rig.backend.logind_warning = Some("logind".into());
    rig.backend.publish_warnings();
    assert_eq!(rig.warnings(), ["static", "uinput", "kwin", "logind"]);
    rig.backend.uinput_warning = None;
    rig.backend.kwin_warning = None;
    rig.backend.logind_warning = None;
    rig.backend.publish_warnings();
    assert_eq!(rig.warnings(), ["static"]);
}

// Extra buttons.

#[test]
fn extra_buttons_go_in_out_and_are_released() {
    let mut rig = Rig::new();
    let fake = rig.add(1, HI);
    rig.on_input(|event| match event {
        McInput::ButtonDown(Button::Extra4) => consume(vec![out_button(Button::Extra11, true)]),
        McInput::ButtonUp(Button::Extra4) => consume(vec![out_button(Button::Extra11, false)]),
        _ => (Disposition::Pass, Vec::new()),
    });
    let (first, last) = (EXTRA_BUTTONS[0], EXTRA_BUTTONS[7]);
    rig.frame(0, &[key(first, 1)]);
    rig.frame(0, &[key(EXTRA_BUTTONS[1], 1)]);
    fake.borrow_mut().disconnected = true;
    rig.backend.handle_device_readable(0);
    assert_eq!(
        flat(&rig.clone_frames(1)),
        [
            (last.0, 1),
            (EXTRA_BUTTONS[1].0, 1),
            (last.0, 0),
            (EXTRA_BUTTONS[1].0, 0)
        ]
    );
}

#[test]
fn a_held_extra_button_defers_the_grab_and_is_recovered_after_syn_dropped() {
    let mut rig = Rig::new();
    let fake = rig.plug(
        1,
        Fake {
            keys_down: vec![EXTRA_BUTTONS[7].0],
            ..Default::default()
        },
    );
    rig.reconcile();
    assert_eq!(rig.count("event1 clone"), 0);
    fake.borrow_mut().keys_down.clear();
    rig.backend.handle_pending_readable(1);
    assert_eq!(rig.count("event1 clone"), 1);

    let dropped = InputEvent::new(
        EventType::SYNCHRONIZATION.0,
        SynchronizationCode::SYN_DROPPED.0,
        0,
    );
    fake.borrow_mut()
        .reads
        .extend([vec![key(EXTRA_BUTTONS[7], 1), syn()], vec![dropped, syn()]]);
    rig.backend.handle_device_readable(0);
    assert_eq!(
        rig.seen(),
        [
            McInput::ButtonDown(Button::Extra11),
            McInput::ButtonUp(Button::Extra11)
        ]
    );
}

// Key triggers.

const DOWN_F13: McInput = McInput::ButtonDown(Button::Key(Key::F13));
const UP_F13: McInput = McInput::ButtonUp(Button::Key(Key::F13));

fn consume_keys(rig: &Rig) {
    rig.on_input(|event| match event {
        McInput::ButtonDown(Button::Key(_)) | McInput::ButtonUp(Button::Key(_)) => {
            consume(Vec::new())
        }
        _ => (Disposition::Pass, Vec::new()),
    });
}

#[test]
fn keys_are_triggers_only_while_wanted() {
    let mut rig = Rig::new();
    rig.add(1, HI);
    consume_keys(&rig);
    let f13 = KeyCode::KEY_F13;
    rig.frame(0, &[key(f13, 1)]);
    rig.frame(0, &[key(f13, 0)]);
    assert!(rig.seen().is_empty());

    rig.set_wants_keys(true);
    rig.frame(0, &[key(f13, 1)]);
    rig.frame(0, &[key(f13, 2)]);
    rig.frame(0, &[key(f13, 0)]);
    assert_eq!(rig.seen(), [DOWN_F13, UP_F13]);
    assert_eq!(flat(&rig.clone_frames(1)), [(f13.0, 1), (f13.0, 0)]);
}

#[test]
fn a_release_follows_its_press_when_wants_keys_flips() {
    let mut rig = Rig::new();
    rig.add(1, HI);
    consume_keys(&rig);
    let (f13, f14) = (KeyCode::KEY_F13, KeyCode::KEY_F14);
    // Pressed before: forwarded to the end, autorepeat included.
    rig.frame(0, &[key(f14, 1)]);
    rig.set_wants_keys(true);
    rig.frame(0, &[key(f14, 2)]);
    rig.frame(0, &[key(f14, 0)]);
    assert!(rig.seen().is_empty());
    // Pressed while wanted: the engine gets the release too.
    rig.frame(0, &[key(f13, 1)]);
    rig.set_wants_keys(false);
    rig.frame(0, &[key(f13, 0)]);
    assert_eq!(rig.seen(), [DOWN_F13, UP_F13]);
    assert_eq!(
        flat(&rig.clone_frames(1)),
        [(f14.0, 1), (f14.0, 2), (f14.0, 0)]
    );
}

#[test]
fn a_passed_trigger_keeps_its_autorepeat_and_is_released() {
    let mut rig = Rig::new();
    rig.set_wants_keys(true);
    let fake = rig.add(1, HI);
    let f13 = KeyCode::KEY_F13;
    rig.frame(0, &[key(f13, 1)]);
    rig.frame(0, &[key(f13, 2)]);
    fake.borrow_mut().disconnected = true;
    rig.backend.handle_device_readable(0);
    assert_eq!(rig.seen(), [DOWN_F13, UP_F13]);
    assert_eq!(
        flat(&rig.clone_frames(1)),
        [(f13.0, 1), (f13.0, 2), (f13.0, 0)]
    );
}

#[test]
fn both_modifiers_of_a_pair_are_one_trigger() {
    let (left, right) = (KeyCode::KEY_LEFTCTRL, KeyCode::KEY_RIGHTCTRL);
    let ctrl = [
        McInput::ButtonDown(Button::Key(Key::Ctrl)),
        McInput::ButtonUp(Button::Key(Key::Ctrl)),
    ];
    for order in [[left, right], [right, left]] {
        let mut rig = Rig::new();
        rig.set_wants_keys(true);
        rig.add(1, HI);
        for (first, second) in [(order[0], order[1]), (order[1], order[0])] {
            rig.frame(0, &[key(order[0], 1)]);
            rig.frame(0, &[key(order[1], 1)]);
            rig.frame(0, &[key(first, 0)]);
            rig.frame(0, &[key(second, 0)]);
        }
        // One press and release for the engine each round, all codes on the clone.
        assert_eq!(rig.seen(), [ctrl, ctrl].concat());
        let out = flat(&rig.clone_frames(1));
        for code in [left.0, right.0] {
            assert_eq!(
                out.iter()
                    .filter(|e| e.0 == code)
                    .map(|e| e.1)
                    .collect::<Vec<_>>(),
                [1, 0, 1, 0]
            );
        }

        consume_keys(&rig);
        rig.frame(0, &[key(order[0], 1)]);
        rig.frame(0, &[key(order[1], 1)]);
        rig.frame(0, &[key(order[0], 0)]);
        rig.frame(0, &[key(order[1], 0)]);
        assert_eq!(flat(&rig.clone_frames(1)).len(), out.len());
        assert!(rig.backend.devices[0].triggers.is_empty());
    }
}

#[test]
fn unmapped_keys_are_forwarded() {
    let mut rig = Rig::new();
    rig.set_wants_keys(true);
    rig.add(1, HI);
    consume_keys(&rig);
    rig.frame(0, &[key(KeyCode::KEY_KATAKANA, 1)]);
    assert!(rig.seen().is_empty());
    assert_eq!(flat(&rig.clone_frames(1)), [(KeyCode::KEY_KATAKANA.0, 1)]);
}

#[test]
fn a_lost_trigger_release_is_recovered_after_syn_dropped() {
    let mut rig = Rig::new();
    rig.set_wants_keys(true);
    let fake = rig.add(1, HI);
    consume_keys(&rig);
    let dropped = InputEvent::new(
        EventType::SYNCHRONIZATION.0,
        SynchronizationCode::SYN_DROPPED.0,
        0,
    );
    fake.borrow_mut()
        .reads
        .extend([vec![key(KeyCode::KEY_F13, 1), syn()], vec![dropped, syn()]]);
    rig.backend.handle_device_readable(0);
    assert_eq!(rig.seen(), [DOWN_F13, UP_F13]);
}

// Key nodes.

#[test]
fn only_marked_non_virtual_keyboards_are_key_nodes() {
    let mut rig = Rig::new();
    rig.backend.allow_virtual = true;
    for n in 1..=3 {
        rig.plug_key_node(n, Fake::default());
    }
    {
        let mut candidates = rig.world.candidates.borrow_mut();
        candidates[1].traits.mouse_keys = false;
        candidates[2].is_virtual = true;
    }
    rig.reconcile();
    assert_eq!(rig.backend.devices.len(), 1);
    assert!(rig.backend.devices[0].desc.is_key_node);
    assert_eq!(rig.count("event2 grab") + rig.count("event3 grab"), 0);
    assert!(rig.warnings().is_empty());
}

#[test]
fn a_key_node_is_hotplugged_and_waits_for_all_its_keys() {
    let mut rig = Rig::new();
    rig.set_wants_keys(true);
    rig.reconcile();
    let fake = rig.plug_key_node(
        1,
        Fake {
            keys_down: vec![KeyCode::KEY_A.0],
            ..Default::default()
        },
    );
    let batch = InotifyBatch {
        changed: true,
        fresh: [path(1)].into(),
        ..Default::default()
    };
    rig.backend.reconcile(&batch);
    assert_eq!(rig.count("event1 clone"), 0);
    rig.backend.pending_grabs[0].warn_at = 0;
    rig.backend.run_timers();
    assert!(rig.warnings()[0].contains("waiting for its keys"));
    fake.borrow_mut().keys_down.clear();
    rig.backend.handle_pending_readable(1);
    assert_eq!(rig.count("event1 clone"), 1);
}

#[test]
fn a_key_node_that_disappears_mid_press_releases_everything() {
    let mut rig = Rig::new();
    rig.set_wants_keys(true);
    rig.add(1, HI);
    let fake = rig.plug_key_node(2, Fake::default());
    rig.reconcile();
    rig.on_input(|event| match event {
        DOWN_F13 => consume(vec![out_key(Key::A, true)]),
        UP_F13 => consume(vec![out_key(Key::A, false)]),
        _ => (Disposition::Pass, Vec::new()),
    });
    rig.frame(1, &[key(KeyCode::KEY_F13, 1)]);
    // A key no trigger can name stays on the clone.
    rig.frame(1, &[key(KeyCode::KEY_KATAKANA, 1)]);
    rig.state.lock().unwrap().macro_releases = vec![out_key(Key::C, false)];
    fake.borrow_mut().disconnected = true;
    rig.backend.handle_device_readable(1);

    let (a, b, c) = (KeyCode::KEY_A.0, KeyCode::KEY_KATAKANA.0, KeyCode::KEY_C.0);
    assert_eq!(rig.keyboard(), [(a, 1), (a, 0), (c, 0)]);
    assert_eq!(flat(&rig.clone_frames(2)), [(b, 1), (b, 0)]);
    assert_eq!(rig.seen(), [DOWN_F13, UP_F13]);
    assert_eq!(rig.backend.devices.len(), 1);
}

#[test]
fn an_unwanted_key_node_is_ungrabbed_once_its_keys_are_up() {
    let mut rig = Rig::new();
    rig.set_wants_keys(true);
    let fake = rig.plug_key_node(1, Fake::default());
    rig.reconcile();
    consume_keys(&rig);
    rig.frame(0, &[key(KeyCode::KEY_F13, 1)]);
    // A capture that ends consumes the press and unwants the node.
    rig.state.lock().unwrap().wants = false;
    rig.set_wants_keys(false);
    rig.reconcile();
    assert!(fake.borrow().grabbed);
    fake.borrow_mut()
        .reads
        .push_back(vec![key(KeyCode::KEY_F13, 0), syn()]);
    rig.backend.handle_device_readable(0);
    assert!(!fake.borrow().grabbed);
    assert!(rig.backend.devices.is_empty());
    assert_eq!(rig.seen(), [DOWN_F13, UP_F13]);
    assert!(rig.clone_frames(1).is_empty());
    assert_eq!(rig.state.lock().unwrap().stops, 0);
}

#[test]
fn key_node_outputs_go_to_a_mouse() {
    let mut rig = Rig::new();
    rig.set_wants_keys(true);
    rig.plug_key_node(1, Fake::default());
    rig.add(2, HI);
    rig.on_input(|event| match event {
        DOWN_F13 => consume(vec![out_button(Button::Left, true)]),
        _ => consume(vec![out_button(Button::Left, false)]),
    });
    rig.frame(0, &[key(KeyCode::KEY_F13, 1)]);
    rig.frame(0, &[key(KeyCode::KEY_F13, 0)]);
    let left = KeyCode::BTN_LEFT.0;
    assert_eq!(flat(&rig.clone_frames(2)), [(left, 1), (left, 0)]);
    assert!(rig.clone_frames(1).is_empty());
}

// Macros.

#[test]
fn session_loss_stops_macros_before_ungrabbing() {
    let mut rig = Rig::new();
    rig.add(1, HI);
    rig.state.lock().unwrap().macro_releases = vec![out_key(Key::A, false)];
    rig.backend.set_session_active(false);
    let a = KeyCode::KEY_A.0;
    assert_eq!(rig.keyboard(), [(a, 0)]);
    let events = rig.world.events.borrow().clone();
    let position = |line: String| events.iter().position(|l| *l == line).unwrap();
    assert!(position(format!("kbd {a}=0")) < position("event1 ungrab".into()));
}

#[test]
fn a_removed_device_stops_macros_but_a_filtered_one_does_not() {
    let mut rig = Rig::new();
    rig.add(1, HI);
    rig.add(2, HI);
    rig.world.candidates.borrow_mut().remove(0);
    rig.reconcile();
    assert_eq!(rig.state.lock().unwrap().stops, 1);
    rig.state.lock().unwrap().wants = false;
    rig.reconcile();
    assert!(rig.backend.devices.is_empty());
    assert_eq!(rig.state.lock().unwrap().stops, 1);
}

// Permissions.

#[test]
fn an_attrib_event_retries_a_denied_open_at_once() {
    use inotify::ReadFlags as Flags;
    // A node seen first at its creation, or first by a rescan.
    for flags in [Flags::CREATE, Flags::ATTRIB] {
        let mut rig = Rig::new();
        let fake = rig.plug(
            1,
            Fake {
                open_errno: Some(13),
                ..Default::default()
            },
        );
        let batch = rig.backend.filter_inotify(vec![(path(1), flags)]);
        rig.backend.reconcile(&batch);
        assert!(rig.backend.devices.is_empty());

        fake.borrow_mut().open_errno = None;
        let batch = rig.backend.filter_inotify(vec![(path(1), Flags::ATTRIB)]);
        rig.backend.reconcile(&batch);
        assert_eq!(rig.backend.devices.len(), 1);
        assert!(rig.warnings().is_empty());
    }
}
