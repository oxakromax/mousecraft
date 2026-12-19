//! Translation between Windows input structures and mousecraft events.

use std::ptr::null_mut;

use mousecraft_core::{Button, InputEvent, Key, OutputEvent, WheelAxis};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GetForegroundWindow, GetSystemMetrics, GetWindowThreadProcessId, LLKHF_INJECTED,
    LLMHF_INJECTED, SM_SWAPBUTTON, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MBUTTONDOWN, WM_MBUTTONUP,
    WM_MOUSEHWHEEL, WM_MOUSEWHEEL, WM_RBUTTONDOWN, WM_RBUTTONUP, WM_XBUTTONDOWN, WM_XBUTTONUP,
    XBUTTON1, XBUTTON2,
};

use super::MOUSECRAFT_SIGNATURE;

/// Injected by us (not merely injected: other programs' input is remapped too).
pub(super) fn is_own_event(flags: u32, extra_info: usize) -> bool {
    flags & LLMHF_INJECTED != 0 && extra_info == MOUSECRAFT_SIGNATURE
}

/// The same for the keyboard hook, whose injected bit has another value.
pub(super) fn is_own_keyboard_event(flags: u32, extra_info: usize) -> bool {
    flags & LLKHF_INJECTED != 0 && extra_info == MOUSECRAFT_SIGNATURE
}

fn high_word(value: u32) -> u16 {
    (value >> 16) as u16
}

/// A low-level mouse hook message. `None` for motion and anything else we forward.
///
/// Wheel signs need no conversion: Windows already reports positive as up
/// (vertical) and right (horizontal).
pub(super) fn mouse_event(message: u32, mouse_data: u32) -> Option<InputEvent> {
    use InputEvent::{ButtonDown, ButtonUp};
    let x_button = || match high_word(mouse_data) {
        XBUTTON1 => Some(Button::Back),
        XBUTTON2 => Some(Button::Forward),
        _ => None,
    };
    let wheel = |axis| {
        let delta = i32::from(high_word(mouse_data) as i16);
        (delta != 0).then_some(InputEvent::Wheel { axis, delta })
    };
    match message {
        WM_LBUTTONDOWN => Some(ButtonDown(Button::Left)),
        WM_LBUTTONUP => Some(ButtonUp(Button::Left)),
        WM_RBUTTONDOWN => Some(ButtonDown(Button::Right)),
        WM_RBUTTONUP => Some(ButtonUp(Button::Right)),
        WM_MBUTTONDOWN => Some(ButtonDown(Button::Middle)),
        WM_MBUTTONUP => Some(ButtonUp(Button::Middle)),
        WM_XBUTTONDOWN => x_button().map(ButtonDown),
        WM_XBUTTONUP => x_button().map(ButtonUp),
        WM_MOUSEWHEEL => wheel(WheelAxis::Vertical),
        WM_MOUSEHWHEEL => wheel(WheelAxis::Horizontal),
        _ => None,
    }
}

/// How a [`Key`] is sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct KeyCode {
    /// Virtual key (the US layout one for punctuation).
    pub vk: VIRTUAL_KEY,
    /// Needs `KEYEVENTF_EXTENDEDKEY`.
    pub extended: bool,
    /// Scan code of the US position, for punctuation: the virtual key at that
    /// position depends on the active layout.
    pub position: Option<u16>,
}

