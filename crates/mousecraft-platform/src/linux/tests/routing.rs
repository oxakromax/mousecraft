//! Output routing between several mice and a key node, with the real engine.

use mousecraft_core::config::{KeyMode, Layer, Playback, SequenceStep};
use mousecraft_core::{Action, Config, Engine};

use super::*;

struct EngineHooks {
    engine: Arc<Mutex<Engine>>,
}

impl Hooks for EngineHooks {
    fn on_input(&mut self, event: McInput, now: Timestamp) -> (Disposition, Vec<OutputEvent>) {
        let output = self
            .engine
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .handle(event, now);
        (output.disposition, output.events)
    }

    fn on_tick(&mut self, now: Timestamp) -> Vec<OutputEvent> {
        self.engine
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .tick(now)
    }

    fn next_deadline(&self) -> Option<Timestamp> {
        self.engine
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .next_deadline()
    }

    fn on_active_app(&mut self, _app: AppInfo, _now: Timestamp) -> Vec<OutputEvent> {
        Vec::new()
    }

    fn wants_device(&self, _device: &DeviceDescriptor) -> bool {
        true
    }

    fn wants_keys(&self) -> bool {
        true
    }

    fn stop_macros(&mut self, now: Timestamp) -> Vec<OutputEvent> {
        self.engine
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .stop_macros(now)
    }
}

fn engine_with(bindings: &[(Button, Action)]) -> Engine {
    let mut config = Config::default();
    for (button, action) in bindings {
        config.profiles[0].layers[0]
            .bindings
            .insert(*button, action.clone());
    }
    config.validate().expect("test config must validate");
    Engine::new(config)
}

fn rig_with_engine(engine: Engine) -> (Rig, Arc<Mutex<Engine>>) {
    let mut rig = Rig::new();
    let engine = Arc::new(Mutex::new(engine));
    let hooks: Arc<Mutex<dyn Hooks>> = Arc::new(Mutex::new(EngineHooks {
        engine: engine.clone(),
    }));
    rig.backend.hooks = hooks;
    (rig, engine)
}

fn frame_id(rig: &mut Rig, id: u64, events: &[InputEvent]) {
    let idx = rig.backend.device_index(id).expect("device is grabbed");
    rig.frame(idx, events);
}

fn three_devices(engine: Engine) -> (Rig, Arc<Mutex<Engine>>) {
    let (mut rig, engine) = rig_with_engine(engine);
    rig.add(1, HI);
    rig.add(2, HI);
    rig.plug_key_node(3, Fake::default());
    rig.reconcile();
    (rig, engine)
}

fn assert_nothing_down(rig: &Rig) {
    for device in &rig.backend.devices {
        assert!(
            device.clone.down.is_empty(),
            "{} still holds {:?} down",
            device.desc.name,
            device.clone.down
        );
    }
    if let Some(keyboard) = &rig.backend.keyboard {
        assert!(keyboard.down.is_empty(), "keyboard still holds keys down");
    }
}

fn left_events(frames: &[Vec<InputEvent>]) -> Vec<(u16, i32)> {
    let left = KeyCode::BTN_LEFT.0;
    flat(frames)
        .into_iter()
        .filter(|(code, _)| *code == left)
        .collect()
}

#[test]
fn key_node_output_follows_the_last_mouse_that_sent_a_button() {
    let (mut rig, _engine) = three_devices(engine_with(&[(
        Button::Key(Key::F13),
        Action::Button {
            button: Button::Left,
        },
    )]));

    frame_id(&mut rig, 2, &[key(KeyCode::BTN_RIGHT, 1)]);
    frame_id(&mut rig, 2, &[key(KeyCode::BTN_RIGHT, 0)]);
    frame_id(&mut rig, 3, &[key(KeyCode::KEY_F13, 1)]);
    frame_id(&mut rig, 3, &[key(KeyCode::KEY_F13, 0)]);

    let left = KeyCode::BTN_LEFT.0;
    assert_eq!(left_events(&rig.clone_frames(2)), [(left, 1), (left, 0)]);
    assert!(rig.clone_frames(1).is_empty());
    assert_nothing_down(&rig);
}

#[test]
fn held_mouse_button_release_follows_the_clone_that_holds_it() {
    let (mut rig, _engine) = three_devices(engine_with(&[(
        Button::Key(Key::F13),
        Action::Button {
            button: Button::Left,
        },
    )]));

    frame_id(&mut rig, 2, &[key(KeyCode::BTN_LEFT, 1)]);
    frame_id(&mut rig, 3, &[key(KeyCode::KEY_F13, 1)]);
    frame_id(&mut rig, 2, &[key(KeyCode::BTN_LEFT, 0)]);
    frame_id(&mut rig, 3, &[key(KeyCode::KEY_F13, 0)]);

    let left = KeyCode::BTN_LEFT.0;
    assert_eq!(flat(&rig.clone_frames(2)), [(left, 1), (left, 0)]);
    assert!(rig.clone_frames(1).is_empty());
    assert_nothing_down(&rig);
}

