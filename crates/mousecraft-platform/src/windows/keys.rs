//! Pure decoding of low-level keyboard hook events: virtual key + extended flag to
//! [`Key`], autorepeat filtering and AltGr protection. No Windows types, so
//! `tests/windows_logic.rs` exercises it on every platform.

use std::collections::BTreeMap;

use mousecraft_core::Key;

/// Scan code flag Windows sets on the synthetic Ctrl for AltGr and the synthetic
/// Shift up/down for Shift + keypad with Num Lock on.
pub(super) const SYNTHETIC_SCAN: u32 = 0x200;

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
/// PrintScreen has two scan codes (0x54 with Alt, E0 37 otherwise).
const VK_SNAPSHOT: u16 = 0x2C;
/// `KEYEVENTF_UNICODE` input: scan code holds a character, not a scan code.
const VK_PACKET: u16 = 0xE7;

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

/// The 11 US punctuation positions, by hardware scan code.
fn punctuation_from_scan(scan: u8) -> Option<Key> {
    use Key::*;
    Some(match scan {
        0x0C => Minus,
        0x0D => Equal,
        0x1A => LeftBracket,
        0x1B => RightBracket,
        0x2B => Backslash,
        0x27 => Semicolon,
        0x28 => Apostrophe,
        0x29 => Grave,
        0x33 => Comma,
        0x34 => Period,
        0x35 => Slash,
        _ => return None,
    })
}

/// The same positions by US virtual key, used only when the scan code is 0.
fn punctuation_from_vk(vk: u16) -> Option<Key> {
    use Key::*;
    Some(match vk {
        0xBD => Minus,
        0xBB => Equal,
        0xDB => LeftBracket,
        0xDD => RightBracket,
        0xDC => Backslash,
        0xBA => Semicolon,
        0xDE => Apostrophe,
        0xC0 => Grave,
        0xBC => Comma,
        0xBE => Period,
        0xBF => Slash,
        _ => return None,
    })
}

/// Letters and top-row digits are decoded by their virtual key on every layout.
fn is_letter_or_digit(vk: u16) -> bool {
    (0x30..=0x39).contains(&vk) || (0x41..=0x5A).contains(&vk)
}

/// Decode `vk`, the `LLKHF_EXTENDED` flag and scan code into a [`Key`].
///
/// The mapping matches the keys `map::key_code` can send (the left-hand modifiers
/// and extended navigation keys), plus the right-hand modifiers that are not
/// AltGr. Right Alt (which Windows reports as `VK_RMENU`, extended) and the Ctrl
/// Windows synthesizes for AltGr are ignored so AltGr typing stays intact even
/// when a binding uses `key_ctrl` or `key_alt`. Punctuation is a US key position:
/// its scan code wins over the layout's virtual key, except for letters and
/// digits, which always decode by virtual key; the virtual key is used only when
/// the scan code is 0.
pub(super) fn decode(vk: u16, extended: bool, scan_code: u32) -> Option<Key> {
    if vk == VK_PACKET {
        return None;
    }
    if scan_code & SYNTHETIC_SCAN != 0
        && matches!(
            vk,
            VK_LCONTROL | VK_CONTROL | VK_SHIFT | VK_LSHIFT | VK_RSHIFT
        )
    {
        return None;
    }
    let scan = (scan_code & 0xFF) as u8;
    if scan != 0
        && !extended
        && !is_letter_or_digit(vk)
        && let Some(key) = punctuation_from_scan(scan)
    {
        return Some(key);
    }
    if scan == 0
        && let Some(key) = punctuation_from_vk(vk)
    {
        return Some(key);
    }
    use Key::*;
    let key = match (vk, extended) {
        (VK_SHIFT | VK_LSHIFT | VK_RSHIFT, _) => Shift,
        (VK_CONTROL | VK_LCONTROL, false) | (VK_RCONTROL, true) => Ctrl,
        (VK_MENU | VK_LMENU, false) => Alt,
        // `VK_RMENU` is AltGr on most layouts: never a trigger.
        (VK_LWIN | VK_RWIN, _) => Super,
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
        (VK_SNAPSHOT, _) => PrintScreen,
        (0x91, false) => ScrollLock,
        (0x13, false) => Pause,
        (0x5D, _) => Menu,
        (0xAF, _) => VolumeUp,
        (0xAE, _) => VolumeDown,
        (0xAD, _) => VolumeMute,
        (0xB3, _) => MediaPlayPause,
        (0xB0, _) => MediaNext,
        (0xB1, _) => MediaPrevious,
        (0xB2, _) => MediaStop,
        (0xA6, _) => BrowserBack,
        (0xA7, _) => BrowserForward,
        (0xA8, _) => BrowserRefresh,
        (0xAC, _) => BrowserHome,
        _ => return None,
    };
    Some(key)
}

