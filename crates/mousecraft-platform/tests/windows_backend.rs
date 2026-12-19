//! Drives the real backend (hook, SendInput, timer) with fake `Hooks`. It injects
//! mouse input into the desktop session, so it is ignored by default; CI runs it.
//!
//! ```text
//! cargo test -p mousecraft-platform --test windows_backend -- --ignored
//! ```
#![cfg(windows)]

use std::ptr::{null, null_mut};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread::{self, ThreadId};
use std::time::{Duration, Instant};

use mousecraft_core::{
    AppInfo, Button, Disposition, InputEvent, Key, OutputEvent, Timestamp, WheelAxis,
};
use mousecraft_platform::windows::MOUSECRAFT_SIGNATURE;
use mousecraft_platform::{Control, DeviceDescriptor, Hooks, run};
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Accessibility::NotifyWinEvent;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

const TICK_US: u64 = 1_000_000 / 240;
/// A scroll that makes `Fake` take longer than the hook timeout.
const STALL_WHEEL: i32 = 1111;

#[derive(Default)]
struct Fake {
    inputs: Vec<InputEvent>,
    input_thread: Option<ThreadId>,
    next: Option<Timestamp>,
    ticks: Vec<(Timestamp, ThreadId)>,
    titles: Vec<String>,
    /// Take longer than the hook timeout over the next press.
    stall_press: bool,
    /// Whether the backend should keep the keyboard hook installed.
    want_keys: bool,
    stop_macros_calls: usize,
}

impl Hooks for Fake {
    fn on_input(&mut self, event: InputEvent, now: Timestamp) -> (Disposition, Vec<OutputEvent>) {
        self.inputs.push(event);
        self.input_thread = Some(thread::current().id());
        let mut output = Vec::new();
        if matches!(event, InputEvent::ButtonDown(_)) && std::mem::take(&mut self.stall_press) {
            thread::sleep(Duration::from_millis(400));
        }
        match event {
            InputEvent::ButtonDown(Button::Back) => {
                // Must not come back through `on_input`.
                output.push(OutputEvent::Wheel {
                    axis: WheelAxis::Vertical,
                    delta: 7,
                });
            }
            InputEvent::ButtonDown(Button::Forward) => self.next = Some(now),
            InputEvent::ButtonUp(Button::Forward) => self.next = None,
            InputEvent::Wheel {
                delta: STALL_WHEEL, ..
            } => {
                thread::sleep(Duration::from_millis(400));
            }
            _ => {}
        }
        // Middle and F14 are left to the applications; F13 is a bound trigger.
        let disposition = match event {
            InputEvent::ButtonDown(Button::Middle)
            | InputEvent::ButtonUp(Button::Middle)
            | InputEvent::ButtonDown(Button::Key(Key::F14))
            | InputEvent::ButtonUp(Button::Key(Key::F14)) => Disposition::Pass,
            _ => Disposition::Consume,
        };
        (disposition, output)
    }

    fn on_tick(&mut self, now: Timestamp) -> Vec<OutputEvent> {
        self.ticks.push((now, thread::current().id()));
        self.next = self.next.map(|next| next.plus_micros(TICK_US).max(now));
        Vec::new()
    }

    fn next_deadline(&self) -> Option<Timestamp> {
        self.next
    }

    fn on_active_app(&mut self, app: AppInfo, _: Timestamp) -> Vec<OutputEvent> {
        self.titles.extend(app.title);
        Vec::new()
    }

    fn wants_device(&self, _: &DeviceDescriptor) -> bool {
        true
    }

    fn wants_keys(&self) -> bool {
        self.want_keys
    }

    fn stop_macros(&mut self, _now: Timestamp) -> Vec<OutputEvent> {
        self.stop_macros_calls += 1;
        vec![OutputEvent::Button {
            button: Button::Left,
            pressed: false,
        }]
    }
}

type Log = Mutex<Vec<(u32, i16, bool)>>;