pub(super) fn key_code(key: Key) -> KeyCode {
    let plain = |vk| KeyCode {
        vk,
        extended: false,
        position: None,
    };
    let extended = |vk| KeyCode {
        vk,
        extended: true,
        position: None,
    };
    let punctuation = |vk, scan| KeyCode {
        vk,
        extended: false,
        position: Some(scan),
    };
    match key {
        Key::Ctrl => plain(VK_LCONTROL),
        Key::Shift => plain(VK_LSHIFT),
        Key::Alt => plain(VK_LMENU),
        Key::Super => extended(VK_LWIN),
        Key::A => plain(VK_A),
        Key::B => plain(VK_B),
        Key::C => plain(VK_C),
        Key::D => plain(VK_D),
        Key::E => plain(VK_E),
        Key::F => plain(VK_F),
        Key::G => plain(VK_G),
        Key::H => plain(VK_H),
        Key::I => plain(VK_I),
        Key::J => plain(VK_J),
        Key::K => plain(VK_K),
        Key::L => plain(VK_L),
        Key::M => plain(VK_M),
        Key::N => plain(VK_N),
        Key::O => plain(VK_O),
        Key::P => plain(VK_P),
        Key::Q => plain(VK_Q),
        Key::R => plain(VK_R),
        Key::S => plain(VK_S),
        Key::T => plain(VK_T),
        Key::U => plain(VK_U),
        Key::V => plain(VK_V),
        Key::W => plain(VK_W),
        Key::X => plain(VK_X),
        Key::Y => plain(VK_Y),
        Key::Z => plain(VK_Z),
        Key::Digit0 => plain(VK_0),
        Key::Digit1 => plain(VK_1),
        Key::Digit2 => plain(VK_2),
        Key::Digit3 => plain(VK_3),
        Key::Digit4 => plain(VK_4),
        Key::Digit5 => plain(VK_5),
        Key::Digit6 => plain(VK_6),
        Key::Digit7 => plain(VK_7),
        Key::Digit8 => plain(VK_8),
        Key::Digit9 => plain(VK_9),
        Key::F1 => plain(VK_F1),
        Key::F2 => plain(VK_F2),
        Key::F3 => plain(VK_F3),
        Key::F4 => plain(VK_F4),
        Key::F5 => plain(VK_F5),
        Key::F6 => plain(VK_F6),
        Key::F7 => plain(VK_F7),
        Key::F8 => plain(VK_F8),
        Key::F9 => plain(VK_F9),
        Key::F10 => plain(VK_F10),
        Key::F11 => plain(VK_F11),
        Key::F12 => plain(VK_F12),
        Key::F13 => plain(VK_F13),
        Key::F14 => plain(VK_F14),
        Key::F15 => plain(VK_F15),
        Key::F16 => plain(VK_F16),
        Key::F17 => plain(VK_F17),
        Key::F18 => plain(VK_F18),
        Key::F19 => plain(VK_F19),
        Key::F20 => plain(VK_F20),
        Key::F21 => plain(VK_F21),
        Key::F22 => plain(VK_F22),
        Key::F23 => plain(VK_F23),
        Key::F24 => plain(VK_F24),
        Key::Escape => plain(VK_ESCAPE),
        Key::Tab => plain(VK_TAB),
        Key::CapsLock => plain(VK_CAPITAL),
        Key::Space => plain(VK_SPACE),
        Key::Enter => plain(VK_RETURN),
        Key::Backspace => plain(VK_BACK),
        Key::Delete => extended(VK_DELETE),
        Key::Insert => extended(VK_INSERT),
        Key::Home => extended(VK_HOME),
        Key::End => extended(VK_END),
        Key::PageUp => extended(VK_PRIOR),
        Key::PageDown => extended(VK_NEXT),
        Key::Up => extended(VK_UP),
        Key::Down => extended(VK_DOWN),
        Key::Left => extended(VK_LEFT),
        Key::Right => extended(VK_RIGHT),
        Key::PrintScreen => extended(VK_SNAPSHOT),
        Key::ScrollLock => plain(VK_SCROLL),
        Key::Pause => plain(VK_PAUSE),
        Key::Menu => extended(VK_APPS),
        Key::Minus => punctuation(VK_OEM_MINUS, 0x0C),
        Key::Equal => punctuation(VK_OEM_PLUS, 0x0D),
        Key::LeftBracket => punctuation(VK_OEM_4, 0x1A),
        Key::RightBracket => punctuation(VK_OEM_6, 0x1B),
        Key::Backslash => punctuation(VK_OEM_5, 0x2B),
        Key::Semicolon => punctuation(VK_OEM_1, 0x27),
        Key::Apostrophe => punctuation(VK_OEM_7, 0x28),
        Key::Grave => punctuation(VK_OEM_3, 0x29),
        Key::Comma => punctuation(VK_OEM_COMMA, 0x33),
        Key::Period => punctuation(VK_OEM_PERIOD, 0x34),
        Key::Slash => punctuation(VK_OEM_2, 0x35),
        Key::VolumeUp => extended(VK_VOLUME_UP),
        Key::VolumeDown => extended(VK_VOLUME_DOWN),
        Key::VolumeMute => extended(VK_VOLUME_MUTE),
        Key::MediaPlayPause => extended(VK_MEDIA_PLAY_PAUSE),
        Key::MediaNext => extended(VK_MEDIA_NEXT_TRACK),
        Key::MediaPrevious => extended(VK_MEDIA_PREV_TRACK),
        Key::MediaStop => extended(VK_MEDIA_STOP),
        Key::BrowserBack => extended(VK_BROWSER_BACK),
        Key::BrowserForward => extended(VK_BROWSER_FORWARD),
        Key::BrowserRefresh => extended(VK_BROWSER_REFRESH),
        Key::BrowserHome => extended(VK_BROWSER_HOME),
    }
}

