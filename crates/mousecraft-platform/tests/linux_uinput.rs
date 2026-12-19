//! Integration test against a fake uinput mouse. Ignored by default because it needs
//! permission to read `/dev/input/event*` nodes created by uinput (the udev rule in
//! `packaging/linux/70-mousecraft.rules` grants that through `uaccess`).

#![cfg(target_os = "linux")]

use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use evdev::uinput::VirtualDevice;
use evdev::{AttributeSet, Device, EventType, InputEvent, KeyCode, PropType, RelativeAxisCode};
use mousecraft_core::{
    AppInfo, Button, Disposition, InputEvent as McInputEvent, OutputEvent, Timestamp, WheelAxis,
};
use mousecraft_platform::{Control, DeviceDescriptor, Hooks};

const FAKE_NAME: &str = "mctest fake mouse";

struct FakeHooks {
    seen: Arc<Mutex<Vec<McInputEvent>>>,
}

impl Hooks for FakeHooks {
    fn on_input(
        &mut self,
        event: McInputEvent,
        _now: Timestamp,
    ) -> (Disposition, Vec<OutputEvent>) {
        self.seen.lock().unwrap().push(event);
        match event {
            McInputEvent::ButtonDown(Button::Back) => (
                Disposition::Consume,
                vec![OutputEvent::Wheel {
                    axis: WheelAxis::Vertical,
                    delta: 120,
                }],
            ),
            McInputEvent::ButtonUp(Button::Back) => (Disposition::Consume, Vec::new()),
            _ => (Disposition::Pass, Vec::new()),
        }
    }

    fn on_tick(&mut self, _now: Timestamp) -> Vec<OutputEvent> {
        Vec::new()
    }

    fn next_deadline(&self) -> Option<Timestamp> {
        None
    }

    fn on_active_app(&mut self, _app: AppInfo, _now: Timestamp) -> Vec<OutputEvent> {
        Vec::new()
    }

    fn wants_device(&self, device: &DeviceDescriptor) -> bool {
        device.name == FAKE_NAME
    }

    fn wants_keys(&self) -> bool {
        false
    }

    fn stop_macros(&mut self, _now: Timestamp) -> Vec<OutputEvent> {
        Vec::new()
    }
}

fn find_event_node(name: &str) -> Option<PathBuf> {
    for entry in std::fs::read_dir("/sys/class/input").ok()? {
        let entry = entry.ok()?;
        let file_name = entry.file_name();
        let file_name = file_name.to_str()?;
        if !file_name.starts_with("event") {
            continue;
        }
        let name_path = entry.path().join("device/name");
        let Ok(found) = std::fs::read_to_string(name_path) else {
            continue;
        };
        if found.trim() == name {
            return Some(PathBuf::from("/dev/input").join(file_name));
        }
    }
    None
}

fn udev_says_mouse(path: &Path) -> bool {
    let Ok(metadata) = std::fs::metadata(path) else {
        return false;
    };
    let rdev = metadata.rdev();
    let path = format!(
        "/run/udev/data/c{}:{}",
        rustix::fs::major(rdev),
        rustix::fs::minor(rdev)
    );
    std::fs::read_to_string(path)
        .map(|text| text.lines().any(|line| line == "E:ID_INPUT_MOUSE=1"))
        .unwrap_or(false)
}

fn wait_for<T>(timeout: Duration, mut check: impl FnMut() -> Option<T>) -> Option<T> {
    let start = Instant::now();
    loop {
        if let Some(value) = check() {
            return Some(value);
        }
        if start.elapsed() >= timeout {
            return None;
        }
        thread::sleep(Duration::from_millis(20));
    }
}