/// What a hook placed in front of the backend sees: (message, high word, ours).
static SEEN: Log = Mutex::new(Vec::new());
/// The same for a hook behind the backend: only what the backend let through.
static PASSED: Log = Mutex::new(Vec::new());

unsafe fn record(log: &Log, code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    unsafe {
        if code == HC_ACTION as i32 && wparam as u32 != WM_MOUSEMOVE {
            let data = &*(lparam as *const MSLLHOOKSTRUCT);
            log.lock().unwrap().push((
                wparam as u32,
                (data.mouseData >> 16) as i16,
                data.dwExtraInfo == MOUSECRAFT_SIGNATURE,
            ));
        }
        CallNextHookEx(null_mut(), code, wparam, lparam)
    }
}

unsafe extern "system" fn observe_front(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    unsafe { record(&SEEN, code, wparam, lparam) }
}

unsafe extern "system" fn observe_behind(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    unsafe { record(&PASSED, code, wparam, lparam) }
}

/// Hooks run newest first: one installed before the backend runs after it.
fn start_observer(procedure: HOOKPROC) {
    let (ready, installed) = mpsc::channel();
    thread::spawn(move || unsafe {
        let hook = SetWindowsHookExW(WH_MOUSE_LL, procedure, GetModuleHandleW(null()), 0);
        ready.send(!hook.is_null()).unwrap();
        let mut message = MSG::default();
        while GetMessageW(&mut message, null_mut(), 0, 0) > 0 {}
    });
    assert!(
        installed.recv().unwrap(),
        "cannot install the observer hook"
    );
}

type KeyLog = Mutex<Vec<(u32, u32)>>;

/// What a keyboard hook behind the backend sees: (message, virtual key).
static PASSED_KEYS: KeyLog = Mutex::new(Vec::new());

unsafe extern "system" fn observe_keys_behind(
    code: i32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    unsafe {
        if code == HC_ACTION as i32 {
            // SAFETY: for HC_ACTION, `lparam` points to a KBDLLHOOKSTRUCT.
            let data = &*(lparam as *const KBDLLHOOKSTRUCT);
            PASSED_KEYS
                .lock()
                .unwrap()
                .push((wparam as u32, data.vkCode));
        }
        CallNextHookEx(null_mut(), code, wparam, lparam)
    }
}

fn start_keyboard_observer(procedure: HOOKPROC) {
    let (ready, installed) = mpsc::channel();
    thread::spawn(move || unsafe {
        let hook = SetWindowsHookExW(WH_KEYBOARD_LL, procedure, GetModuleHandleW(null()), 0);
        ready.send(!hook.is_null()).unwrap();
        let mut message = MSG::default();
        while GetMessageW(&mut message, null_mut(), 0, 0) > 0 {}
    });
    assert!(
        installed.recv().unwrap(),
        "cannot install the observer keyboard hook"
    );
}

fn passed_keys(vk: VIRTUAL_KEY) -> Vec<u32> {
    PASSED_KEYS
        .lock()
        .unwrap()
        .iter()
        .filter(|(_, key)| *key == u32::from(vk))
        .map(|(message, _)| *message)
        .collect()
}

fn send_key(vk: VIRTUAL_KEY, scan: u16, up: bool) {
    let flags = if up { KEYEVENTF_KEYUP } else { 0 };
    let input = INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: vk,
                wScan: scan,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    };
    let sent = unsafe { SendInput(1, &input, size_of::<INPUT>() as i32) };
    assert_eq!(sent, 1, "{}", std::io::Error::last_os_error());
}

/// Events from somebody else that reached the applications.
fn passed() -> Vec<(u32, i16)> {
    let log = PASSED.lock().unwrap();
    log.iter().filter(|e| !e.2).map(|e| (e.0, e.1)).collect()
}

/// Events the backend injected, as seen in front of it.
fn own() -> Vec<(u32, i16)> {
    let log = SEEN.lock().unwrap();
    log.iter().filter(|e| e.2).map(|e| (e.0, e.1)).collect()
}

