//! The pure logic of the Windows backend, with the system faked. It builds and runs
//! on every platform.

#[allow(dead_code)]
#[path = "../src/windows/buttons.rs"]
mod buttons;
#[allow(dead_code)]
#[path = "../src/windows/health.rs"]
mod health;
#[allow(dead_code)]
#[path = "../src/windows/keys.rs"]
mod keys;
#[allow(dead_code)]
#[path = "../src/windows/output.rs"]
mod output;

use std::collections::BTreeSet;
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use buttons::{Core, Router};
use health::{Fault, Focus, Health, Recovery, Sample};
use keys::{KeyAction, Keys};
use mousecraft_core::{AppInfo, Button, Disposition, InputEvent, Key, OutputEvent, WheelAxis};
use output::{Batch, Injector, Message, Origin, Os, coalesce, is_late, serve};

use Disposition::{Consume, Pass};
use InputEvent::{ButtonDown, ButtonUp};

const BACK: Button = Button::Back;

/// Consumes every button but Left.
#[derive(Default)]
struct Engine(Vec<InputEvent>);

impl Core for Engine {
    fn input(&mut self, event: InputEvent) -> Disposition {
        self.0.push(event);
        match event {
            ButtonDown(Button::Left) | ButtonUp(Button::Left) => Pass,
            _ => Consume,
        }
    }

    fn app(&mut self, _: AppInfo) {}
}

impl Engine {
    fn take(&mut self) -> Vec<InputEvent> {
        std::mem::take(&mut self.0)
    }
}

fn free(router: &mut Router, engine: &mut Engine, event: InputEvent) -> Disposition {
    router.handle(event, Some(engine), false)
}

fn busy(router: &mut Router, event: InputEvent) -> Disposition {
    router.handle(event, None, false)
}

/// The real engine, recording the output events it returns.
struct RealCore {
    engine: mousecraft_core::Engine,
    out: Vec<OutputEvent>,
}

impl RealCore {
    fn new(config: mousecraft_core::Config) -> Self {
        Self {
            engine: mousecraft_core::Engine::new(config),
            out: Vec::new(),
        }
    }

    fn take(&mut self) -> Vec<OutputEvent> {
        std::mem::take(&mut self.out)
    }
}

impl Core for RealCore {
    fn input(&mut self, event: InputEvent) -> Disposition {
        let output = self.engine.handle(event, mousecraft_core::Timestamp(0));
        self.out.extend(output.events);
        output.disposition
    }

    fn app(&mut self, info: AppInfo) {
        self.out.extend(
            self.engine
                .set_active_app(&info, mousecraft_core::Timestamp(0)),
        );
    }
}

#[test]
fn a_lost_up_of_a_passed_press_is_released_on_the_engines_behalf() {
    use mousecraft_core::Action;
    let mut config = mousecraft_core::Config::default();
    config.profiles[0].layers[0].bindings.insert(
        BACK,
        Action::Button {
            button: Button::Left,
        },
    );
    config.validate().unwrap();
    let mut core = RealCore::new(config);
    let mut router = Router::default();

    // Left is unbound: it passes and is fed to the engine as a physical hold.
    assert_eq!(
        router.handle(ButtonDown(Button::Left), Some(&mut core), false),
        Pass
    );
    assert_eq!(core.take(), []);
    // Its Up is lost. release_all clears the hold on the engine's behalf...
    router.release_all();
    router.drain(&mut core);
    assert_eq!(core.take(), []);

    // ...and Back = Left works again.
    for _ in 0..3 {
        assert_eq!(
            router.handle(ButtonDown(BACK), Some(&mut core), false),
            Consume
        );
        assert_eq!(
            router.handle(ButtonUp(BACK), Some(&mut core), false),
            Consume
        );
    }
    let left_down = OutputEvent::Button {
        button: Button::Left,
        pressed: true,
    };
    let left_up = OutputEvent::Button {
        button: Button::Left,
        pressed: false,
    };
    assert_eq!(
        core.take(),
        [
            left_down.clone(),
            left_up.clone(),
            left_down.clone(),
            left_up.clone(),
            left_down,
            left_up
        ]
    );
    // A late physical Up still passes.
    assert_eq!(
        router.handle(ButtonUp(Button::Left), Some(&mut core), false),
        Pass
    );
}

#[test]
fn a_physical_up_held_by_a_binding_is_consumed() {
    use mousecraft_core::Action;
    let mut config = mousecraft_core::Config::default();
    config.profiles[0].layers[0].bindings.insert(
        BACK,
        Action::Button {
            button: Button::Left,
        },
    );
    config.validate().unwrap();
    let mut core = RealCore::new(config);
    let mut router = Router::default();

    // Hold Left: it passes so the applications see the press.
    assert_eq!(
        router.handle(ButtonDown(Button::Left), Some(&mut core), false),
        Pass
    );
    // Back = Left: the engine holds Left logically but injects nothing because
    // the user still holds it.
    assert_eq!(
        router.handle(ButtonDown(BACK), Some(&mut core), false),
        Consume
    );
    assert_eq!(core.take(), []);
    // The physical Left Up arrives while the OS still reports Left down. The
    // engine consumes it because Back still holds Left; it must not pass, or
    // applications see Left go up early.
    assert_eq!(
        router.handle(ButtonUp(Button::Left), Some(&mut core), true),
        Consume
    );
    assert_eq!(core.take(), []);
    // Releasing Back lets Left go up once.
    assert_eq!(
        router.handle(ButtonUp(BACK), Some(&mut core), false),
        Consume
    );
    assert_eq!(
        core.take(),
        [OutputEvent::Button {
            button: Button::Left,
            pressed: false
        }]
    );
}

#[test]
fn a_lost_up_of_a_passed_key_trigger_is_released_on_the_engines_behalf() {
    use mousecraft_core::Action;
    let trigger = Button::Key(Key::F13);
    let mut core = RealCore::new(mousecraft_core::Config::default());
    let mut router = Router::default();

    assert_eq!(
        router.handle(ButtonDown(trigger), Some(&mut core), false),
        Pass
    );
    // Its Up is lost; release_all feeds it to the engine, so a binding added
    // afterwards is not silenced by a stale physical hold.
    router.release_all();
    router.drain(&mut core);
    let mut config = mousecraft_core::Config::default();
    config.profiles[0].layers[0]
        .bindings
        .insert(trigger, Action::Disabled);
    config.validate().unwrap();
    core.engine
        .set_config(config, mousecraft_core::Timestamp(0));
    assert_eq!(
        router.handle(ButtonDown(trigger), Some(&mut core), false),
        Consume
    );
    assert_eq!(
        router.handle(ButtonUp(trigger), Some(&mut core), false),
        Consume
    );
    // A late physical Up still passes.
    assert_eq!(
        router.handle(ButtonUp(trigger), Some(&mut core), false),
        Pass
    );
}

#[test]
fn a_release_while_busy_reaches_the_engine_later() {
    let (mut router, mut engine) = Default::default();
    free(&mut router, &mut engine, ButtonDown(BACK));
    free(&mut router, &mut engine, ButtonDown(Button::Left));
    assert_eq!(busy(&mut router, ButtonUp(BACK)), Consume);
    // Passed to the applications, and still paired for the engine.
    assert_eq!(busy(&mut router, ButtonUp(Button::Left)), Pass);
    engine.take();
    router.drain(&mut engine);
    assert_eq!(engine.take(), [ButtonUp(BACK), ButtonUp(Button::Left)]);
}

#[test]
fn a_press_that_passed_unfed_keeps_its_release_unfed() {
    let (mut router, mut engine) = Default::default();
    assert_eq!(busy(&mut router, ButtonDown(BACK)), Pass);
    assert_eq!(free(&mut router, &mut engine, ButtonUp(BACK)), Pass);
    assert_eq!(engine.take(), []);
}

#[test]
fn a_second_press_releases_the_first() {
    let (mut router, mut engine) = Default::default();
    free(&mut router, &mut engine, ButtonDown(BACK));
    free(&mut router, &mut engine, ButtonDown(BACK));
    assert_eq!(
        engine.take(),
        [ButtonDown(BACK), ButtonUp(BACK), ButtonDown(BACK)]
    );
    // Also when the second one passes because the engine is busy.
    assert_eq!(busy(&mut router, ButtonDown(BACK)), Pass);
    router.drain(&mut engine);
    assert_eq!(engine.take(), [ButtonUp(BACK)]);
}

#[test]
fn a_forced_release_swallows_the_late_up() {
    let (mut router, mut engine) = Default::default();
    free(&mut router, &mut engine, ButtonDown(BACK));
    router.release_all();
    router.release_all();
    assert_eq!(free(&mut router, &mut engine, ButtonUp(BACK)), Consume);
    assert_eq!(engine.take(), [ButtonDown(BACK), ButtonUp(BACK)]);
}