/// Keyboard layout of the thread that owns the foreground window.
pub(super) fn foreground_layout() -> HKL {
    // SAFETY: a null window yields thread 0, which means the calling thread.
    unsafe {
        let thread = GetWindowThreadProcessId(GetForegroundWindow(), null_mut());
        let layout = GetKeyboardLayout(thread);
        // Console windows may report none.
        if layout.is_null() {
            GetKeyboardLayout(0)
        } else {
            layout
        }
    }
}

/// Virtual key and scan code to send for `key` under `layout`.
///
/// Punctuation is bound to a key position, and the virtual key found there depends
/// on the layout of the window that receives it, not on the injector thread's.
/// `KEYEVENTF_SCANCODE` would leave that choice to Windows, but the documentation
/// does not say which layout then applies, so the virtual key is resolved here.
pub(super) fn resolve_key(key: Key, layout: HKL) -> (VIRTUAL_KEY, u16) {
    let code = key_code(key);
    // SAFETY: `MapVirtualKeyExW` only reads the keyboard layout.
    unsafe {
        match code.position {
            Some(scan) => {
                let vk = MapVirtualKeyExW(u32::from(scan), MAPVK_VSC_TO_VK_EX, layout);
                let vk = vk as VIRTUAL_KEY;
                (if vk == 0 { code.vk } else { vk }, scan)
            }
            None => (
                code.vk,
                MapVirtualKeyExW(u32::from(code.vk), MAPVK_VK_TO_VSC, layout) as u16,
            ),
        }
    }
}

/// The hook reports buttons as the applications get them, after the user's swap of
/// left and right; `SendInput` and `GetAsyncKeyState` deal in physical buttons.
/// The translation is the same both ways.
pub(super) fn physical(button: Button, swapped: bool) -> Button {
    match button {
        Button::Left if swapped => Button::Right,
        Button::Right if swapped => Button::Left,
        _ => button,
    }
}

/// Whether the user has swapped the left and right buttons.
pub(super) fn buttons_swapped() -> bool {
    // SAFETY: no pointers.
    unsafe { GetSystemMetrics(SM_SWAPBUTTON) != 0 }
}

/// The virtual key `GetAsyncKeyState` knows a physical button by.
fn button_vk(button: Button) -> Option<VIRTUAL_KEY> {
    match button {
        Button::Left => Some(VK_LBUTTON),
        Button::Right => Some(VK_RBUTTON),
        Button::Middle => Some(VK_MBUTTON),
        Button::Back => Some(VK_XBUTTON1),
        Button::Forward => Some(VK_XBUTTON2),
        _ => None,
    }
}

/// Whether the system holds the key down. 0, "up", also when we may not ask.
pub(super) fn is_down(vk: VIRTUAL_KEY) -> bool {
    // SAFETY: no pointers. The high bit, the sign, says the key is down.
    unsafe { GetAsyncKeyState(i32::from(vk)) < 0 }
}

/// Whether the system holds the button of this message down.
pub(super) fn button_is_down(button: Button) -> bool {
    button_vk(physical(button, buttons_swapped())).is_some_and(is_down)
}

/// Whether the system holds a key trigger's virtual key down.
pub(super) fn key_is_down(key: Key) -> bool {
    match key {
        Key::Ctrl => is_down(VK_LCONTROL) || is_down(VK_RCONTROL),
        Key::Shift => is_down(VK_LSHIFT) || is_down(VK_RSHIFT),
        Key::Super => is_down(VK_LWIN) || is_down(VK_RWIN),
        _ => is_down(key_code(key).vk),
    }
}