fn xbutton(down: bool, which: u16) {
    let flags = if down {
        MOUSEEVENTF_XDOWN
    } else {
        MOUSEEVENTF_XUP
    };
    send(flags, i32::from(which));
}

fn expect_inputs(fake: &Mutex<Fake>, expected: &[InputEvent]) {
    wait_for("inputs", || {
        fake.lock().unwrap().inputs.len() >= expected.len()
    });
    // Anything extra would arrive by now.
    thread::sleep(Duration::from_millis(50));
    assert_eq!(std::mem::take(&mut fake.lock().unwrap().inputs), expected);
}

fn session_window() -> HWND {
    let class: Vec<u16> = "mousecraft-session\0".encode_utf16().collect();
    let window = unsafe { FindWindowExW(HWND_MESSAGE, null_mut(), class.as_ptr(), null()) };
    assert!(!window.is_null(), "no session window");
    window
}

/// The buttons the applications did not see go down, in the awkward cases.
fn consumed_buttons(fake: &Mutex<Fake>) {
    let down = InputEvent::ButtonDown(Button::Back);
    let up = InputEvent::ButtonUp(Button::Back);
    PASSED.lock().unwrap().clear();

    // Comparisons wait for the whole sequence: if the runner pauses long enough to
    // count as a stall, the forced release takes the place of the physical one.

    // While another thread holds `Hooks`, releases are fed later; consumed ones
    // stay hidden and anything else passes.
    xbutton(true, XBUTTON1);
    wait_for("press", || !fake.lock().unwrap().inputs.is_empty());
    {
        let _busy = fake.lock().unwrap();
        xbutton(false, XBUTTON1);
        send(MOUSEEVENTF_WHEEL, 11);
    }
    expect_inputs(fake, &[down, up]);
    assert_eq!(passed(), [(WM_MOUSEWHEEL, 11)]);

    // A second press means the release was lost.
    xbutton(true, XBUTTON1);
    xbutton(true, XBUTTON1);
    xbutton(false, XBUTTON1);
    expect_inputs(fake, &[down, up, down, up]);

    // Lock screen, then secure desktop: released for the engine, and the late Up
    // stays hidden.
    let lock = || unsafe {
        let lock = WTS_SESSION_LOCK as usize;
        SendMessageW(session_window(), WM_WTSSESSION_CHANGE, lock, 0);
    };
    let desktop_switch = || unsafe {
        let event = EVENT_SYSTEM_DESKTOPSWITCH;
        NotifyWinEvent(event, session_window(), OBJID_WINDOW, 0);
    };
    let take_input_away: [&dyn Fn(); 2] = [&lock, &desktop_switch];
    for take_away in take_input_away {
        PASSED.lock().unwrap().clear();
        SEEN.lock().unwrap().clear();
        xbutton(true, XBUTTON1);
        wait_for("press", || !fake.lock().unwrap().inputs.is_empty());
        let calls = fake.lock().unwrap().stop_macros_calls;
        take_away();
        wait_for("stop_macros call", || {
            fake.lock().unwrap().stop_macros_calls == calls + 1
        });
        expect_inputs(fake, &[down, up]);
        wait_for("stop_macros release", || own().contains(&(WM_LBUTTONUP, 0)));
        xbutton(false, XBUTTON1);
        expect_inputs(fake, &[]);
        assert_eq!(passed(), []);
    }

    // Lock busy when input is taken away: stop_macros and the releases wait for
    // the event loop to pick them up.
    PASSED.lock().unwrap().clear();
    SEEN.lock().unwrap().clear();
    xbutton(true, XBUTTON1);
    wait_for("press", || !fake.lock().unwrap().inputs.is_empty());
    let calls = fake.lock().unwrap().stop_macros_calls;
    {
        let _busy = fake.lock().unwrap();
        lock();
    }
    wait_for("deferred stop_macros call", || {
        fake.lock().unwrap().stop_macros_calls == calls + 1
    });
    wait_for("deferred stop_macros release", || {
        own().contains(&(WM_LBUTTONUP, 0))
    });
    expect_inputs(fake, &[down, up]);
    xbutton(false, XBUTTON1);
    thread::sleep(Duration::from_millis(30));
    assert_eq!(std::mem::take(&mut fake.lock().unwrap().inputs), []);

    // A stalled hook thread: the hook is reinstalled and buttons are released.
    let wheel = |delta| InputEvent::Wheel {
        axis: WheelAxis::Vertical,
        delta,
    };
    xbutton(true, XBUTTON1);
    send(MOUSEEVENTF_WHEEL, STALL_WHEEL);
    expect_inputs(fake, &[down, wheel(STALL_WHEEL), up]);
    xbutton(false, XBUTTON1);
    send(MOUSEEVENTF_WHEEL, 12);
    expect_inputs(fake, &[wheel(12)]);

    // A press that timed out may have gone on to the system (which need not call
    // the other hooks then): if the system holds it, its release must pass.
    fake.lock().unwrap().stall_press = true;
    xbutton(true, XBUTTON1);
    expect_inputs(fake, &[down, up]);
    let system_holds = || unsafe { GetAsyncKeyState(i32::from(VK_XBUTTON1)) } < 0;
    let held = system_holds();
    println!("timed out press: system holds the button: {held}");
    PASSED.lock().unwrap().clear();
    xbutton(false, XBUTTON1);
    expect_inputs(fake, &[]);
    let expected: &[(u32, i16)] = if held { &[(WM_XBUTTONUP, 1)] } else { &[] };
    assert_eq!(passed(), expected);
    assert!(!system_holds(), "the button stayed down");
}