#[test]
fn an_up_the_system_waits_for_is_never_swallowed() {
    let (mut router, mut engine) = Default::default();
    // After a forced release.
    free(&mut router, &mut engine, ButtonDown(BACK));
    router.release_all();
    assert_eq!(router.handle(ButtonUp(BACK), Some(&mut engine), true), Pass);
    // Consumed by the engine, after a press the system saw anyway.
    free(&mut router, &mut engine, ButtonDown(BACK));
    engine.take();
    assert_eq!(router.handle(ButtonUp(BACK), Some(&mut engine), true), Pass);
    assert_eq!(engine.take(), [ButtonUp(BACK)]);
    // And while busy.
    free(&mut router, &mut engine, ButtonDown(BACK));
    assert_eq!(router.handle(ButtonUp(BACK), None, true), Pass);
}

#[test]
fn the_real_engine_stays_paired_when_busy() {
    use mousecraft_core::{Action, AppMatch, Config, Layer, Timestamp};
    struct Real(mousecraft_core::Engine);
    impl Core for Real {
        fn input(&mut self, event: InputEvent) -> Disposition {
            self.0.handle(event, Timestamp(0)).disposition
        }
        fn app(&mut self, info: AppInfo) {
            self.0.set_active_app(&info, Timestamp(0));
        }
    }
    // Left is unbound, except in the profile of "bound".
    let mut config = Config::default();
    let mut bound = config.profiles[0].clone();
    bound.name = "bound".into();
    bound.matches = vec![AppMatch {
        process: Some("bound".into()),
        ..AppMatch::default()
    }];
    let mut layer = Layer::default();
    layer.bindings.insert(Button::Left, Action::Disabled);
    bound.layers = vec![layer];
    config.profiles.push(bound);

    let mut engine = Real(mousecraft_core::Engine::new(config));
    let mut router = Router::default();
    let left = Button::Left;
    router.handle(ButtonDown(left), Some(&mut engine), false);
    assert_eq!(router.handle(ButtonUp(left), None, false), Pass);
    router.queue_app(AppInfo {
        process_name: "bound".into(),
        window_class: None,
        title: None,
    });
    // An engine still holding Left would pass this press unresolved.
    assert_eq!(
        router.handle(ButtonDown(left), Some(&mut engine), false),
        Consume
    );
}

#[derive(Default)]
struct System {
    sent: Vec<OutputEvent>,
    /// How many events `send` lets out; all when `None`.
    room: Option<usize>,
    down: Vec<OutputEvent>,
    blocked: bool,
    report: Option<mpsc::Sender<OutputEvent>>,
}

impl Os for System {
    fn send(&mut self, events: &[OutputEvent]) -> usize {
        let sent = self.room.unwrap_or(events.len()).min(events.len());
        self.sent.extend_from_slice(&events[..sent]);
        if let Some(report) = &self.report {
            events[..sent]
                .iter()
                .for_each(|e| drop(report.send(e.clone())));
        }
        sent
    }
    fn is_down(&mut self, release: &OutputEvent) -> bool {
        self.down.contains(release)
    }
    fn blocked(&mut self) -> bool {
        self.blocked
    }
    fn spawn(&mut self, _: Vec<String>) {}
}

fn ctrl(pressed: bool) -> OutputEvent {
    OutputEvent::Key {
        key: Key::Ctrl,
        pressed,
    }
}

fn wheel(delta: i32) -> OutputEvent {
    OutputEvent::Wheel {
        axis: WheelAxis::Vertical,
        delta,
    }
}

fn sent(injector: &mut Injector<System>) -> Vec<OutputEvent> {
    std::mem::take(&mut injector.os.sent)
}

#[test]
fn an_unsent_release_is_kept_and_sent_again() {
    let mut injector = Injector::new(System::default());
    injector.inject([ctrl(true)]);
    injector.os.room = Some(0);
    injector.inject([ctrl(false)]);
    assert!(injector.has_pending());
    sent(&mut injector);
    injector.os.room = None;
    // Not reading as down: the desktop may just not be ours.
    injector.retry();
    assert_eq!(sent(&mut injector), [ctrl(false)]);
    assert!(!injector.has_pending());
}

#[test]
fn a_discarded_release_waits_for_a_reachable_window() {
    let mut injector = Injector::new(System::default());
    injector.os.blocked = true;
    injector.inject([ctrl(true), ctrl(false)]);
    sent(&mut injector);
    injector.retry();
    assert_eq!(sent(&mut injector), []);
    injector.os.blocked = false;
    injector.os.down = vec![ctrl(false)];
    injector.retry();
    assert_eq!(sent(&mut injector), [ctrl(false)]);
    // Still down, so still owed; once it reads up, forgotten.
    injector.os.down.clear();
    injector.retry();
    assert_eq!(sent(&mut injector), []);
    assert!(!injector.has_pending());
}

#[test]
fn a_sent_release_that_still_reads_as_down_is_owed() {
    let mut injector = Injector::new(System::default());
    injector.os.down = vec![ctrl(false)];
    injector.inject([ctrl(true), ctrl(false)]);
    assert!(injector.has_pending());
    sent(&mut injector);
    injector.retry();
    assert_eq!(sent(&mut injector), [ctrl(false)]);
}

#[test]
fn a_new_press_cancels_the_owed_release() {
    let mut injector = Injector::new(System::default());
    injector.os.blocked = true;
    injector.inject([ctrl(true), ctrl(false)]);
    injector.inject([ctrl(true)]);
    assert!(!injector.has_pending());
}

#[test]
fn what_is_held_is_released_on_drop() {
    let (report, sent) = mpsc::channel();
    let system = System {
        report: Some(report),
        ..System::default()
    };
    let mut injector = Injector::new(system);
    injector.inject([ctrl(true)]);
    drop(injector);
    assert_eq!(
        sent.try_iter().collect::<Vec<_>>(),
        [ctrl(true), ctrl(false)]
    );
}

#[test]
fn owed_releases_are_retried_without_being_asked() {
    let (report, sent) = mpsc::channel();
    let (messages, inbox) = mpsc::channel();
    let thread = thread::spawn(move || {
        let system = System {
            report: Some(report),
            ..System::default()
        };
        let mut injector = Injector::new(system);
        injector.os.room = Some(0);
        injector.inject([ctrl(false)]);
        injector.os.room = None;
        serve(&inbox, &mut injector);
    });
    let retried = sent.recv_timeout(Duration::from_secs(10));
    messages.send(Message::Stop).unwrap();
    thread.join().unwrap();
    assert_eq!(retried, Ok(ctrl(false)));
}

fn tagged(events: Vec<OutputEvent>, late: bool) -> Vec<(OutputEvent, bool)> {
    events.into_iter().map(|event| (event, late)).collect()
}

#[test]
fn lateness_is_more_than_100ms_after_due() {
    let due = Instant::now();
    assert!(!is_late(due, due + Duration::from_millis(99)));
    assert!(!is_late(due, due + Duration::from_millis(100)));
    assert!(is_late(due, due + Duration::from_millis(101)));
    let tick = Origin::Tick { due };
    assert!(!tick.is_late(due + Duration::from_millis(100)));
    assert!(tick.is_late(due + Duration::from_millis(101)));
    // Non-tick origins are never capped, however late they are injected.
    for origin in [Origin::Input, Origin::App, Origin::Inject, Origin::Other] {
        assert!(!origin.is_late(due + Duration::from_secs(10)));
    }
}

#[test]
fn scroll_is_merged_capped_and_fits_the_message() {
    let other = ctrl(true);
    // On-time batches merge and are never capped.
    assert_eq!(
        coalesce(tagged(
            vec![wheel(1), wheel(2), other.clone(), wheel(3)],
            false
        )),
        [wheel(3), other.clone(), wheel(3)]
    );
    assert_eq!(
        coalesce(tagged(vec![wheel(5), wheel(-5)], false)),
        [wheel(5), wheel(-5)]
    );
    assert_eq!(
        coalesce(tagged(vec![wheel(12_000)], false)),
        [wheel(12_000)]
    );
    assert_eq!(
        coalesce(tagged(vec![wheel(40_000)], false)),
        [wheel(32_760), wheel(7_240)]
    );
    // A late backlog is capped; one large event is not.
    assert_eq!(coalesce(tagged(vec![wheel(600); 60], true)), [wheel(1_200)]);
    assert_eq!(
        coalesce(tagged(vec![wheel(-600); 60], true)),
        [wheel(-1_200)]
    );
    assert_eq!(
        coalesce(tagged(vec![wheel(1_200), other.clone(), wheel(120)], true)),
        [wheel(1_200), other]
    );
    assert_eq!(coalesce(tagged(vec![wheel(12_000)], true)), [wheel(12_000)]);
    assert_eq!(
        coalesce(tagged(vec![wheel(40_000)], true)),
        [wheel(32_760), wheel(7_240)]
    );
    // Opposite directions are never netted, late included.
    assert_eq!(
        coalesce(tagged(vec![wheel(600), wheel(-600)], true)),
        [wheel(600), wheel(-600)]
    );
}