#[test]
fn forwarded_key_press_release_is_forwarded_after_pause() {
    let (mut rig, engine) =
        rig_with_engine(engine_with(&[(Button::Key(Key::Ctrl), Action::Disabled)]));
    rig.plug_key_node(1, Fake::default());
    rig.plug_key_node(2, Fake::default());
    rig.reconcile();

    frame_id(&mut rig, 1, &[key(KeyCode::KEY_LEFTCTRL, 1)]);
    let releases = engine
        .lock()
        .unwrap()
        .set_paused(true, Timestamp::from_micros(1));
    assert!(releases.is_empty());
    frame_id(&mut rig, 2, &[key(KeyCode::KEY_LEFTCTRL, 1)]);
    frame_id(&mut rig, 2, &[key(KeyCode::KEY_LEFTCTRL, 0)]);

    let ctrl = KeyCode::KEY_LEFTCTRL.0;
    assert_eq!(flat(&rig.clone_frames(2)), [(ctrl, 1), (ctrl, 0)]);
    assert!(rig.clone_frames(1).is_empty());
    assert_nothing_down(&rig);
}

#[test]
fn unplugging_the_last_mouse_falls_back_to_an_existing_mouse() {
    let (mut rig, _engine) = three_devices(engine_with(&[(
        Button::Key(Key::F13),
        Action::Button {
            button: Button::Left,
        },
    )]));

    frame_id(&mut rig, 2, &[key(KeyCode::BTN_RIGHT, 1)]);
    frame_id(&mut rig, 2, &[key(KeyCode::BTN_RIGHT, 0)]);
    let before = rig.clone_frames(2);
    rig.world
        .candidates
        .borrow_mut()
        .retain(|candidate| candidate.path != path(2));
    rig.reconcile();
    assert_eq!(rig.backend.devices.len(), 2);

    frame_id(&mut rig, 3, &[key(KeyCode::KEY_F13, 1)]);
    frame_id(&mut rig, 3, &[key(KeyCode::KEY_F13, 0)]);

    let left = KeyCode::BTN_LEFT.0;
    assert_eq!(flat(&rig.clone_frames(1)), [(left, 1), (left, 0)]);
    assert_eq!(rig.clone_frames(2), before);
    assert_nothing_down(&rig);
}

/// Back on mouse 1 is remapped to Left while mouse 2 clicks the real Left.
/// `steps` are (mouse, code, value); applications must see Left up exactly at the end.
fn left_from_two_mice(steps: &[(u64, KeyCode, i32)]) {
    let (mut rig, _engine) = three_devices(engine_with(&[(
        Button::Back,
        Action::Button {
            button: Button::Left,
        },
    )]));
    let left = KeyCode::BTN_LEFT.0;
    for (at, &(id, code, value)) in steps.iter().enumerate() {
        frame_id(&mut rig, id, &[key(code, value)]);
        let down = rig
            .backend
            .devices
            .iter()
            .any(|device| device.clone.down.contains(&left));
        assert_eq!(down, at + 1 < steps.len(), "after step {at} of {steps:?}");
    }
    assert_nothing_down(&rig);
}

#[test]
fn a_button_held_from_two_mice_is_released_on_both_in_any_order() {
    let back = KeyCode::BTN_SIDE;
    let left = KeyCode::BTN_LEFT;
    for (first, second) in [((1, back), (2, left)), ((2, left), (1, back))] {
        for (up_first, up_second) in [(first, second), (second, first)] {
            left_from_two_mice(&[
                (first.0, first.1, 1),
                (second.0, second.1, 1),
                (up_first.0, up_first.1, 0),
                (up_second.0, up_second.1, 0),
            ]);
        }
    }
}

#[test]
fn releasing_a_click_keeps_the_same_button_held_on_another_mouse() {
    let (mut rig, _engine) = three_devices(engine_with(&[]));
    frame_id(&mut rig, 1, &[key(KeyCode::BTN_LEFT, 1)]);
    frame_id(&mut rig, 2, &[key(KeyCode::BTN_LEFT, 1)]);
    frame_id(&mut rig, 1, &[key(KeyCode::BTN_LEFT, 0)]);
    let left = KeyCode::BTN_LEFT.0;
    assert_eq!(flat(&rig.clone_frames(2)), [(left, 1)]);
    frame_id(&mut rig, 2, &[key(KeyCode::BTN_LEFT, 0)]);
    assert_nothing_down(&rig);
}

#[test]
fn two_mice_on_one_output_button_share_one_press_and_release() {
    let middle = || Action::Button {
        button: Button::Middle,
    };
    let (mut rig, _engine) = three_devices(engine_with(&[
        (Button::Back, middle()),
        (Button::Forward, middle()),
    ]));
    frame_id(&mut rig, 1, &[key(KeyCode::BTN_SIDE, 1)]);
    frame_id(&mut rig, 2, &[key(KeyCode::BTN_EXTRA, 1)]);
    frame_id(&mut rig, 1, &[key(KeyCode::BTN_SIDE, 0)]);
    let code = KeyCode::BTN_MIDDLE.0;
    assert_eq!(flat(&rig.clone_frames(1)), [(code, 1)]);
    frame_id(&mut rig, 2, &[key(KeyCode::BTN_EXTRA, 0)]);
    assert_eq!(flat(&rig.clone_frames(1)), [(code, 1), (code, 0)]);
    assert_nothing_down(&rig);
}