/// Swaps left and right while it lives.
struct Swapped;

impl Swapped {
    fn new() -> Self {
        unsafe { SwapMouseButton(1) };
        Self
    }
}

impl Drop for Swapped {
    fn drop(&mut self) {
        unsafe { SwapMouseButton(0) };
    }
}

/// What the hook and `GetAsyncKeyState` report with swapped buttons, which the
/// backend relies on: the hook the swapped button, the state the physical one.
fn swapped_buttons() {
    let observe = |down, up, message| {
        PASSED.lock().unwrap().clear();
        send(down, 0);
        wait_for("swapped press", || !passed().is_empty());
        thread::sleep(Duration::from_millis(50));
        let held = |vk: VIRTUAL_KEY| unsafe { GetAsyncKeyState(i32::from(vk)) } < 0;
        let observed = (passed(), held(VK_LBUTTON), held(VK_RBUTTON));
        send(up, 0);
        println!("swapped, injected {message}: {observed:?}");
        observed
    };
    let _swapped = Swapped::new();
    let left = observe(MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, WM_LBUTTONDOWN);
    let right = observe(MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP, WM_RBUTTONDOWN);
    assert_eq!(left, (vec![(WM_RBUTTONDOWN, 0)], true, false));
    assert_eq!(right, (vec![(WM_LBUTTONDOWN, 0)], false, true));
}