#[test]
fn on_time_macro_wheel_output_is_not_capped_or_netted() {
    let other = ctrl(true);
    let due = Instant::now();
    let injected_at = due + Duration::from_millis(50);
    // On-time `on_tick` output and `on_input` output behave the same: no cap.
    for origin in [Origin::Tick { due }, Origin::Input] {
        let late = origin.is_late(injected_at);
        assert!(!late);
        assert_eq!(
            coalesce(tagged(vec![wheel(1_200); 3], late)),
            [wheel(3_600)]
        );
        assert_eq!(
            coalesce(tagged(vec![wheel(120), wheel(-120)], late)),
            [wheel(120), wheel(-120)]
        );
        assert_eq!(
            coalesce(tagged(
                vec![wheel(1_200), other.clone(), wheel(1_200)],
                late
            )),
            [wheel(1_200), other.clone(), wheel(1_200)]
        );
    }
}

#[test]
fn a_late_backlog_does_not_cap_an_on_time_macro_wheel() {
    let due = Instant::now();
    let late = Origin::Tick { due }.is_late(due + Duration::from_millis(150));
    assert!(late);
    // `Origin::Input` is on-time even if injected much later.
    let macro_late = Origin::Input.is_late(due + Duration::from_secs(10));
    assert!(!macro_late);
    let backlog = || tagged(vec![wheel(600); 60], late);
    let macro_wheel = || tagged(vec![wheel(1_200); 3], macro_late);
    let mut both = backlog();
    both.extend(macro_wheel());
    assert_eq!(
        coalesce(both),
        [wheel(1_200), wheel(3_600)],
        "late backlog is capped and not merged with the on-time macro wheel"
    );
    let mut both = macro_wheel();
    both.extend(backlog());
    assert_eq!(
        coalesce(both),
        [wheel(3_600), wheel(1_200)],
        "order is kept and the late backlog is still capped"
    );
}

#[derive(Default)]
struct Recorder {
    installs: u32,
    keyboard_installs: u32,
    keyboard_removes: u32,
    releases: u32,
    registrations: u32,
    fail: bool,
    fail_keyboard: bool,
    warnings: Vec<(Fault, bool)>,
}

impl Recovery for Recorder {
    fn install_hook(&mut self) -> bool {
        self.installs += 1;
        !self.fail
    }
    fn install_keyboard_hook(&mut self) -> bool {
        self.keyboard_installs += 1;
        !self.fail_keyboard
    }
    fn remove_keyboard_hook(&mut self) {
        self.keyboard_removes += 1;
    }
    fn release_buttons(&mut self) {
        self.releases += 1;
    }
    fn register_session(&mut self) -> bool {
        self.registrations += 1;
        !self.fail
    }
    fn warn(&mut self, fault: Fault, active: bool) {
        self.warnings.push((fault, active));
    }
}

fn seconds(seconds: u64) -> Duration {
    Duration::from_secs(seconds)
}

#[test]
fn a_stall_reinstalls_and_releases() {
    let start = Instant::now();
    let (mut health, mut os) = (Health::new(start), Recorder::default());
    health.run(start, &mut os);
    assert_eq!((os.installs, os.releases), (0, 0));
    health.stall();
    health.run(start, &mut os);
    health.run(start, &mut os);
    assert_eq!((os.installs, os.releases), (1, 1));
}

#[test]
fn failures_are_retried_and_reported() {
    let start = Instant::now();
    let mut health = Health::new(start);
    let mut os = Recorder {
        fail: true,
        ..Recorder::default()
    };
    health.stall();
    health.run(start, &mut os);
    assert_eq!(os.warnings, [(Fault::Hook, true), (Fault::Session, true)]);
    assert!(health.idle(start) <= seconds(1));
    os.fail = false;
    os.warnings.clear();
    health.run(start + seconds(1), &mut os);
    health.run(start + seconds(2), &mut os);
    assert_eq!((os.installs, os.registrations, os.releases), (2, 2, 1));
    assert_eq!(os.warnings, [(Fault::Hook, false), (Fault::Session, false)]);
}

#[test]
fn a_hook_that_misses_the_cursor_is_reinstalled() {
    let start = Instant::now();
    let (mut health, mut os) = (Health::new(start), Recorder::default());
    let sample = |n: u32, callbacks| Sample {
        input_tick: n,
        cursor: (n as i32, 0),
        callbacks,
    };
    health.observe(start, Some(sample(1, 1)), &mut os);
    health.observe(start + seconds(1), Some(sample(2, 2)), &mut os);
    assert_eq!(os.installs, 0, "the hook was called");
    // Moved without input (`SetCursorPos`), then input without movement.
    let moved = Sample {
        cursor: (9, 9),
        ..sample(2, 2)
    };
    health.observe(start + seconds(2), Some(moved), &mut os);
    health.observe(
        start + seconds(3),
        Some(Sample {
            input_tick: 3,
            ..moved
        }),
        &mut os,
    );
    assert_eq!(os.installs, 0);
    for second in 4..10 {
        health.observe(
            start + seconds(second),
            Some(sample(second as u32, 2)),
            &mut os,
        );
    }
    assert_eq!(os.installs, 2, "at most once per five seconds");
    assert_eq!(os.releases, 0);
}

#[test]
fn a_sample_that_cannot_be_read_still_waits_a_period() {
    let start = Instant::now();
    let (mut health, mut os) = (Health::new(start), Recorder::default());
    health.run(start, &mut os);
    health.observe(start, None, &mut os);
    assert!(!health.sample_due(start));
    assert_eq!(health.idle(start), seconds(1));
}

#[test]
fn keyboard_hook_follows_wants_keys_and_retries() {
    let start = Instant::now();
    let (mut health, mut os) = (Health::new(start), Recorder::default());
    health.sync_keyboard(start, false, &mut os);
    assert_eq!((os.keyboard_installs, os.keyboard_removes), (0, 0));
    os.warnings.clear();
    health.sync_keyboard(start, true, &mut os);
    assert_eq!((os.keyboard_installs, os.keyboard_removes), (1, 0));
    assert_eq!(os.warnings, [(Fault::Keyboard, false)]);
    // Already installed: not replaced on every check.
    health.sync_keyboard(start, true, &mut os);
    assert_eq!(os.keyboard_installs, 1);

    let mut os = Recorder {
        fail_keyboard: true,
        ..Recorder::default()
    };
    let mut health = Health::new(start);
    health.run(start, &mut os);
    health.observe(start, None, &mut os);
    os.warnings.clear();
    health.sync_keyboard(start, true, &mut os);
    assert_eq!(os.keyboard_installs, 1);
    assert_eq!(os.warnings, [(Fault::Keyboard, true)]);
    assert_eq!(health.idle(start), seconds(1));
    os.fail_keyboard = false;
    os.warnings.clear();
    health.run(start + seconds(1), &mut os);
    assert_eq!(os.keyboard_installs, 2);
    assert_eq!(os.warnings, [(Fault::Keyboard, false)]);

    health.sync_keyboard(start + seconds(2), false, &mut os);
    assert_eq!(os.keyboard_removes, 1);
    health.sync_keyboard(start + seconds(3), false, &mut os);
    assert_eq!(os.keyboard_removes, 1);
}

#[test]
fn a_stall_reinstalls_an_installed_keyboard_hook() {
    let start = Instant::now();
    let (mut health, mut os) = (Health::new(start), Recorder::default());
    health.sync_keyboard(start, true, &mut os);
    health.stall();
    health.run(start, &mut os);
    assert_eq!((os.installs, os.releases, os.keyboard_installs), (1, 1, 2));
}

#[test]
fn keys_decode_extended_keys_and_ignore_keypad_duplicates() {
    assert_eq!(keys::decode(0x41, false, 0), Some(Key::A));
    assert_eq!(keys::decode(0xA2, false, 0x1D), Some(Key::Ctrl));
    assert_eq!(keys::decode(0xA0, false, 0), Some(Key::Shift));
    assert_eq!(keys::decode(0xA1, false, 0), Some(Key::Shift));
    assert_eq!(keys::decode(0xA4, false, 0), Some(Key::Alt));
    assert_eq!(keys::decode(0x5B, true, 0), Some(Key::Super));
    assert_eq!(keys::decode(0x26, true, 0), Some(Key::Up));
    assert_eq!(keys::decode(0x26, false, 0), None);
    assert_eq!(keys::decode(0x0D, false, 0), Some(Key::Enter));
    assert_eq!(keys::decode(0x0D, true, 0), None);
    assert_eq!(keys::decode(0x2E, true, 0), Some(Key::Delete));
    assert_eq!(keys::decode(0x2E, false, 0), None);
    assert_eq!(keys::decode(0x7C, false, 0), Some(Key::F13));
    assert_eq!(keys::decode(0xFF, false, 0), None);
}

