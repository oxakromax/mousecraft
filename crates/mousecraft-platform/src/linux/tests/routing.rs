//! Output routing between several mice and a key node, with the real engine.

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