/// Title changes of the foreground window reach `Hooks`. Skipped when the session
/// does not let this process take the foreground.
fn title_changes(fake: &Mutex<Fake>) {
    let (ready, created) = mpsc::channel();
    thread::spawn(move || unsafe {
        // A plain top-level window: a STATIC control reports its text as the name of
        // its client object, not of the window.
        let class: Vec<u16> = "mousecraft-title-test\0".encode_utf16().collect();
        RegisterClassExW(&WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(DefWindowProcW),
            hInstance: GetModuleHandleW(null()),
            lpszClassName: class.as_ptr(),
            ..Default::default()
        });
        let title: Vec<u16> = "mousecraft-title-1\0".encode_utf16().collect();
        let window = CreateWindowExW(
            0,
            class.as_ptr(),
            title.as_ptr(),
            WS_OVERLAPPEDWINDOW | WS_VISIBLE,
            0,
            0,
            200,
            200,
            null_mut(),
            null_mut(),
            GetModuleHandleW(null()),
            null(),
        );
        SetForegroundWindow(window);
        ready.send(window as usize).unwrap();
        let mut message = MSG::default();
        while GetMessageW(&mut message, null_mut(), 0, 0) > 0 {
            DispatchMessageW(&message);
        }
    });
    let window = created.recv().unwrap() as HWND;
    thread::sleep(Duration::from_millis(300));
    if window.is_null() || unsafe { GetForegroundWindow() } != window {
        println!("title changes: SKIPPED, cannot take the foreground");
        return;
    }
    let reported = |title: &str| fake.lock().unwrap().titles.iter().any(|t| t == title);
    wait_for("first title", || reported("mousecraft-title-1"));
    let second: Vec<u16> = "mousecraft-title-2\0".encode_utf16().collect();
    unsafe { SetWindowTextW(window, second.as_ptr()) };
    wait_for("changed title", || reported("mousecraft-title-2"));
    println!("title changes: verified");
}

/// Input from "somebody else": injected, but without our signature.
fn send(flags: MOUSE_EVENT_FLAGS, data: i32) {
    let input = INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                mouseData: data as u32,
                dwFlags: flags,
                ..Default::default()
            },
        },
    };
    let sent = unsafe { SendInput(1, &input, size_of::<INPUT>() as i32) };
    assert_eq!(sent, 1, "{}", std::io::Error::last_os_error());
}

fn wait_for(what: &str, mut done: impl FnMut() -> bool) {
    let start = Instant::now();
    while !done() {
        assert!(
            start.elapsed() < Duration::from_secs(20),
            "timed out: {what}; observer saw {:?}",
            SEEN.lock().unwrap()
        );
        thread::sleep(Duration::from_millis(5));
    }
}

/// The keyboard hook follows `wants_keys`: bound F13 is consumed (repeats too),
/// unbound F14 passes, and removing the hook lets F13 pass. Every wait is bounded.
fn keyboard_hook(fake: &Mutex<Fake>, control: &Arc<dyn Control>) {
    fake.lock().unwrap().want_keys = true;
    control.refresh_devices();
    let mut installed = false;
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(10) {
        fake.lock().unwrap().inputs.clear();
        send_key(VK_F13, 0x64, false);
        send_key(VK_F13, 0x64, true);
        thread::sleep(Duration::from_millis(30));
        if fake.lock().unwrap().inputs.len() >= 2 {
            installed = true;
            break;
        }
    }
    assert!(installed, "the keyboard hook did not install");

    fake.lock().unwrap().inputs.clear();
    PASSED_KEYS.lock().unwrap().clear();
    send_key(VK_F13, 0x64, false);
    send_key(VK_F13, 0x64, false);
    send_key(VK_F13, 0x64, true);
    wait_for("F13 inputs", || fake.lock().unwrap().inputs.len() >= 2);
    thread::sleep(Duration::from_millis(50));
    assert_eq!(
        std::mem::take(&mut fake.lock().unwrap().inputs),
        [
            InputEvent::ButtonDown(Button::Key(Key::F13)),
            InputEvent::ButtonUp(Button::Key(Key::F13)),
        ]
    );
    assert_eq!(
        passed_keys(VK_F13),
        [],
        "consumed F13 reached the application"
    );

    fake.lock().unwrap().inputs.clear();
    PASSED_KEYS.lock().unwrap().clear();
    send_key(VK_F14, 0x65, false);
    send_key(VK_F14, 0x65, true);
    wait_for("F14 inputs", || fake.lock().unwrap().inputs.len() >= 2);
    wait_for("F14 passed", || passed_keys(VK_F14).len() >= 2);
    assert_eq!(
        std::mem::take(&mut fake.lock().unwrap().inputs),
        [
            InputEvent::ButtonDown(Button::Key(Key::F14)),
            InputEvent::ButtonUp(Button::Key(Key::F14)),
        ]
    );
    assert_eq!(passed_keys(VK_F14), [WM_KEYDOWN, WM_KEYUP]);

    fake.lock().unwrap().want_keys = false;
    control.refresh_devices();
    let mut removed = false;
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(10) {
        PASSED_KEYS.lock().unwrap().clear();
        send_key(VK_F13, 0x64, false);
        send_key(VK_F13, 0x64, true);
        thread::sleep(Duration::from_millis(30));
        if passed_keys(VK_F13).len() >= 2 {
            removed = true;
            break;
        }
    }
    assert!(removed, "the keyboard hook was not removed");

    fake.lock().unwrap().inputs.clear();
    PASSED_KEYS.lock().unwrap().clear();
    send_key(VK_F13, 0x64, false);
    send_key(VK_F13, 0x64, true);
    wait_for("F13 passed after removal", || {
        passed_keys(VK_F13).len() >= 2
    });
    thread::sleep(Duration::from_millis(50));
    assert_eq!(
        fake.lock().unwrap().inputs,
        [],
        "F13 still reached the hooks after removal"
    );
    assert_eq!(passed_keys(VK_F13), [WM_KEYDOWN, WM_KEYUP]);
}

