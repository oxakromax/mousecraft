//! Pure decoding of low-level keyboard hook events: virtual key + extended flag to
//! [`Key`], autorepeat filtering and AltGr protection. No Windows types, so
//! `tests/windows_logic.rs` exercises it on every platform.

use std::collections::BTreeSet;

use mousecraft_core::Key;

/// Scan code flag Windows sets on the Ctrl synthesized by AltGr.
pub(super) const ALTGR_CTRL_SCAN: u32 = 0x200;

// Virtual keys from WinUser.h, kept here so the decoder builds off Windows too.
const VK_SHIFT: u16 = 0x10;
const VK_CONTROL: u16 = 0x11;
const VK_MENU: u16 = 0x12;
const VK_LSHIFT: u16 = 0xA0;
const VK_RSHIFT: u16 = 0xA1;
const VK_LCONTROL: u16 = 0xA2;
const VK_RCONTROL: u16 = 0xA3;
const VK_LMENU: u16 = 0xA4;
const VK_LWIN: u16 = 0x5B;
const VK_RWIN: u16 = 0x5C;

/// What a keyboard hook event means for the router.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum KeyAction {
    /// First press of this key: route `ButtonDown(Button::Key(key))`.
    Press(Key),
    /// Autorepeat of a key already down: never goes to `Hooks`; swallowed when
    /// the original press was consumed, passed otherwise.
    Repeat(Key),
    /// Release: route `ButtonUp(Button::Key(key))`.
    Release(Key),
    /// Not a key trigger (or AltGr's synthetic Ctrl / right Alt): pass untouched.
    Ignore,
}

/// Decode `vk` and the `LLKHF_EXTENDED` flag into a [`Key`].
///
/// The mapping matches the keys `map::key_code` can send (the left-hand modifiers
/// and extended navigation keys), plus the right-hand modifiers that are not
/// AltGr. Right Alt (which Windows reports as `VK_RMENU`, extended) and the Ctrl
/// Windows synthesizes for AltGr are ignored so AltGr typing stays intact even
/// when a binding uses `key_ctrl` or `key_alt`.
pub(super) fn decode(vk: u16, extended: bool, scan_code: u32) -> Option<Key> {
    if vk == VK_LCONTROL && scan_code & ALTGR_CTRL_SCAN != 0 {
        return None;
    }
    use Key::*;
    let key = match (vk, extended) {
        (VK_SHIFT | VK_LSHIFT | VK_RSHIFT, _) => Shift,
        (VK_CONTROL | VK_LCONTROL, false) | (VK_RCONTROL, true) => Ctrl,
        (VK_MENU | VK_LMENU, false) => Alt,
        // `VK_RMENU` is AltGr on most layouts: never a trigger.
        (VK_LWIN | VK_RWIN, true) => Super,
        (0x41, false) => A,
        (0x42, false) => B,
        (0x43, false) => C,
        (0x44, false) => D,
        (0x45, false) => E,
        (0x46, false) => F,
        (0x47, false) => G,
        (0x48, false) => H,
        (0x49, false) => I,
        (0x4A, false) => J,
        (0x4B, false) => K,
        (0x4C, false) => L,
        (0x4D, false) => M,
        (0x4E, false) => N,
        (0x4F, false) => O,
        (0x50, false) => P,
        (0x51, false) => Q,
        (0x52, false) => R,
        (0x53, false) => S,
        (0x54, false) => T,
        (0x55, false) => U,
        (0x56, false) => V,
        (0x57, false) => W,
        (0x58, false) => X,
        (0x59, false) => Y,
        (0x5A, false) => Z,
        (0x30, false) => Digit0,
        (0x31, false) => Digit1,
        (0x32, false) => Digit2,
        (0x33, false) => Digit3,
        (0x34, false) => Digit4,
        (0x35, false) => Digit5,
        (0x36, false) => Digit6,
        (0x37, false) => Digit7,
        (0x38, false) => Digit8,
        (0x39, false) => Digit9,
        (0x70, false) => F1,
        (0x71, false) => F2,
        (0x72, false) => F3,
        (0x73, false) => F4,
        (0x74, false) => F5,
        (0x75, false) => F6,
        (0x76, false) => F7,
        (0x77, false) => F8,
        (0x78, false) => F9,
        (0x79, false) => F10,
        (0x7A, false) => F11,
        (0x7B, false) => F12,
        (0x7C, false) => F13,
        (0x7D, false) => F14,
        (0x7E, false) => F15,
        (0x7F, false) => F16,
        (0x80, false) => F17,
        (0x81, false) => F18,
        (0x82, false) => F19,
        (0x83, false) => F20,
        (0x84, false) => F21,
        (0x85, false) => F22,
        (0x86, false) => F23,
        (0x87, false) => F24,
        (0x1B, false) => Escape,
        (0x09, false) => Tab,
        (0x14, false) => CapsLock,
        (0x20, false) => Space,
        // The main Enter is not extended; the keypad Enter is and is ignored.
        (0x0D, false) => Enter,
        (0x08, false) => Backspace,
        (0x2E, true) => Delete,
        (0x2D, true) => Insert,
        (0x24, true) => Home,
        (0x23, true) => End,
        (0x21, true) => PageUp,
        (0x22, true) => PageDown,
        (0x26, true) => Up,
        (0x28, true) => Down,
        (0x25, true) => Left,
        (0x27, true) => Right,
        (0x2C, true) => PrintScreen,
        (0x91, false) => ScrollLock,
        (0x13, false) => Pause,
        (0x5D, true) => Menu,
        (0xBD, false) => Minus,
        (0xBB, false) => Equal,
        (0xDB, false) => LeftBracket,
        (0xDD, false) => RightBracket,
        (0xDC, false) => Backslash,
        (0xBA, false) => Semicolon,
        (0xDE, false) => Apostrophe,
        (0xC0, false) => Grave,
        (0xBC, false) => Comma,
        (0xBE, false) => Period,
        (0xBF, false) => Slash,
        (0xAF, true) => VolumeUp,
        (0xAE, true) => VolumeDown,
        (0xAD, true) => VolumeMute,
        (0xB3, true) => MediaPlayPause,
        (0xB0, true) => MediaNext,
        (0xB1, true) => MediaPrevious,
        (0xB2, true) => MediaStop,
        (0xA6, true) => BrowserBack,
        (0xA7, true) => BrowserForward,
        (0xA8, true) => BrowserRefresh,
        (0xAC, true) => BrowserHome,
        _ => return None,
    };
    Some(key)
}

/// Which keys this hook has already seen go down.
#[derive(Debug, Default)]
pub(super) struct Keys {
    down: BTreeSet<Key>,
}

impl Keys {
    /// Classify one keyboard hook event.
    pub fn event(&mut self, vk: u16, extended: bool, scan_code: u32, up: bool) -> KeyAction {
        let Some(key) = decode(vk, extended, scan_code) else {
            return KeyAction::Ignore;
        };
        if up {
            self.down.remove(&key);
            KeyAction::Release(key)
        } else if self.down.contains(&key) {
            KeyAction::Repeat(key)
        } else {
            self.down.insert(key);
            KeyAction::Press(key)
        }
    }

    /// Forget every held key, e.g. when the hook is removed: releases that happen
    /// while it is away are never seen.
    pub fn reset(&mut self) {
        self.down.clear();
    }
}