fn key_input(vk: VIRTUAL_KEY, scan: u16, extended: bool, pressed: bool) -> INPUT {
    let mut flags = 0;
    if extended {
        flags |= KEYEVENTF_EXTENDEDKEY;
    }
    if !pressed {
        flags |= KEYEVENTF_KEYUP;
    }
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: vk,
                wScan: scan,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: MOUSECRAFT_SIGNATURE,
            },
        },
    }
}

fn mouse_input(flags: MOUSE_EVENT_FLAGS, data: u32) -> INPUT {
    INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dx: 0,
                dy: 0,
                mouseData: data,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: MOUSECRAFT_SIGNATURE,
            },
        },
    }
}

/// `None` for buttons Windows cannot send (extra and wheel buttons).
fn button_input(button: Button, pressed: bool) -> Option<INPUT> {
    let (down, up, data) = match button {
        Button::Left => (MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, 0),
        Button::Right => (MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP, 0),
        Button::Middle => (MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP, 0),
        Button::Back => (MOUSEEVENTF_XDOWN, MOUSEEVENTF_XUP, XBUTTON1),
        Button::Forward => (MOUSEEVENTF_XDOWN, MOUSEEVENTF_XUP, XBUTTON2),
        Button::Extra1
        | Button::Extra2
        | Button::Extra3
        | Button::WheelUp
        | Button::WheelDown
        | Button::WheelLeft
        | Button::WheelRight
        | Button::Extra4
        | Button::Extra5
        | Button::Extra6
        | Button::Extra7
        | Button::Extra8
        | Button::Extra9
        | Button::Extra10
        | Button::Extra11
        | Button::Key(_) => return None,
    };
    Some(mouse_input(
        if pressed { down } else { up },
        u32::from(data),
    ))
}

fn wheel_input(axis: WheelAxis, delta: i32) -> Option<INPUT> {
    let flags = match axis {
        WheelAxis::Vertical => MOUSEEVENTF_WHEEL,
        WheelAxis::Horizontal => MOUSEEVENTF_HWHEEL,
    };
    // `mouseData` is a DWORD holding a signed delta.
    (delta != 0).then(|| mouse_input(flags, delta as u32))
}