#[test]
#[ignore = "injects input into the desktop session"]
fn hook_inject_timer_and_shutdown() {
    let fake = Arc::new(Mutex::new(Fake::default()));
    let (ready, control) = mpsc::channel::<Arc<dyn Control>>();
    let hooks: Arc<Mutex<dyn Hooks>> = fake.clone();
    start_observer(Some(observe_behind));
    start_keyboard_observer(Some(observe_keys_behind));
    swapped_buttons();
    let backend =
        thread::spawn(move || run(hooks, Box::new(move |control| ready.send(control).unwrap())));
    let control = control.recv_timeout(Duration::from_secs(20)).unwrap();
    assert!(control.status().app_detection);
    // The hook is installed after `on_ready`, and Windows may skip it while the
    // process is still cold: probe until it answers, then start from a clean slate.
    wait_for("the hook to answer", || {
        send(MOUSEEVENTF_WHEEL, 1);
        thread::sleep(Duration::from_millis(50));
        !fake.lock().unwrap().inputs.is_empty()
    });
    thread::sleep(Duration::from_millis(200));
    fake.lock().unwrap().inputs.clear();
    // Installed last, so it runs first and sees what the backend consumes.
    start_observer(Some(observe_front));
    PASSED.lock().unwrap().clear();

    send(MOUSEEVENTF_XDOWN, i32::from(XBUTTON1));
    send(MOUSEEVENTF_XUP, i32::from(XBUTTON1));
    send(MOUSEEVENTF_WHEEL, -40);
    send(MOUSEEVENTF_HWHEEL, 30);
    send(MOUSEEVENTF_MIDDLEDOWN, 0);
    send(MOUSEEVENTF_MIDDLEUP, 0);
    // No assertion here: the comparison below shows what did arrive.
    let start = Instant::now();
    while fake.lock().unwrap().inputs.len() < 6 && start.elapsed() < Duration::from_secs(5) {
        thread::sleep(Duration::from_millis(5));
    }

    control.inject(vec![OutputEvent::Wheel {
        axis: WheelAxis::Horizontal,
        delta: -9,
    }]);
    wait_for("own output", || {
        SEEN.lock().unwrap().iter().filter(|seen| seen.2).count() >= 2
    });
    assert_eq!(own(), [(WM_MOUSEWHEEL, 7), (WM_MOUSEHWHEEL, -9)]);
    assert_eq!(
        fake.lock().unwrap().inputs,
        [
            InputEvent::ButtonDown(Button::Back),
            InputEvent::ButtonUp(Button::Back),
            InputEvent::Wheel {
                axis: WheelAxis::Vertical,
                delta: -40
            },
            InputEvent::Wheel {
                axis: WheelAxis::Horizontal,
                delta: 30
            },
            InputEvent::ButtonDown(Button::Middle),
            InputEvent::ButtonUp(Button::Middle),
        ]
    );
    // Consumed events stop at the backend; passed ones go on.
    assert_eq!(passed(), [(WM_MBUTTONDOWN, 0), (WM_MBUTTONUP, 0)]);

    // Order holds across batches, and around a spawn in the middle of one.
    SEEN.lock().unwrap().clear();
    let wheel = |axis, delta| OutputEvent::Wheel { axis, delta };
    let marker = std::env::temp_dir().join(format!("mousecraft-spawn-{}", std::process::id()));
    control.inject(vec![wheel(WheelAxis::Vertical, 3)]);
    control.inject(vec![wheel(WheelAxis::Horizontal, 4)]);
    control.inject(vec![
        wheel(WheelAxis::Vertical, 5),
        OutputEvent::Spawn {
            argv: ["cmd.exe", "/c", "mkdir", marker.to_str().unwrap()]
                .map(String::from)
                .to_vec(),
        },
        wheel(WheelAxis::Vertical, 6),
    ]);
    wait_for("ordered output", || own().len() >= 4);
    assert_eq!(
        own(),
        [
            (WM_MOUSEWHEEL, 3),
            (WM_MOUSEHWHEEL, 4),
            (WM_MOUSEWHEEL, 5),
            (WM_MOUSEWHEEL, 6)
        ]
    );
    wait_for("spawn", || marker.is_dir());
    std::fs::remove_dir(&marker).unwrap();

    // With swapped buttons, an injected Left is still the applications' left.
    SEEN.lock().unwrap().clear();
    {
        let _swapped = Swapped::new();
        let left = |pressed| OutputEvent::Button {
            button: Button::Left,
            pressed,
        };
        control.inject(vec![left(true), left(false)]);
        wait_for("swapped output", || own().len() >= 2);
    }
    assert_eq!(own(), [(WM_LBUTTONDOWN, 0), (WM_LBUTTONUP, 0)]);

    fake.lock().unwrap().inputs.clear();
    consumed_buttons(&fake);
    title_changes(&fake);
    fake.lock().unwrap().inputs.clear();

    // Ticks at 240 Hz, on the hook thread.
    send(MOUSEEVENTF_XDOWN, i32::from(XBUTTON2));
    wait_for("ticks", || fake.lock().unwrap().ticks.len() >= 90);
    send(MOUSEEVENTF_XUP, i32::from(XBUTTON2));
    wait_for("release", || fake.lock().unwrap().inputs.len() >= 2);
    let count = {
        let fake = fake.lock().unwrap();
        let hook_thread = fake.input_thread.unwrap();
        assert!(fake.ticks.iter().all(|tick| tick.1 == hook_thread));
        let mut intervals: Vec<u64> = fake
            .ticks
            .windows(2)
            .map(|pair| pair[1].0.as_micros().saturating_sub(pair[0].0.as_micros()))
            .collect();
        intervals.sort_unstable();
        let median = intervals[intervals.len() / 2];
        println!("ticks: {}, median interval: {median} us", fake.ticks.len());
        assert!((3_000..=12_000).contains(&median), "median {median} us");
        fake.ticks.len()
    };

    // A deadline set from outside is picked up after `wake`.
    {
        let mut fake = fake.lock().unwrap();
        fake.next = Some(Timestamp(0));
    }
    control.wake();
    wait_for("wake", || fake.lock().unwrap().ticks.len() > count);

    keyboard_hook(&fake, &control);

    // Whatever injected output still holds down is released on shutdown, including
    // output queued right before it.
    SEEN.lock().unwrap().clear();
    control.inject(vec![OutputEvent::Button {
        button: Button::Middle,
        pressed: true,
    }]);
    control.shutdown();
    wait_for("run returns", || backend.is_finished());
    backend.join().unwrap().unwrap();
    wait_for("release on shutdown", || own().len() >= 2);
    assert_eq!(own(), [(WM_MBUTTONDOWN, 0), (WM_MBUTTONUP, 0)]);
}