#[test]
fn altgr_ctrl_and_right_alt_never_become_key_triggers() {
    let mut keys = Keys::default();
    // AltGr arrives as a synthetic Left Ctrl (scan code bit 9 set) and Right Alt.
    assert_eq!(
        keys.event(0xA2, false, 0x21D, false, false, 0),
        KeyAction::Ignore
    );
    assert_eq!(
        keys.event(0xA5, true, 0x38, false, false, 0),
        KeyAction::Ignore
    );
    // Typing the character still passes as an ordinary key.
    assert_eq!(
        keys.event(0x45, false, 0x12, false, false, 0),
        KeyAction::Press(Key::E)
    );
    assert_eq!(
        keys.event(0xA5, true, 0x38, true, false, 0),
        KeyAction::Ignore
    );
    assert_eq!(
        keys.event(0xA2, false, 0x21D, true, false, 0),
        KeyAction::Ignore
    );
    // A real left Ctrl press is still a trigger.
    assert_eq!(
        keys.event(0xA2, false, 0x1D, false, false, 0),
        KeyAction::Press(Key::Ctrl)
    );
    assert_eq!(
        keys.event(0xA2, false, 0x1D, true, false, 0),
        KeyAction::Release(Key::Ctrl)
    );
}

#[test]
fn autorepeat_is_classified_and_never_fed_to_the_engine() {
    let mut keys = Keys::default();
    assert_eq!(
        keys.event(0x7C, false, 0, false, false, 0),
        KeyAction::Press(Key::F13)
    );
    assert_eq!(
        keys.event(0x7C, false, 0, false, false, 0),
        KeyAction::Repeat(Key::F13)
    );
    assert_eq!(
        keys.event(0x7C, false, 0, true, false, 0),
        KeyAction::Release(Key::F13)
    );

    let (mut router, mut engine) = Default::default();
    let trigger = Button::Key(Key::F13);
    assert_eq!(free(&mut router, &mut engine, ButtonDown(trigger)), Consume);
    assert_eq!(router.repeat(trigger), Consume);
    // The repeat never reached the engine.
    assert_eq!(engine.take(), [ButtonDown(trigger)]);
    assert_eq!(free(&mut router, &mut engine, ButtonUp(trigger)), Consume);
    assert_eq!(engine.take(), [ButtonUp(trigger)]);
    // A passed press leaves its autorepeats alone too.
    assert_eq!(
        free(&mut router, &mut engine, ButtonDown(Button::Left)),
        Pass
    );
    assert_eq!(router.repeat(Button::Left), Pass);
    assert_eq!(engine.take(), [ButtonDown(Button::Left)]);
}

#[test]
fn only_higher_or_unreadable_processes_are_out_of_reach() {
    assert_eq!(health::focus(0, None, Some(0x2000)), Focus::Gone);
    assert_eq!(health::focus(4, None, Some(0x2000)), Focus::Higher);
    assert_eq!(health::focus(4, Some(0x3000), Some(0x2000)), Focus::Higher);
    assert_eq!(
        health::focus(4, Some(0x2000), Some(0x2000)),
        Focus::Reachable
    );
    assert_eq!(
        health::focus(4, Some(0x2000), Some(0x3000)),
        Focus::Reachable
    );
}

const VK_F13: u16 = 0x7C;
const F13: Button = Button::Key(Key::F13);

/// (vk, extended, scan code)
type Phys = (u16, bool, u32);
const LSHIFT: Phys = (0xA0, false, 0x2A);
const RSHIFT: Phys = (0xA1, true, 0x36);
const LCTRL: Phys = (0xA2, false, 0x1D);
const RCTRL: Phys = (0xA3, true, 0x1D);
const RWIN: Phys = (0x5C, true, 0x5C);
const W: Phys = (0x57, false, 0x11);
const Q: Phys = (0x51, false, 0x10);
const PHYS_F13: Phys = (0x7C, false, 0x64);
const ENYE: Phys = (0xC0, false, 0x27);
const PRTSC: Phys = (0x2C, true, 0x37);
const ALT_PRTSC: Phys = (0x2C, false, 0x54);

/// The virtual key `map::key_code` sends.
fn out_vk(key: Key) -> u16 {
    match key {
        Key::Shift => 0xA0,
        Key::Ctrl => 0xA2,
        Key::Super => 0x5B,
        Key::A => 0x41,
        Key::B => 0x42,
        Key::W => 0x57,
        _ => panic!("{key:?}"),
    }
}

/// `hook::State` and the system, with the inputs/apps mirrored for key tests.
struct World {
    core: RealCore,
    router: Router,
    keys: Keys,
    /// GetAsyncKeyState, per virtual key.
    os: BTreeSet<u16>,
    /// Applications' down state.
    down: BTreeSet<Button>,
    /// Shared::held
    held: BTreeSet<Button>,
    /// What applications get: (button, pressed).
    seen: Vec<(Button, bool)>,
    /// Output key events: (key, pressed).
    ran: Vec<(Key, bool)>,
    busy: bool,
    hook: bool,
    time: u32,
}

impl World {
    fn new(config: mousecraft_core::Config) -> Self {
        config.validate().unwrap();
        Self {
            core: RealCore::new(config),
            router: Router::default(),
            keys: Keys::default(),
            os: BTreeSet::new(),
            down: BTreeSet::new(),
            held: BTreeSet::new(),
            seen: Vec::new(),
            ran: Vec::new(),
            busy: false,
            hook: true,
            time: 0,
        }
    }

    fn advance(&mut self, ms: u32) {
        self.time = self.time.wrapping_add(ms);
    }

    fn flush(&mut self) {
        for event in std::mem::take(&mut self.core.out) {
            match event {
                OutputEvent::Button { button, pressed } => {
                    if pressed {
                        self.held.insert(button);
                    } else {
                        self.held.remove(&button);
                    }
                    self.deliver(button, pressed);
                }
                OutputEvent::Key { key, pressed } => {
                    self.ran.push((key, pressed));
                    if pressed {
                        self.held.insert(Button::Key(key));
                        self.os.insert(out_vk(key));
                    } else {
                        self.held.remove(&Button::Key(key));
                        self.os.remove(&out_vk(key));
                    }
                    self.deliver(Button::Key(key), pressed);
                }
                _ => {}
            }
        }
    }

    fn deliver(&mut self, button: Button, pressed: bool) {
        if pressed {
            self.down.insert(button);
        } else {
            self.down.remove(&button);
        }
        self.seen.push((button, pressed));
    }

    fn apply(&mut self, vk: u16, up: bool) {
        if up {
            self.os.remove(&vk);
        } else {
            self.os.insert(vk);
        }
    }

    fn route(&mut self, event: InputEvent, os_down: bool) -> Disposition {
        let core = (!self.busy).then_some(&mut self.core as &mut dyn Core);
        let disposition = self.router.handle(event, core, os_down);
        if disposition == Pass {
            if let ButtonUp(button) = event {
                self.held.remove(&button);
            }
            match event {
                ButtonDown(button) => self.deliver(button, true),
                ButtonUp(button) => self.deliver(button, false),
                _ => {}
            }
        }
        self.flush();
        disposition
    }

    fn input(&mut self, event: InputEvent) -> Disposition {
        let os_down = match event {
            ButtonUp(b) => !self.held.contains(&b) && self.down.contains(&b),
            _ => false,
        };
        self.route(event, os_down)
    }

    /// `State::on_key`.
    fn on_key(&mut self, (vk, ext, scan): Phys, up: bool) -> Disposition {
        let decoded = keys::decode(vk, ext, scan);
        let own_output = decoded.is_some_and(|key| self.held.contains(&Button::Key(key)));
        let system_down = keys::held_before(self.os.contains(&vk), own_output);
        let action = self.keys.event(vk, ext, scan, up, system_down, self.time);
        let output_holds_vk = self.held.iter().any(|button| match *button {
            Button::Key(key) => out_vk(key) == vk,
            _ => false,
        });
        let up_passes = up && keys::pass_up(self.os.contains(&vk), output_holds_vk);
        match action {
            KeyAction::Press(key) => self.route(ButtonDown(Button::Key(key)), false),
            KeyAction::Release(key) => self.route(ButtonUp(Button::Key(key)), up_passes),
            KeyAction::Repeat(key) => {
                let d = if up_passes {
                    Pass
                } else {
                    self.router.repeat(Button::Key(key))
                };
                if d == Pass {
                    self.deliver(Button::Key(key), !up);
                }
                d
            }
            KeyAction::Ignore => Pass,
        }
    }