#[test]
#[ignore = "needs a fake uinput device and udev uaccess permissions on its /dev/input nodes"]
fn fake_uinput_device_passes_motion_and_injects_hook_output() {
    // Keep the test from loading a KWin script into the developer's live KDE session.
    // SAFETY: this integration test binary contains a single test and this runs before
    // any thread is spawned.
    unsafe {
        std::env::set_var("MOUSECRAFT_DISABLE_APP_DETECTION", "1");
        // The fake mouse lives under /sys/devices/virtual, which is skipped otherwise.
        std::env::set_var("MOUSECRAFT_ALLOW_VIRTUAL", "1");
    }

    let mut keys = AttributeSet::<KeyCode>::new();
    for key in [
        KeyCode::BTN_LEFT,
        KeyCode::BTN_RIGHT,
        KeyCode::BTN_MIDDLE,
        KeyCode::BTN_SIDE,
        KeyCode::BTN_EXTRA,
        KeyCode(0x118),
    ] {
        keys.insert(key);
    }
    let mut axes = AttributeSet::<RelativeAxisCode>::new();
    for axis in [
        RelativeAxisCode::REL_X,
        RelativeAxisCode::REL_Y,
        RelativeAxisCode::REL_WHEEL,
        RelativeAxisCode::REL_WHEEL_HI_RES,
    ] {
        axes.insert(axis);
    }
    let mut fake = VirtualDevice::builder()
        .expect("open /dev/uinput")
        .name(FAKE_NAME)
        .with_keys(&keys)
        .expect("set keys")
        .with_relative_axes(&axes)
        .expect("set axes")
        .with_properties(&AttributeSet::from_iter([PropType::POINTING_STICK]))
        .expect("set properties")
        .build()
        .expect("create fake mouse");

    assert!(
        wait_for(Duration::from_secs(3), || {
            let path = find_event_node(FAKE_NAME)?;
            udev_says_mouse(&path).then_some(())
        })
        .is_some(),
        "fake uinput mouse did not appear and get ID_INPUT_MOUSE=1 from udev"
    );

    let seen = Arc::new(Mutex::new(Vec::new()));
    let hooks: Arc<Mutex<dyn Hooks>> = Arc::new(Mutex::new(FakeHooks { seen: seen.clone() }));
    let slot: Arc<Mutex<Option<Arc<dyn Control>>>> = Arc::new(Mutex::new(None));
    let slot_for_ready = slot.clone();
    let handle = thread::spawn(move || {
        mousecraft_platform::run(
            hooks,
            Box::new(move |control| {
                *slot_for_ready.lock().unwrap() = Some(control);
            }),
        )
    });

    let control = wait_for(Duration::from_secs(3), || slot.lock().unwrap().clone())
        .expect("backend did not become ready");

    // A "permission denied" warning may show up briefly: udev publishes the device before it
    // applies the uaccess ACL, and the backend retries when the ACL arrives.
    let grabbed = wait_for(Duration::from_secs(5), || {
        control
            .status()
            .grabbed_devices
            .iter()
            .any(|name| name == FAKE_NAME)
            .then_some(())
    });
    assert!(
        grabbed.is_some(),
        "backend did not grab the fake mouse (udev uaccess rule not installed?); warnings: {:?}",
        control.status().warnings
    );
    assert!(
        wait_for(Duration::from_secs(1), || {
            let warnings = control.status().warnings;
            let denied = warnings.iter().any(|w| w.contains("permission denied"));
            (!denied).then_some(())
        })
        .is_some(),
        "the permission warning outlived the grab: {:?}",
        control.status().warnings
    );

    let clone_path = wait_for(Duration::from_secs(3), || {
        find_event_node(&format!("mousecraft: {FAKE_NAME}"))
    })
    .expect("backend did not create the mousecraft clone device");

    // udev adds the uaccess ACL a moment after the node appears.
    let mut clone_dev = wait_for(Duration::from_secs(3), || {
        match Device::open(&clone_path) {
            Ok(device) => Some(device),
            Err(e) if e.kind() == io::ErrorKind::PermissionDenied => None,
            Err(e) => panic!("cannot open clone {}: {e}", clone_path.display()),
        }
    })
    .unwrap_or_else(|| {
        panic!(
            "permission denied opening clone {}; install packaging/linux/70-mousecraft.rules and reload udev",
            clone_path.display()
        )
    });
    assert!(
        clone_dev.properties().contains(PropType::POINTING_STICK),
        "clone lost the source's input properties"
    );
    clone_dev
        .set_nonblocking(true)
        .expect("set clone nonblocking");

    let rel =
        |code: RelativeAxisCode, value: i32| InputEvent::new(EventType::RELATIVE.0, code.0, value);
    let key = |code: KeyCode, value: i32| InputEvent::new(EventType::KEY.0, code.0, value);

    fake.emit(&[rel(RelativeAxisCode::REL_X, 5)])
        .expect("emit motion");
    fake.emit(&[key(KeyCode::BTN_SIDE, 1)])
        .expect("emit BTN_SIDE down");
    fake.emit(&[key(KeyCode::BTN_SIDE, 0)])
        .expect("emit BTN_SIDE up");
    fake.emit(&[rel(RelativeAxisCode::REL_Y, -3)])
        .expect("emit motion");
    fake.emit(&[
        rel(RelativeAxisCode::REL_WHEEL_HI_RES, 120),
        rel(RelativeAxisCode::REL_WHEEL, 1),
    ])
    .expect("emit physical wheel frame");

    // The first Extra button, which no hook binds: it comes out as it went in.
    fake.emit(&[key(KeyCode(0x118), 1)])
        .expect("emit Extra4 down");
    fake.emit(&[key(KeyCode(0x118), 0)])
        .expect("emit Extra4 up");

    let mut received: Vec<InputEvent> = Vec::new();
    let completed = wait_for(Duration::from_secs(3), || {
        match clone_dev.fetch_events() {
            Ok(events) => received.extend(events),
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
            Err(e) => panic!("reading clone failed: {e}"),
        }
        (split_frames(&received).len() >= 6).then_some(())
    });
    assert!(
        completed.is_some(),
        "clone did not receive all expected frames; got: {received:?}"
    );
    thread::sleep(Duration::from_millis(50));
    match clone_dev.fetch_events() {
        Ok(events) => received.extend(events),
        Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
        Err(e) => panic!("reading clone failed: {e}"),
    }

    let frames: Vec<Vec<(u16, u16, i32)>> = split_frames(&received)
        .into_iter()
        .map(|frame| {
            frame
                .into_iter()
                .map(|event| (event.event_type().0, event.code(), event.value()))
                .collect()
        })
        .collect();
    let rel = |code: RelativeAxisCode, value: i32| (EventType::RELATIVE.0, code.0, value);
    let syn = (EventType::SYNCHRONIZATION.0, 0, 0);
    let expected = vec![
        vec![rel(RelativeAxisCode::REL_X, 5), syn],
        vec![
            rel(RelativeAxisCode::REL_WHEEL_HI_RES, 120),
            rel(RelativeAxisCode::REL_WHEEL, 1),
            syn,
        ],
        vec![rel(RelativeAxisCode::REL_Y, -3), syn],
        vec![
            rel(RelativeAxisCode::REL_WHEEL_HI_RES, 120),
            rel(RelativeAxisCode::REL_WHEEL, 1),
            syn,
        ],
        vec![(EventType::KEY.0, 0x118, 1), syn],
        vec![(EventType::KEY.0, 0x118, 0), syn],
    ];
    assert_eq!(frames, expected, "unexpected clone frames");

    let seen = seen.lock().unwrap().clone();
    assert!(
        seen.contains(&McInputEvent::ButtonDown(Button::Back)),
        "hook did not see BTN_SIDE down: {seen:?}"
    );
    assert!(
        seen.contains(&McInputEvent::ButtonUp(Button::Back)),
        "hook did not see BTN_SIDE up: {seen:?}"
    );

    assert!(
        seen.contains(&McInputEvent::ButtonDown(Button::Extra4)),
        "hook did not see Extra4 down: {seen:?}"
    );

    control.shutdown();
    let result = handle.join().expect("backend thread panicked");
    result.expect("backend returned an error");
    drop(fake);
}

fn split_frames(events: &[InputEvent]) -> Vec<Vec<InputEvent>> {
    let mut frames = Vec::new();
    let mut current = Vec::new();
    for event in events {
        current.push(*event);
        if event.event_type() == EventType::SYNCHRONIZATION
            && event.code() == evdev::SynchronizationCode::SYN_REPORT.0
        {
            frames.push(std::mem::take(&mut current));
        }
    }
    frames
}