/// The `SendInput` record for an event; `None` if there is nothing to send
/// (`Spawn` is not input). `resolve` gives the virtual key and scan code of a key.
pub(super) fn input_for(
    event: &OutputEvent,
    resolve: impl FnOnce(Key, bool) -> (VIRTUAL_KEY, u16),
) -> Option<INPUT> {
    match *event {
        OutputEvent::Button { button, pressed } => button_input(button, pressed),
        OutputEvent::Key { key, pressed } => {
            let (vk, scan) = resolve(key, pressed);
            Some(key_input(vk, scan, key_code(key).extended, pressed))
        }
        OutputEvent::Wheel { axis, delta } => wheel_input(axis, delta),
        OutputEvent::Spawn { .. } => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn data(high: i32) -> u32 {
        (high as u16 as u32) << 16
    }

    fn mouse(input: INPUT) -> MOUSEINPUT {
        assert_eq!(input.r#type, INPUT_MOUSE);
        // SAFETY: the type says this is the `mi` variant.
        unsafe { input.Anonymous.mi }
    }

    fn keyboard(input: INPUT) -> KEYBDINPUT {
        assert_eq!(input.r#type, INPUT_KEYBOARD);
        // SAFETY: the type says this is the `ki` variant.
        unsafe { input.Anonymous.ki }
    }

    #[test]
    fn only_our_injected_events_are_ignored() {
        assert!(is_own_event(LLMHF_INJECTED, MOUSECRAFT_SIGNATURE));
        assert!(!is_own_event(LLMHF_INJECTED, 0));
        assert!(!is_own_event(0, MOUSECRAFT_SIGNATURE));
        assert!(!is_own_event(0, 0));
        assert!(is_own_keyboard_event(LLKHF_INJECTED, MOUSECRAFT_SIGNATURE));
        assert!(!is_own_keyboard_event(LLKHF_INJECTED, 0));
        assert!(!is_own_keyboard_event(0, MOUSECRAFT_SIGNATURE));
        assert!(!is_own_keyboard_event(LLMHF_INJECTED, MOUSECRAFT_SIGNATURE));
    }

    #[test]
    fn button_messages() {
        use InputEvent::{ButtonDown, ButtonUp};
        for (message, mouse_data, expected) in [
            (WM_LBUTTONDOWN, 0, ButtonDown(Button::Left)),
            (WM_LBUTTONUP, 0, ButtonUp(Button::Left)),
            (WM_RBUTTONDOWN, 0, ButtonDown(Button::Right)),
            (WM_RBUTTONUP, 0, ButtonUp(Button::Right)),
            (WM_MBUTTONDOWN, 0, ButtonDown(Button::Middle)),
            (WM_MBUTTONUP, 0, ButtonUp(Button::Middle)),
            (WM_XBUTTONDOWN, data(1), ButtonDown(Button::Back)),
            (WM_XBUTTONUP, data(1), ButtonUp(Button::Back)),
            (WM_XBUTTONDOWN, data(2), ButtonDown(Button::Forward)),
            (WM_XBUTTONUP, data(2), ButtonUp(Button::Forward)),
        ] {
            assert_eq!(mouse_event(message, mouse_data), Some(expected));
        }
        assert_eq!(mouse_event(WM_XBUTTONDOWN, data(3)), None);
        // WM_MOUSEMOVE
        assert_eq!(mouse_event(0x0200, 0), None);
    }

    #[test]
    fn wheel_keeps_sign_and_partial_notches() {
        for (message, axis) in [
            (WM_MOUSEWHEEL, WheelAxis::Vertical),
            (WM_MOUSEHWHEEL, WheelAxis::Horizontal),
        ] {
            for delta in [120, -120, 30, -30, 480] {
                assert_eq!(
                    mouse_event(message, data(delta)),
                    Some(InputEvent::Wheel { axis, delta })
                );
            }
            assert_eq!(mouse_event(message, 0), None);
        }
    }

    #[test]
    fn wheel_output() {
        let up = mouse(wheel_input(WheelAxis::Vertical, 7).unwrap());
        assert_eq!((up.dwFlags, up.mouseData), (MOUSEEVENTF_WHEEL, 7));
        let left = mouse(wheel_input(WheelAxis::Horizontal, -120).unwrap());
        assert_eq!(left.dwFlags, MOUSEEVENTF_HWHEEL);
        assert_eq!(left.mouseData as i32, -120);
        assert_eq!(left.dwExtraInfo, MOUSECRAFT_SIGNATURE);
        assert!(wheel_input(WheelAxis::Vertical, 0).is_none());
    }

    #[test]
    fn button_output() {
        let down = mouse(button_input(Button::Forward, true).unwrap());
        assert_eq!(
            (down.dwFlags, down.mouseData),
            (MOUSEEVENTF_XDOWN, u32::from(XBUTTON2))
        );
        let up = mouse(button_input(Button::Back, false).unwrap());
        assert_eq!(
            (up.dwFlags, up.mouseData),
            (MOUSEEVENTF_XUP, u32::from(XBUTTON1))
        );
        let left = mouse(button_input(Button::Left, true).unwrap());
        assert_eq!((left.dwFlags, left.mouseData), (MOUSEEVENTF_LEFTDOWN, 0));
        assert_eq!(left.dwExtraInfo, MOUSECRAFT_SIGNATURE);
        for button in [
            Button::Extra1,
            Button::Extra2,
            Button::Extra3,
            Button::Extra4,
            Button::Extra5,
            Button::Extra6,
            Button::Extra7,
            Button::Extra8,
            Button::Extra9,
            Button::Extra10,
            Button::Extra11,
        ] {
            assert!(button_input(button, true).is_none());
            assert!(button_input(button, false).is_none());
        }
        assert!(button_input(Button::WheelUp, true).is_none());
    }

    #[test]
    fn every_key_decodes_back_to_itself() {
        for key in Key::ALL {
            let code = key_code(key);
            assert_eq!(
                super::super::keys::decode(code.vk, code.extended, 0),
                Some(key),
                "{key:?}"
            );
        }
    }

    #[test]
    fn key_table() {
        for (key, vk, extended) in [
            (Key::Ctrl, VK_LCONTROL, false),
            (Key::Alt, VK_LMENU, false),
            (Key::Super, VK_LWIN, true),
            (Key::A, 0x41, false),
            (Key::Z, 0x5A, false),
            (Key::Digit0, 0x30, false),
            (Key::Digit9, 0x39, false),
            (Key::F1, 0x70, false),
            (Key::F24, 0x87, false),
            (Key::Enter, VK_RETURN, false),
            (Key::Left, VK_LEFT, true),
            (Key::Up, VK_UP, true),
            (Key::Home, VK_HOME, true),
            (Key::End, VK_END, true),
            (Key::Insert, VK_INSERT, true),
            (Key::Delete, VK_DELETE, true),
            (Key::PageUp, VK_PRIOR, true),
            (Key::PageDown, VK_NEXT, true),
            (Key::MediaPlayPause, VK_MEDIA_PLAY_PAUSE, true),
            (Key::VolumeMute, VK_VOLUME_MUTE, true),
            (Key::BrowserBack, VK_BROWSER_BACK, true),
            (Key::Slash, VK_OEM_2, false),
        ] {
            let code = key_code(key);
            assert_eq!((code.vk, code.extended), (vk, extended), "{key:?}");
        }
    }

    fn input(event: &OutputEvent) -> Option<INPUT> {
        input_for(event, |key, _| resolve_key(key, foreground_layout()))
    }

    #[test]
    fn every_key_resolves() {
        let layout = foreground_layout();
        let mut seen = std::collections::HashSet::new();
        for key in Key::ALL {
            let (vk, _) = resolve_key(key, layout);
            assert_ne!(vk, 0, "{key:?}");
            assert!(
                seen.insert(key_code(key).vk),
                "{key:?} shares a virtual key"
            );
        }
        assert_eq!(seen.len(), Key::COUNT);
    }

    #[test]
    fn resolve_uses_the_position_for_punctuation() {
        let layout = foreground_layout();
        // Letters keep their virtual key and get a scan code from the layout.
        let (vk, scan) = resolve_key(Key::A, layout);
        assert_eq!(vk, VK_A);
        assert_ne!(scan, 0);
        // Punctuation keeps the US position's scan code; CI runs a US layout.
        assert_eq!(resolve_key(Key::Semicolon, layout), (VK_OEM_1, 0x27));
        assert_eq!(resolve_key(Key::Slash, layout), (VK_OEM_2, 0x35));
    }

    /// The layout is the foreground window's, not ours: a German one puts other
    /// virtual keys at the punctuation positions.
    #[test]
    fn punctuation_follows_the_layout_given() {
        let load = |id: &str| {
            let id: Vec<u16> = id.encode_utf16().chain([0]).collect();
            // SAFETY: `id` is NUL-terminated; the layout is not activated.
            let layout = unsafe { LoadKeyboardLayoutW(id.as_ptr(), 0) };
            assert!(!layout.is_null());
            layout
        };
        let (us, german) = (load("00000409"), load("00000407"));
        let minus = |layout| resolve_key(Key::Minus, layout);
        assert_eq!(minus(us), (VK_OEM_MINUS, 0x0C));
        assert_ne!(minus(german).0, VK_OEM_MINUS);
        assert_eq!(minus(german).1, 0x0C);
    }

    #[test]
    fn swapped_buttons_trade_places() {
        assert_eq!(physical(Button::Left, false), Button::Left);
        assert_eq!(physical(Button::Left, true), Button::Right);
        assert_eq!(physical(Button::Right, true), Button::Left);
        assert_eq!(physical(Button::Back, true), Button::Back);
    }

    #[test]
    fn key_output() {
        let down = keyboard(
            input(&OutputEvent::Key {
                key: Key::Left,
                pressed: true,
            })
            .unwrap(),
        );
        assert_eq!((down.wVk, down.dwFlags), (VK_LEFT, KEYEVENTF_EXTENDEDKEY));
        assert_eq!(down.dwExtraInfo, MOUSECRAFT_SIGNATURE);
        let up = keyboard(
            input(&OutputEvent::Key {
                key: Key::A,
                pressed: false,
            })
            .unwrap(),
        );
        assert_eq!((up.wVk, up.dwFlags), (VK_A, KEYEVENTF_KEYUP));
        assert_ne!(up.wScan, 0);
    }

    #[test]
    fn spawn_is_not_input() {
        assert!(input(&OutputEvent::Spawn { argv: vec![] }).is_none());
    }
}