    fn key_phys(&mut self, p: Phys, up: bool) -> Disposition {
        let d = if self.hook { self.on_key(p, up) } else { Pass };
        if d == Pass {
            self.apply(p.0, up);
        }
        self.flush();
        d
    }

    fn key(&mut self, vk: u16, scan: u32, up: bool) -> Disposition {
        self.key_phys((vk, false, scan), up)
    }

    fn down(&mut self, p: Phys) -> Disposition {
        self.key_phys(p, false)
    }

    fn up(&mut self, p: Phys) -> Disposition {
        self.key_phys(p, true)
    }

    fn release_all(&mut self) {
        let down = self.down.clone();
        self.router
            .release_all_keeping(|button| !button.is_key() && down.contains(&button));
        if !self.busy {
            self.router.drain(&mut self.core);
            self.flush();
        }
    }

    fn release_all_loss(&mut self) {
        self.router.release_all();
        if !self.busy {
            self.router.drain(&mut self.core);
            self.flush();
        }
    }

    fn session_loss(&mut self) {
        let out = self.core.engine.stop_macros(mousecraft_core::Timestamp(0));
        self.core.out.extend(out);
        self.flush();
        self.release_all_loss();
        self.keys.reset();
    }

    fn desktop_switch(&mut self) {
        self.session_loss();
    }

    fn elevated_focus(&mut self) {
        self.release_all_loss();
        self.keys.reset();
    }

    fn remove_keyboard_hook(&mut self) {
        self.router.remove_keyboard_hook();
        if !self.busy {
            self.router.drain(&mut self.core);
            self.flush();
        }
        self.keys.reset();
    }

    /// The event loop: hooks lock free, drain, keyboard hook as `wanted`.
    fn pump(&mut self) {
        if !self.busy {
            self.router.drain(&mut self.core);
            self.flush();
        }
        let wanted = self
            .core
            .engine
            .bound_buttons()
            .iter()
            .any(|button| button.is_key())
            || self.router.has_consumed_key();
        if self.hook && !wanted {
            self.hook = false;
            self.keys.reset();
            self.router.remove_keyboard_hook();
            if !self.busy {
                self.router.drain(&mut self.core);
                self.flush();
            }
        } else if !self.hook && wanted {
            self.keys.reset();
            self.hook = true;
        }
    }

    fn stall(&mut self) {
        let down = self.down.clone();
        self.router
            .release_all_keeping(|button| !button.is_key() && down.contains(&button));
        self.pump();
    }

    fn elevated(&mut self) {
        self.router.release_all();
        self.keys.reset();
        self.pump();
    }

    fn set_config(&mut self, config: mousecraft_core::Config) {
        let out = self
            .core
            .engine
            .set_config(config, mousecraft_core::Timestamp(0));
        self.core.out.extend(out);
        self.flush();
        self.pump();
    }
}

fn bind(bindings: &[(Button, mousecraft_core::Action)]) -> mousecraft_core::Config {
    let mut config = mousecraft_core::Config::default();
    for (button, action) in bindings {
        config.profiles[0].layers[0]
            .bindings
            .insert(*button, action.clone());
    }
    config
}

fn tap(key: Key) -> mousecraft_core::Action {
    mousecraft_core::Action::Keys {
        keys: vec![key],
        mode: mousecraft_core::config::KeyMode::Tap,
    }
}

fn hold(key: Key) -> mousecraft_core::Action {
    mousecraft_core::Action::Keys {
        keys: vec![key],
        mode: mousecraft_core::config::KeyMode::Hold,
    }
}

fn left() -> mousecraft_core::Action {
    mousecraft_core::Action::Button {
        button: Button::Left,
    }
}

#[test]
fn a_release_under_another_layout_ends_the_press() {
    let mut w = World::new(bind(&[(Button::Key(Key::Q), hold(Key::Ctrl))]));
    // Scan code 0x10 is VK_Q under US and VK_A under French.
    assert_eq!(w.key(0x51, 0x10, false), Consume);
    assert!(w.down.contains(&Button::Key(Key::Ctrl)));
    w.key(0x41, 0x10, true); // same physical key, after the focus moved
    assert!(!w.down.contains(&Button::Key(Key::Ctrl)), "Ctrl stays down");
}

#[test]
fn left_and_right_modifiers_are_separate_physical_keys() {
    let mut w = World::new(bind(&[(Button::Key(Key::Shift), hold(Key::Ctrl))]));
    assert_eq!(w.key(0xA0, 0x2A, false), Consume); // left
    assert_eq!(w.key(0xA1, 0x36, false), Consume); // right, a second finger
    w.seen.clear();
    assert_eq!(w.key(0xA0, 0x2A, true), Consume); // left goes up
    assert_eq!(w.seen, [], "the first release ended the trigger too early");
    assert_eq!(w.key(0xA1, 0x36, true), Consume); // right goes up
    assert_eq!(w.seen, [(Button::Key(Key::Ctrl), false)]);

    let mut w = World::new(mousecraft_core::Config::default());
    assert_eq!(w.key(0xA0, 0x2A, false), Pass);
    assert_eq!(w.key(0xA1, 0x36, false), Pass);
    assert_eq!(w.key(0xA0, 0x2A, true), Pass);
    assert_eq!(w.key(0xA1, 0x36, true), Pass);
    assert_eq!(
        w.seen,
        [
            (Button::Key(Key::Shift), true),
            (Button::Key(Key::Shift), true),
            (Button::Key(Key::Shift), false),
            (Button::Key(Key::Shift), false),
        ]
    );
}

#[test]
fn fake_shift_events_with_scan_bit_200_are_ignored() {
    assert_eq!(keys::decode(0xA0, false, 0x22A), None);
    assert_eq!(keys::decode(0xA0, false, 0x236), None);
}

#[test]
fn punctuation_keys_follow_us_positions_by_scan_code() {
    use mousecraft_core::Key::*;
    let rows = [
        (0x0C, 0xBD, Minus),
        (0x0D, 0xBB, Equal),
        (0x1A, 0xDB, LeftBracket),
        (0x1B, 0xDD, RightBracket),
        (0x2B, 0xDC, Backslash),
        (0x27, 0xBA, Semicolon),
        (0x28, 0xDE, Apostrophe),
        (0x29, 0xC0, Grave),
        (0x33, 0xBC, Comma),
        (0x34, 0xBE, Period),
        (0x35, 0xBF, Slash),
    ];
    for (scan, vk, key) in rows {
        assert_eq!(
            keys::decode(vk, false, scan),
            Some(key),
            "US scan {scan:#x}"
        );
        assert_eq!(keys::decode(vk, false, 0), Some(key), "fallback vk {vk:#x}");
    }
    // Spanish: the key right of L (n-tilde) is scan 0x27 with VK_OEM_3.
    assert_eq!(keys::decode(0xC0, false, 0x27), Some(Semicolon));
    assert_ne!(
        keys::decode(0xC0, false, 0x27),
        Some(Grave),
        "n-tilde fired key_grave"
    );
    // German row: o-umlaut/right of L is 0x27, the grave position is 0x29 with VK_OEM_5.
    assert_eq!(keys::decode(0xC0, false, 0x27), Some(Semicolon));
    assert_eq!(keys::decode(0xDC, false, 0x29), Some(Grave));
    assert_eq!(keys::decode(0xDB, false, 0x2B), Some(Backslash));
    assert_eq!(keys::decode(0xC0, false, 0x28), Some(Apostrophe));
    // Keypad slash (extended) is not the main Slash key.
    assert_eq!(keys::decode(0xBF, true, 0x35), None);
}

#[test]
fn keys_without_keypad_twins_ignore_the_extended_flag() {
    use mousecraft_core::Key::*;
    assert_eq!(keys::decode(0x2C, false, 0x54), Some(PrintScreen));
    assert_eq!(keys::decode(0x2C, true, 0x54), Some(PrintScreen));
    let plain = [
        (0x5B, Super),
        (0x5C, Super),
        (0x5D, Menu),
        (0xAF, VolumeUp),
        (0xAE, VolumeDown),
        (0xAD, VolumeMute),
        (0xB3, MediaPlayPause),
        (0xB0, MediaNext),
        (0xB1, MediaPrevious),
        (0xB2, MediaStop),
        (0xA6, BrowserBack),
        (0xA7, BrowserForward),
        (0xA8, BrowserRefresh),
        (0xAC, BrowserHome),
    ];
    for (vk, key) in plain {
        assert_eq!(keys::decode(vk, true, 0), Some(key), "extended {vk:#x}");
        assert_eq!(keys::decode(vk, false, 0), Some(key), "plain {vk:#x}");
    }
    // The keypad twins still never match.
    assert_eq!(keys::decode(0x0D, false, 0x1C), Some(Enter));
    assert_eq!(keys::decode(0x0D, true, 0x1C), None);
    for (vk, key) in [
        (0x2D, Insert),
        (0x2E, Delete),
        (0x24, Home),
        (0x23, End),
        (0x21, PageUp),
        (0x22, PageDown),
        (0x26, Up),
        (0x28, Down),
        (0x25, Left),
        (0x27, Right),
    ] {
        assert_eq!(keys::decode(vk, true, 0), Some(key), "extended {vk:#x}");
        assert_eq!(keys::decode(vk, false, 0), None, "keypad {vk:#x}");
    }
}