/// Whether a `GetAsyncKeyState` "down" reading means the key was already held
/// before this event. Our own injected output also makes the system report the
/// key down; if both are true we cannot tell them apart, so treat it as a press.
pub(super) fn held_before(raw_down: bool, own_output: bool) -> bool {
    raw_down && !own_output
}

/// A physical Up passes when the system holds the event's own virtual key down
/// and our output does not hold that same virtual key.
pub(super) fn pass_up(system_down: bool, output_holds_vk: bool) -> bool {
    system_down && !output_holds_vk
}

/// A physical key: scan code and extended flag, or the virtual key when the
/// scan code is unavailable (0).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Physical {
    Scan { code: u8, extended: bool },
    Virtual(u16),
}

fn physical(vk: u16, extended: bool, scan_code: u32) -> Physical {
    // PrintScreen has two scan codes; pair both with each other and with its vk.
    if vk == VK_SNAPSHOT {
        return Physical::Virtual(vk);
    }
    let code = (scan_code & 0xFF) as u8;
    if code == 0 {
        Physical::Virtual(vk)
    } else {
        Physical::Scan { code, extended }
    }
}

/// Windows' longest keyboard repeat delay is about 1 s (`SPI_GETKEYBOARDDELAY`);
/// a Down more than 2 s after the last one is a new press after a lost Up.
const REPEAT_GAP_MS: u32 = 2_000;

#[derive(Debug, Clone, Copy)]
struct HeldKey {
    key: Key,
    last_down: u32,
}

/// Which physical keys this hook has already seen go down, and the trigger each
/// press resolved to.
#[derive(Debug, Default)]
pub(super) struct Keys {
    down: BTreeMap<Physical, HeldKey>,
}

impl Keys {
    /// Classify one keyboard hook event. `system_down` is `GetAsyncKeyState` for
    /// the event's virtual key before the callback updates it (the docs say the
    /// callback runs before the asynchronous state changes): a key already held
    /// when the hook is installed arrives as a repeat, not a press. `time` is
    /// `KBDLLHOOKSTRUCT.time`, wrapping milliseconds.
    pub fn event(
        &mut self,
        vk: u16,
        extended: bool,
        scan_code: u32,
        up: bool,
        system_down: bool,
        time: u32,
    ) -> KeyAction {
        if vk == VK_PACKET {
            return KeyAction::Ignore;
        }
        if scan_code & SYNTHETIC_SCAN != 0
            && matches!(
                vk,
                VK_LCONTROL | VK_CONTROL | VK_SHIFT | VK_LSHIFT | VK_RSHIFT
            )
        {
            return KeyAction::Ignore;
        }
        let id = physical(vk, extended, scan_code);
        if up {
            let key = match self.down.remove(&id) {
                Some(held) => held.key,
                None => match decode(vk, extended, scan_code) {
                    Some(key) => key,
                    None => return KeyAction::Ignore,
                },
            };
            if self.down.values().any(|held| held.key == key) {
                KeyAction::Repeat(key)
            } else {
                KeyAction::Release(key)
            }
        } else if self.down.contains_key(&id) {
            let elapsed = time.wrapping_sub(self.down[&id].last_down);
            if elapsed > REPEAT_GAP_MS {
                let key = decode(vk, extended, scan_code).unwrap_or(self.down[&id].key);
                self.down.insert(
                    id,
                    HeldKey {
                        key,
                        last_down: time,
                    },
                );
                KeyAction::Press(key)
            } else {
                let key = self.down[&id].key;
                if let Some(held) = self.down.get_mut(&id) {
                    held.last_down = time;
                }
                KeyAction::Repeat(key)
            }
        } else {
            let Some(key) = decode(vk, extended, scan_code) else {
                return KeyAction::Ignore;
            };
            let held = self.down.values().any(|other| other.key == key);
            self.down.insert(
                id,
                HeldKey {
                    key,
                    last_down: time,
                },
            );
            if system_down || held {
                KeyAction::Repeat(key)
            } else {
                KeyAction::Press(key)
            }
        }
    }

    /// Forget every held key, e.g. when the hook is removed: releases that happen
    /// while it is away are never seen.
    pub fn reset(&mut self) {
        self.down.clear();
    }
}