/// Back is Left and Forward switches to a second layer, where Left is `left`.
fn layered(left: Action) -> (Rig, Arc<Mutex<Engine>>) {
    let mut config = Config::default();
    let layers = &mut config.profiles[0].layers;
    let button = Button::Left;
    layers[0]
        .bindings
        .insert(Button::Back, Action::Button { button });
    layers[0]
        .bindings
        .insert(Button::Forward, Action::LayerToggle { layer: 2 });
    layers.push(Layer {
        name: "Layer 2".into(),
        bindings: [(button, left)].into_iter().collect(),
    });
    config.validate().unwrap();
    three_devices(Engine::new(config))
}

fn tap(rig: &mut Rig, id: u64, code: KeyCode) {
    frame_id(rig, id, &[key(code, 1)]);
    frame_id(rig, id, &[key(code, 0)]);
}

#[test]
fn a_finished_overlap_does_not_misroute_a_later_macro_click() {
    let (mut rig, engine) = layered(Action::Sequence {
        steps: vec![
            SequenceStep::Delay { ms: 20 },
            SequenceStep::Click {
                button: Button::Left,
            },
        ],
        playback: Playback::Once,
        times: 1,
        gap_ms: 0,
    });
    frame_id(&mut rig, 1, &[key(KeyCode::BTN_SIDE, 1)]);
    frame_id(&mut rig, 1, &[key(KeyCode::BTN_LEFT, 1)]);
    frame_id(&mut rig, 1, &[key(KeyCode::BTN_SIDE, 0)]);
    frame_id(&mut rig, 1, &[key(KeyCode::BTN_LEFT, 0)]);
    tap(&mut rig, 1, KeyCode::BTN_EXTRA);
    assert_nothing_down(&rig);

    let before = rig.clone_frames(1);

    // The macro clicks while mouse 2 still holds its trigger.
    frame_id(&mut rig, 2, &[key(KeyCode::BTN_LEFT, 1)]);
    let due = engine.lock().unwrap().next_deadline().unwrap();
    let click = engine.lock().unwrap().tick(due);
    rig.backend.queue_outputs(click);
    rig.backend.drain_queue();
    let left = KeyCode::BTN_LEFT.0;
    assert_eq!(flat(&rig.clone_frames(2)), [(left, 1), (left, 0)]);
    assert_eq!(rig.clone_frames(1), before);
    frame_id(&mut rig, 2, &[key(KeyCode::BTN_LEFT, 0)]);
    assert_nothing_down(&rig);
}

#[test]
fn a_consumed_press_does_not_keep_the_button_of_its_clone_down() {
    let (mut rig, _engine) = layered(Action::Keys {
        keys: vec![Key::A],
        mode: KeyMode::Hold,
    });
    frame_id(&mut rig, 1, &[key(KeyCode::BTN_SIDE, 1)]);
    tap(&mut rig, 2, KeyCode::BTN_LEFT);
    tap(&mut rig, 1, KeyCode::BTN_EXTRA);
    frame_id(&mut rig, 2, &[key(KeyCode::BTN_LEFT, 1)]);
    frame_id(&mut rig, 1, &[key(KeyCode::BTN_SIDE, 0)]);
    frame_id(&mut rig, 2, &[key(KeyCode::BTN_LEFT, 0)]);
    assert_nothing_down(&rig);
}

#[test]
fn a_drag_on_one_mouse_survives_the_same_button_on_another() {
    let (mut rig, _engine) = three_devices(engine_with(&[(
        Button::Back,
        Action::Button {
            button: Button::Left,
        },
    )]));
    frame_id(&mut rig, 1, &[key(KeyCode::BTN_LEFT, 1)]);
    frame_id(&mut rig, 2, &[key(KeyCode::BTN_SIDE, 1)]);
    tap(&mut rig, 2, KeyCode::BTN_LEFT);
    frame_id(&mut rig, 2, &[key(KeyCode::BTN_SIDE, 0)]);
    assert_eq!(flat(&rig.clone_frames(1)), [(KeyCode::BTN_LEFT.0, 1)]);
    frame_id(&mut rig, 1, &[key(KeyCode::BTN_LEFT, 0)]);
    assert_nothing_down(&rig);
}

#[test]
fn a_passed_key_press_passes_its_release_even_if_it_is_consumed() {
    let mut rig = Rig::new();
    {
        let mut state = rig.state.lock().unwrap();
        state.wants_keys = true;
        state.on_input = Box::new(|event| match event {
            McInput::ButtonUp(_) => (Disposition::Consume, Vec::new()),
            _ => (Disposition::Pass, Vec::new()),
        });
    }
    rig.plug_key_node(1, Fake::default());
    rig.reconcile();
    tap(&mut rig, 1, KeyCode::KEY_F13);
    let f13 = KeyCode::KEY_F13.0;
    assert_eq!(flat(&rig.clone_frames(1)), [(f13, 1), (f13, 0)]);
    assert_nothing_down(&rig);
}