#[test]
fn a_lost_up_on_lock_desktop_switch_or_elevated_focus_forgets_the_key() {
    for loss in [
        World::session_loss,
        World::desktop_switch,
        World::elevated_focus,
    ] {
        let mut w = World::new(bind(&[(F13, tap(Key::A))]));
        assert_eq!(w.key(VK_F13, 0x64, false), Consume);
        loss(&mut w); // the Up goes to the lock screen / secure desktop / UAC
        w.seen.clear();
        assert_eq!(
            w.key(VK_F13, 0x64, false),
            Consume,
            "the trigger reached the application"
        );
        assert_eq!(
            w.seen,
            [(Button::Key(Key::A), true), (Button::Key(Key::A), false)]
        );
    }
}

#[test]
fn repeats_stay_swallowed_after_a_forced_release() {
    let mut w = World::new(bind(&[(F13, tap(Key::A))]));
    w.key(VK_F13, 0x64, false);
    assert_eq!(w.key(VK_F13, 0x64, false), Consume);
    w.release_all(); // a 200 ms stall; the key is still held
    assert_eq!(
        w.key(VK_F13, 0x64, false),
        Consume,
        "the autorepeat reached the application"
    );
}

#[test]
fn a_key_already_down_when_the_hook_installs_is_a_passed_repeat() {
    let mut w = World::new(bind(&[(F13, tap(Key::A))]));
    w.os.insert(VK_F13); // pressed before the hook existed: the system has it down
    assert_eq!(w.key(VK_F13, 0x64, false), Pass);
    assert_eq!(w.core.out, []);
    assert!(
        !w.seen.contains(&(Button::Key(Key::A), true)),
        "a binding ran: {:?}",
        w.seen
    );
    assert_eq!(w.key(VK_F13, 0x64, true), Pass);
}

struct Rng(u64);

impl Rng {
    fn below(&mut self, n: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0 % n
    }
}

/// Random sequences with the real engine. `faults` adds busy locks and forced releases.
fn fuzz(faults: bool, check_early: bool) {
    const SEEDS: u64 = 10_000;
    let buttons = [
        Button::Left,
        Button::Right,
        Button::Back,
        Button::Forward,
        Button::Middle,
    ];
    for seed in 1..=SEEDS {
        let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
        let mut w = World::new(bind(&[
            (Button::Back, left()),
            (Button::Forward, left()),
            (
                Button::Middle,
                mousecraft_core::Action::Button {
                    button: Button::Right,
                },
            ),
            (F13, tap(Key::A)),
        ]));
        let mut phys: BTreeSet<Button> = BTreeSet::new();
        let mut trace = Vec::new();
        for _ in 0..30 {
            w.busy = faults && rng.below(5) == 0;
            match rng.below(if faults { 12 } else { 10 }) {
                0..=9 => {
                    let b = buttons[rng.below(5) as usize];
                    if phys.remove(&b) {
                        trace.push(format!("up {b:?} busy={}", w.busy));
                        w.input(ButtonUp(b));
                    } else {
                        phys.insert(b);
                        trace.push(format!("down {b:?} busy={}", w.busy));
                        w.input(ButtonDown(b));
                    }
                }
                _ => {
                    trace.push("release_all".into());
                    w.release_all();
                }
            }
            if check_early {
                let want = [Button::Left, Button::Back, Button::Forward]
                    .iter()
                    .any(|b| phys.contains(b));
                assert_eq!(
                    w.down.contains(&Button::Left),
                    want,
                    "seed {seed}: {trace:#?}"
                );
                let want = [Button::Right, Button::Middle]
                    .iter()
                    .any(|b| phys.contains(b));
                assert_eq!(
                    w.down.contains(&Button::Right),
                    want,
                    "seed {seed}: {trace:#?}"
                );
            }
        }
        w.busy = false;
        for b in phys {
            trace.push(format!("up {b:?}"));
            w.input(ButtonUp(b));
        }
        w.router.drain(&mut w.core);
        w.flush();
        assert!(
            w.down.is_empty(),
            "seed {seed}: stuck {:?}: {trace:#?}",
            w.down
        );
    }
}

#[test]
fn random_sequences_without_faults_match_the_expected_button_state() {
    fuzz(false, true);
}

#[test]
fn random_sequences_with_faults_never_leave_a_button_stuck() {
    fuzz(true, false);
}

#[test]
fn removing_the_keyboard_hook_feeds_a_held_key_up_to_the_engine() {
    let mut w = World::new(bind(&[(Button::Key(Key::F14), tap(Key::B))]));
    assert_eq!(w.key(VK_F13, 0x64, false), Pass); // unbound
    let out = w.core.engine.set_config(
        mousecraft_core::Config::default(),
        mousecraft_core::Timestamp(0),
    );
    w.core.out.extend(out);
    w.remove_keyboard_hook();
    w.os.remove(&VK_F13); // the Up is not seen
    let out = w
        .core
        .engine
        .set_config(bind(&[(F13, tap(Key::A))]), mousecraft_core::Timestamp(0));
    w.core.out.extend(out);
    assert_eq!(w.key(VK_F13, 0x64, false), Consume, "a bound key was typed");
}

#[test]
fn a_consumed_key_keeps_the_keyboard_hook_wanted_until_release_or_loss() {
    let (mut router, mut engine) = (Router::default(), Engine::default());
    let trigger = Button::Key(Key::F13);
    assert!(!router.has_consumed_key());
    assert_eq!(free(&mut router, &mut engine, ButtonDown(trigger)), Consume);
    assert!(router.has_consumed_key());
    assert_eq!(free(&mut router, &mut engine, ButtonUp(trigger)), Consume);
    assert!(!router.has_consumed_key());
    assert_eq!(free(&mut router, &mut engine, ButtonDown(trigger)), Consume);
    router.release_all();
    assert!(!router.has_consumed_key());
}

#[test]
fn removing_the_keyboard_hook_releases_consumed_keys_and_drops_released_ones() {
    let (mut router, mut engine) = (Router::default(), Engine::default());
    let trigger = Button::Key(Key::F13);
    assert_eq!(free(&mut router, &mut engine, ButtonDown(trigger)), Consume);
    engine.take();
    router.remove_keyboard_hook();
    router.drain(&mut engine);
    assert_eq!(engine.take(), [ButtonUp(trigger)]);

    assert_eq!(free(&mut router, &mut engine, ButtonDown(trigger)), Consume);
    router.release_all();
    assert_eq!(router.repeat(trigger), Consume);
    router.remove_keyboard_hook();
    assert_eq!(router.repeat(trigger), Pass);
}

#[test]
fn after_a_stall_a_passed_button_still_down_is_kept_held() {
    let mut w = World::new(bind(&[(BACK, left())]));
    w.input(ButtonDown(Button::Left));
    w.release_all(); // a stall; Left is still down, and the system knows
    w.input(ButtonDown(BACK));
    w.input(ButtonUp(BACK));
    assert!(
        w.down.contains(&Button::Left),
        "Back lifted a button the user holds"
    );
}

#[test]
fn after_a_stall_back_cannot_release_a_passed_button_early() {
    let mut w = World::new(bind(&[(BACK, left())]));
    w.input(ButtonDown(Button::Left));
    w.release_all();
    w.input(ButtonDown(BACK));
    w.input(ButtonUp(Button::Left));
    assert!(
        w.down.contains(&Button::Left),
        "Left went up while Back holds it"
    );
}

#[test]
fn a_passed_physical_up_clears_the_output_hold() {
    let mut w = World::new(bind(&[(BACK, left())]));
    w.input(ButtonDown(BACK)); // we press Left
    w.input(ButtonDown(Button::Left)); // so does the user
    w.input(ButtonUp(BACK)); // the engine emits nothing: the user holds it
    w.input(ButtonUp(Button::Left));
    assert!(w.down.is_empty());
    let config = bind(&[(Button::Left, mousecraft_core::Action::Disabled)]);
    w.core
        .engine
        .set_config(config, mousecraft_core::Timestamp(0));
    // Consumed, but too late: the hook timed out and the system saw the press.
    assert_eq!(w.input(ButtonDown(Button::Left)), Consume);
    w.down.insert(Button::Left);
    w.input(ButtonUp(Button::Left));
    assert!(w.down.is_empty(), "Left stays down");
}

#[test]
fn keys_reset_forgets_held_physical_keys() {
    let mut keys = Keys::default();
    assert_eq!(
        keys.event(0x7C, false, 0, false, false, 0),
        KeyAction::Press(Key::F13)
    );
    keys.reset();
    assert_eq!(
        keys.event(0x7C, false, 0, false, false, 0),
        KeyAction::Press(Key::F13),
        "a reset key still repeated"
    );
}

#[test]
fn right_ctrl_is_decoded() {
    assert_eq!(keys::decode(0xA3, true, 0x1D), Some(Key::Ctrl));
}

#[test]
fn a_passed_press_is_forgotten_when_its_up_passes() {
    let (mut router, mut engine) = (Router::default(), Engine::default());
    assert_eq!(
        free(&mut router, &mut engine, ButtonDown(Button::Left)),
        Pass
    );
    assert_eq!(free(&mut router, &mut engine, ButtonUp(Button::Left)), Pass);
    engine.take();
    router.release_all();
    router.drain(&mut engine);
    assert_eq!(engine.take(), [], "a stale passed press sent a late Up");
}

struct Flip {
    calls: Vec<InputEvent>,
}

impl Core for Flip {
    fn input(&mut self, event: InputEvent) -> Disposition {
        self.calls.push(event);
        if matches!(event, ButtonDown(Button::Left)) {
            let downs = self
                .calls
                .iter()
                .filter(|e| matches!(e, ButtonDown(Button::Left)))
                .count();
            if downs == 1 { Pass } else { Consume }
        } else {
            Consume
        }
    }

    fn app(&mut self, _: AppInfo) {}
}

#[test]
fn a_consumed_press_replaces_a_previous_passed_press() {
    let mut router = Router::default();
    let mut flip = Flip { calls: Vec::new() };
    assert_eq!(
        router.handle(ButtonDown(Button::Left), Some(&mut flip), false),
        Pass
    );
    assert_eq!(
        router.handle(ButtonDown(Button::Left), Some(&mut flip), false),
        Consume
    );
    flip.calls.clear();
    router.release_all();
    router.drain(&mut flip);
    assert_eq!(
        flip.calls,
        [ButtonUp(Button::Left)],
        "the consumed press was released twice"
    );
}

fn serve_tick(due: Instant) -> Vec<OutputEvent> {
    let (report, sent) = mpsc::channel();
    let (messages, inbox) = mpsc::channel();
    let thread = thread::spawn(move || {
        let system = System {
            report: Some(report),
            ..System::default()
        };
        let mut injector = Injector::new(system);
        serve(&inbox, &mut injector);
    });
    messages
        .send(Message::Events(Batch::tick(vec![wheel(600); 60], due)))
        .unwrap();
    messages.send(Message::Stop).unwrap();
    thread.join().unwrap();
    sent.try_iter().collect()
}

#[test]
fn serve_caps_a_late_tick_batch_and_not_an_on_time_one() {
    let late = serve_tick(Instant::now() - Duration::from_millis(150));
    assert_eq!(late, [wheel(1_200)]);
    let on_time = serve_tick(Instant::now());
    assert_eq!(on_time, [wheel(32_760), wheel(3_240)]);
}

#[test]
fn a_trigger_key_held_by_our_own_output_still_runs_on_a_physical_press() {
    // Holding F13 emits W down; W is itself a trigger bound to A.
    let mut w = World::new(bind(&[
        (F13, hold(Key::W)),
        (Button::Key(Key::W), tap(Key::A)),
    ]));
    assert_eq!(w.key(VK_F13, 0x64, false), Consume);
    assert!(w.held.contains(&Button::Key(Key::W)));
    w.seen.clear();
    // Physical W press (scan 0x11): our own output holds W, so GetAsyncKeyState
    // sees it down, but this is a new press and must run the binding.
    assert_eq!(w.key(0x57, 0x11, false), Consume);
    assert_eq!(
        w.seen,
        [(Button::Key(Key::A), true), (Button::Key(Key::A), false)]
    );
}

#[test]
fn a_key_down_because_our_output_holds_it_was_not_held_before() {
    assert!(keys::held_before(true, false));
    assert!(!keys::held_before(true, true));
    assert!(!keys::held_before(false, false));
    assert!(!keys::held_before(false, true));
}

#[test]
fn unicode_packet_events_are_not_punctuation_keys() {
    for ch in "'()+345\r".chars() {
        assert_eq!(
            keys::decode(0xE7, false, ch as u32),
            None,
            "{ch:?} decodes as a key"
        );
    }
}

#[test]
fn unicode_packet_text_is_not_eaten_by_a_punctuation_trigger() {
    let mut w = World::new(bind(&[(Button::Key(Key::Comma), tap(Key::A))]));
    assert_eq!(w.key(0xE7, '3' as u32, false), Pass, "a typed 3 was eaten");
    assert_eq!(w.key(0xE7, '3' as u32, true), Pass);
}

#[test]
fn unicode_packet_text_is_not_a_repeat_of_a_held_trigger() {
    let mut w = World::new(bind(&[(F13, hold(Key::Ctrl))]));
    assert_eq!(w.key(VK_F13, 0x64, false), Consume);
    assert_eq!(w.key(0xE7, 'd' as u32, false), Pass, "a typed d was eaten");
    assert_eq!(w.key(0xE7, 'd' as u32, true), Pass);
    assert!(
        w.down.contains(&Button::Key(Key::Ctrl)),
        "a typed d ended the Hold of F13"
    );
}

#[test]
fn an_up_for_a_side_the_system_holds_passes_even_if_the_other_side_is_consumed() {
    let mut w = World::new(bind(&[(Button::Key(Key::Shift), tap(Key::A))]));
    w.hook = false;
    w.down(LSHIFT);
    w.hook = true;
    assert_eq!(w.down(RSHIFT), Consume);
    assert_eq!(w.up(LSHIFT), Pass, "the system waits for this Up");
    w.up(RSHIFT);
    assert!(w.os.is_empty(), "stuck: {:x?}", w.os);
}

#[test]
fn an_up_passes_when_our_output_holds_the_other_sides_virtual_key() {
    let mut w = World::new(bind(&[
        (F13, hold(Key::Shift)),
        (Button::Key(Key::Shift), mousecraft_core::Action::Disabled),
    ]));
    w.down(PHYS_F13); // output holds left Shift (VK_LSHIFT)
    assert_eq!(w.down(RSHIFT), Consume);
    w.os.insert(0xA1); // late answer: the system also saw right Shift down
    assert_eq!(w.up(RSHIFT), Pass, "right Shift stayed down");
    assert!(!w.os.contains(&0xA1));
}

fn bind_keys(bindings: &[(Key, mousecraft_core::Action)]) -> mousecraft_core::Config {
    let mut config = mousecraft_core::Config::default();
    for (key, action) in bindings {
        config.profiles[0].layers[0]
            .bindings
            .insert(Button::Key(*key), action.clone());
    }
    config
}

#[derive(Clone, Copy, PartialEq)]
struct Faults {
    busy: bool,
    stall: bool,
    elevated: bool,
    config: bool,
    /// Our answer comes too late: the system gets the event as well.
    late: bool,
    /// The hook is not called for an Up.
    lost: bool,
    /// Left and right sides of one modifier.
    sides: bool,
}

const NO_FAULTS: Faults = Faults {
    busy: false,
    stall: false,
    elevated: false,
    config: false,
    late: false,
    lost: false,
    sides: true,
};

const KEY_FUZZ_SEEDS: u64 = 5_000;

fn check_key_fuzz(f: Faults) {
    if let Err(error) = key_fuzz(f) {
        panic!("{error}");
    }
}

fn key_fuzz(f: Faults) -> Result<(), String> {
    let mut pool = vec![LSHIFT, LCTRL, Q, PHYS_F13, ENYE, W, RWIN];
    if f.sides {
        pool.extend([RSHIFT, RCTRL]);
    }
    let never = [W, RWIN]; // never bound
    let triggers = [Key::Shift, Key::Ctrl, Key::Q, Key::F13, Key::Semicolon];
    for seed in 1..=KEY_FUZZ_SEEDS {
        let mut r = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
        let random = |r: &mut Rng| {
            let mut b = Vec::new();
            for t in triggers {
                match r.below(6) {
                    0 => b.push((t, tap(Key::A))),
                    1 => b.push((t, hold(Key::W))),
                    2 => b.push((t, hold(Key::Shift))),
                    3 => b.push((t, hold(Key::Ctrl))),
                    _ => {}
                }
            }
            bind_keys(&b)
        };
        let mut w = World::new(random(&mut r));
        w.pump();
        let mut phys: BTreeSet<usize> = BTreeSet::new();
        let mut last = None;
        let mut elevated = false;
        let mut trace = Vec::new();
        for _ in 0..25 {
            w.busy = f.busy && r.below(5) == 0;
            match r.below(16) {
                0..=9 => {
                    let i = r.below(pool.len() as u64) as usize;
                    let up = phys.remove(&i);
                    if !up {
                        phys.insert(i);
                        last = Some(i);
                    } else if last == Some(i) {
                        last = None;
                    }
                    let seen = !elevated;
                    if f.lost && up && r.below(6) == 0 {
                        trace.push(format!("LOST up {:x?}", pool[i]));
                        w.apply(pool[i].0, true);
                        continue;
                    }
                    let hook = w.hook;
                    if !seen {
                        w.hook = false;
                    }
                    let d = w.key_phys(pool[i], up);
                    if !seen {
                        w.hook = hook;
                    }
                    if d == Consume && f.late && r.below(6) == 0 {
                        trace.push("LATE".into());
                        w.apply(pool[i].0, up);
                    }
                    trace.push(format!(
                        "up={up} {:x?} hook={} {d:?}",
                        pool[i],
                        w.hook && seen
                    ));
                    if never.contains(&pool[i]) && d == Consume {
                        return Err(format!("seed {seed}: eaten: {trace:#?}"));
                    }
                }
                10..=11 => {
                    if let Some(i) = last
                        && !elevated
                    {
                        let d = w.key_phys(pool[i], false);
                        trace.push(format!("repeat {:x?} {d:?}", pool[i]));
                        if never.contains(&pool[i]) && d == Consume {
                            return Err(format!("seed {seed}: eaten: {trace:#?}"));
                        }
                    }
                }
                12 if f.stall => {
                    trace.push("stall".into());
                    w.stall();
                }
                13 if f.elevated => {
                    elevated = !elevated;
                    trace.push(format!("elevated={elevated}"));
                    if elevated {
                        w.elevated();
                    }
                }
                14 if f.config => {
                    let c = random(&mut r);
                    trace.push(format!("config {:?}", c.profiles[0].layers[0].bindings));
                    w.set_config(c);
                }
                _ => {}
            }
            w.pump();
        }
        w.busy = false;
        w.pump();
        if elevated {
            trace.push("back".into());
        }
        for i in std::mem::take(&mut phys) {
            let d = w.up(pool[i]);
            trace.push(format!("final up {:x?} {d:?}", pool[i]));
        }
        w.pump();
        let bindings = w.core.engine.config().profiles[0].layers[0]
            .bindings
            .clone();
        if !w.os.is_empty() || !w.held.is_empty() && !f.busy {
            return Err(format!(
                "seed {seed}: stuck os={:x?} held={:?} {bindings:?} {trace:#?}",
                w.os, w.held
            ));
        }
        if w.router.has_consumed_key() && !f.lost {
            return Err(format!("seed {seed}: hook kept {trace:#?}"));
        }
        for p in &pool {
            let bound = bindings.contains_key(&Button::Key(keys::decode(p.0, p.1, p.2).unwrap()));
            w.ran.clear();
            let d = w.down(*p);
            let hook = w.hook;
            let ran = !w.ran.is_empty();
            w.up(*p);
            w.pump();
            if (bound && hook) != (d == Consume) || bound && hook && !ran {
                return Err(format!(
                    "seed {seed}: later press {p:x?} bound={bound} {d:?} ran={ran} {bindings:?} {trace:#?}"
                ));
            }
            if !w.os.is_empty() {
                return Err(format!(
                    "seed {seed}: later stuck {:x?} after {p:x?} {trace:#?}",
                    w.os
                ));
            }
        }
    }
    Ok(())
}

#[test]
fn random_key_sequences_without_faults_are_safe() {
    check_key_fuzz(NO_FAULTS);
}

#[test]
fn random_key_sequences_with_config_changes_are_safe() {
    check_key_fuzz(Faults {
        config: true,
        ..NO_FAULTS
    });
}

#[test]
fn random_key_sequences_with_busy_locks_are_safe() {
    check_key_fuzz(Faults {
        busy: true,
        config: true,
        ..NO_FAULTS
    });
}

#[test]
fn random_key_sequences_with_stalls_are_safe() {
    check_key_fuzz(Faults {
        stall: true,
        busy: true,
        config: true,
        ..NO_FAULTS
    });
}

#[test]
fn random_key_sequences_with_elevated_windows_are_safe() {
    check_key_fuzz(Faults {
        elevated: true,
        stall: true,
        ..NO_FAULTS
    });
}

#[test]
fn random_key_sequences_with_elevated_windows_one_side_are_safe() {
    check_key_fuzz(Faults {
        elevated: true,
        stall: true,
        busy: true,
        config: true,
        sides: false,
        ..NO_FAULTS
    });
}

#[test]
fn random_key_sequences_with_late_answers_are_safe() {
    check_key_fuzz(Faults {
        late: true,
        ..NO_FAULTS
    });
}

#[test]
fn random_key_sequences_with_late_answers_one_side_are_safe() {
    check_key_fuzz(Faults {
        late: true,
        stall: true,
        busy: true,
        config: true,
        elevated: true,
        sides: false,
        ..NO_FAULTS
    });
}

#[test]
fn print_screen_up_after_alt_releases_the_trigger() {
    let mut w = World::new(bind(&[(Button::Key(Key::PrintScreen), hold(Key::Ctrl))]));
    w.down(ALT_PRTSC); // with Alt held
    assert!(w.held.contains(&Button::Key(Key::Ctrl)));
    w.up(PRTSC); // Alt went up first
    assert!(
        !w.held.contains(&Button::Key(Key::Ctrl)),
        "Ctrl stays down after PrintScreen was released"
    );
}

#[test]
fn print_screen_still_runs_after_an_alt_release() {
    let mut w = World::new(bind(&[(Button::Key(Key::PrintScreen), tap(Key::A))]));
    w.down(ALT_PRTSC);
    w.up(PRTSC);
    w.ran.clear();
    for _ in 0..3 {
        w.down(PRTSC);
        w.up(PRTSC);
    }
    assert_eq!(w.ran.len(), 6, "three presses ran {:?}", w.ran);
}

#[test]
fn letters_and_digits_decode_by_virtual_key_not_punctuation_scan() {
    assert_eq!(keys::decode(0x4D, false, 0x27), Some(Key::M)); // AZERTY M
    assert_eq!(keys::decode(0x53, false, 0x27), Some(Key::S)); // Dvorak S
    assert_eq!(keys::decode(0x57, false, 0x28), Some(Key::W));
    assert_eq!(keys::decode(0x56, false, 0x2B), Some(Key::V));
    assert_eq!(keys::decode(0x5A, false, 0x33), Some(Key::Z));
    assert_eq!(keys::decode(0x31, false, 0x27), Some(Key::Digit1));
}

#[test]
fn a_new_press_after_a_lost_up_in_a_stall_runs() {
    let mut w = World::new(bind(&[(F13, tap(Key::A))]));
    w.down(PHYS_F13);
    w.stall(); // the hook timed out on the Up: it was never called
    w.ran.clear();
    w.advance(2001);
    w.down(PHYS_F13);
    assert_eq!(w.ran.len(), 2, "the press was swallowed and nothing ran");
}

#[test]
fn an_unbound_key_after_a_lost_up_is_not_eaten() {
    let mut w = World::new(bind(&[(F13, tap(Key::A))]));
    w.down(PHYS_F13); // its Up is lost without a detected stall
    w.set_config(mousecraft_core::Config::default());
    assert!(w.hook, "kept for the Up");
    w.advance(2001);
    assert_eq!(w.down(PHYS_F13), Pass, "an unbound key was eaten");
}

#[test]
fn a_down_after_the_wrapping_time_counter_is_a_new_press() {
    let mut keys = Keys::default();
    let start = u32::MAX - 999;
    assert_eq!(
        keys.event(0x7C, false, 0x64, false, false, start),
        KeyAction::Press(Key::F13)
    );
    // 1500 ms later across the wrap: still a repeat.
    assert_eq!(
        keys.event(0x7C, false, 0x64, false, false, 500),
        KeyAction::Repeat(Key::F13)
    );
    // Exactly 2000 ms after the last Down: still a repeat.
    assert_eq!(
        keys.event(0x7C, false, 0x64, false, false, 2500),
        KeyAction::Repeat(Key::F13)
    );
    // 2001 ms after the last Down: a new press.
    assert_eq!(
        keys.event(0x7C, false, 0x64, false, false, 4501),
        KeyAction::Press(Key::F13)
    );
}
