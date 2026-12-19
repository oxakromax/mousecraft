//! Events exchanged between a platform backend and the [`crate::Engine`].
//!
//! Units and signs are the same on every platform; each backend converts:
//! - Wheel deltas are in hi-res units, 120 per notch (Windows `WHEEL_DELTA`,
//!   Linux `REL_WHEEL_HI_RES`). Positive vertical = scroll up (content moves down,
//!   "away from the user"); positive horizontal = scroll right.
//! - Linux backends also emit a classic `REL_WHEEL`/`REL_HWHEEL` notch each time the
//!   accumulated hi-res value crosses a multiple of 120.

use serde::de::value::{Error as ValueError, StrDeserializer};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// Monotonic time in microseconds since an arbitrary epoch chosen by the backend.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize,
)]
pub struct Timestamp(pub u64);

impl Timestamp {
    pub const fn from_micros(us: u64) -> Self {
        Self(us)
    }
    pub const fn from_millis(ms: u64) -> Self {
        Self(ms * 1000)
    }
    pub const fn as_micros(self) -> u64 {
        self.0
    }
    /// `self - earlier`, saturating at zero, in seconds.
    pub fn secs_since(self, earlier: Timestamp) -> f64 {
        self.0.saturating_sub(earlier.0) as f64 / 1_000_000.0
    }
    pub const fn plus_micros(self, us: u64) -> Self {
        Self(self.0 + us)
    }
}

/// Something that can be bound: a mouse button, a wheel direction or a key trigger.
///
/// Serialized as one string: `"left"`, `"back"`, `"wheel_up"`, `"extra1"`... and
/// `"key_"` plus the key's name for a key trigger (`"key_f13"`, `"key_digit1"`), so
/// it works as a TOML or JSON map key.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Button {
    Left,
    Right,
    Middle,
    /// Side button, usually "back" (Linux `BTN_SIDE`, Windows `XBUTTON1`).
    Back,
    /// Side button, usually "forward" (Linux `BTN_EXTRA`, Windows `XBUTTON2`).
    Forward,
    /// Linux `BTN_FORWARD`/`BTN_BACK`/`BTN_TASK`. Windows has no equivalent of any
    /// `Extra` button.
    Extra1,
    Extra2,
    Extra3,
    /// `Extra4..=Extra11` are Linux codes `0x118..=0x11f`, where the kernel's HID
    /// driver puts mouse buttons 9 to 16.
    Extra4,
    Extra5,
    Extra6,
    Extra7,
    Extra8,
    Extra9,
    Extra10,
    Extra11,
    /// One wheel notch (or partial notch on hi-res wheels) is treated as a press+release.
    WheelUp,
    WheelDown,
    WheelLeft,
    WheelRight,
    /// A key trigger: a keyboard key sent by a mouse button, as many gaming mice do.
    /// It is an input only; actions send keys with [`crate::Action::Keys`].
    /// Backends must not report keyboard autorepeat as new presses.
    Key(Key),
}

impl Button {
    /// Every button that is not a key trigger.
    pub const ALL: [Button; 20] = [
        Button::Left,
        Button::Right,
        Button::Middle,
        Button::Back,
        Button::Forward,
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
        Button::WheelUp,
        Button::WheelDown,
        Button::WheelLeft,
        Button::WheelRight,
    ];

    /// Number of distinct values, key triggers included.
    pub const COUNT: usize = Self::ALL.len() + Key::COUNT;

    /// Dense 0-based index, below [`Button::COUNT`]: the position in [`Button::ALL`],
    /// then the key triggers in [`Key::ALL`] order.
    pub const fn index(self) -> usize {
        match self {
            Button::Left => 0,
            Button::Right => 1,
            Button::Middle => 2,
            Button::Back => 3,
            Button::Forward => 4,
            Button::Extra1 => 5,
            Button::Extra2 => 6,
            Button::Extra3 => 7,
            Button::Extra4 => 8,
            Button::Extra5 => 9,
            Button::Extra6 => 10,
            Button::Extra7 => 11,
            Button::Extra8 => 12,
            Button::Extra9 => 13,
            Button::Extra10 => 14,
            Button::Extra11 => 15,
            Button::WheelUp => 16,
            Button::WheelDown => 17,
            Button::WheelLeft => 18,
            Button::WheelRight => 19,
            Button::Key(key) => Self::ALL.len() + key.index(),
        }
    }

    /// The name used in the config file and over IPC.
    pub const fn name(self) -> &'static str {
        match self {
            Button::Left => "left",
            Button::Right => "right",
            Button::Middle => "middle",
            Button::Back => "back",
            Button::Forward => "forward",
            Button::Extra1 => "extra1",
            Button::Extra2 => "extra2",
            Button::Extra3 => "extra3",
            Button::Extra4 => "extra4",
            Button::Extra5 => "extra5",
            Button::Extra6 => "extra6",
            Button::Extra7 => "extra7",
            Button::Extra8 => "extra8",
            Button::Extra9 => "extra9",
            Button::Extra10 => "extra10",
            Button::Extra11 => "extra11",
            Button::WheelUp => "wheel_up",
            Button::WheelDown => "wheel_down",
            Button::WheelLeft => "wheel_left",
            Button::WheelRight => "wheel_right",
            Button::Key(key) => KEY_BUTTON_NAMES[key.index()],
        }
    }

    pub const fn is_wheel(self) -> bool {
        matches!(
            self,
            Button::WheelUp | Button::WheelDown | Button::WheelLeft | Button::WheelRight
        )
    }

    pub const fn is_key(self) -> bool {
        matches!(self, Button::Key(_))
    }
}

/// `"key_"` + each key's serialized name, in [`Key::ALL`] order.
const KEY_BUTTON_NAMES: [&str; Key::COUNT] = [
    "key_ctrl",
    "key_shift",
    "key_alt",
    "key_super",
    "key_a",
    "key_b",
    "key_c",
    "key_d",
    "key_e",
    "key_f",
    "key_g",
    "key_h",
    "key_i",
    "key_j",
    "key_k",
    "key_l",
    "key_m",
    "key_n",
    "key_o",
    "key_p",
    "key_q",
    "key_r",
    "key_s",
    "key_t",
    "key_u",
    "key_v",
    "key_w",
    "key_x",
    "key_y",
    "key_z",
    "key_digit0",
    "key_digit1",
    "key_digit2",
    "key_digit3",
    "key_digit4",
    "key_digit5",
    "key_digit6",
    "key_digit7",
    "key_digit8",
    "key_digit9",
    "key_f1",
    "key_f2",
    "key_f3",
    "key_f4",
    "key_f5",
    "key_f6",
    "key_f7",
    "key_f8",
    "key_f9",
    "key_f10",
    "key_f11",
    "key_f12",
    "key_f13",
    "key_f14",
    "key_f15",
    "key_f16",
    "key_f17",
    "key_f18",
    "key_f19",
    "key_f20",
    "key_f21",
    "key_f22",
    "key_f23",
    "key_f24",
    "key_escape",
    "key_tab",
    "key_caps_lock",
    "key_space",
    "key_enter",
    "key_backspace",
    "key_delete",
    "key_insert",
    "key_home",
    "key_end",
    "key_page_up",
    "key_page_down",
    "key_up",
    "key_down",
    "key_left",
    "key_right",
    "key_print_screen",
    "key_scroll_lock",
    "key_pause",
    "key_menu",
    "key_minus",
    "key_equal",
    "key_left_bracket",
    "key_right_bracket",
    "key_backslash",
    "key_semicolon",
    "key_apostrophe",
    "key_grave",
    "key_comma",
    "key_period",
    "key_slash",
    "key_volume_up",
    "key_volume_down",
    "key_volume_mute",
    "key_media_play_pause",
    "key_media_next",
    "key_media_previous",
    "key_media_stop",
    "key_browser_back",
    "key_browser_forward",
    "key_browser_refresh",
    "key_browser_home",
];

impl Serialize for Button {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.name())
    }
}

impl<'de> Deserialize<'de> for Button {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct ButtonName;

        impl serde::de::Visitor<'_> for ButtonName {
            type Value = Button;

            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a button name such as \"back\", \"wheel_up\" or \"key_f13\"")
            }

            fn visit_str<E: serde::de::Error>(self, name: &str) -> Result<Button, E> {
                let button = match name.strip_prefix("key_") {
                    Some(key) => Key::deserialize(StrDeserializer::<ValueError>::new(key))
                        .ok()
                        .map(Button::Key),
                    None => Button::ALL.into_iter().find(|b| b.name() == name),
                };
                button.ok_or_else(|| E::custom(format_args!("unknown button name `{name}`")))
            }
        }

        deserializer.deserialize_str(ButtonName)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WheelAxis {
    Vertical,
    Horizontal,
}

/// What the backend reports. Pointer motion never reaches the engine: backends
/// forward it unchanged.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum InputEvent {
    /// A non-wheel button went down.
    ButtonDown(Button),
    /// A non-wheel button went up.
    ButtonUp(Button),
    /// The physical wheel moved `delta` hi-res units (see module docs for sign).
    Wheel { axis: WheelAxis, delta: i32 },
}

/// What the backend must inject.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum OutputEvent {
    /// Press or release a mouse button. Only `Left..=Extra11` are valid here.
    Button { button: Button, pressed: bool },
    /// Press or release a keyboard key.
    Key { key: Key, pressed: bool },
    /// Scroll by `delta` hi-res units (120 = one notch).
    Wheel { axis: WheelAxis, delta: i32 },
    /// Start a program detached from the daemon (no shell; argv[0] is the program).
    Spawn { argv: Vec<String> },
}

/// The window that has keyboard focus, as reported by the platform.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct AppInfo {
    /// Executable name without path, e.g. `"firefox"` or `"firefox.exe"`.
    pub process_name: String,
    /// Wayland app id / X11 WM_CLASS / Windows window class name.
    pub window_class: Option<String>,
    pub title: Option<String>,
}

/// Keyboard keys that bindings can send. Each backend maps these to its own codes
/// (Linux `KEY_*`, Windows `VK_*`). Serialized in snake_case: `"ctrl"`, `"f5"`,
/// `"browser_back"`, `"a"`, `"digit1"`...
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Key {
    // Modifiers (left-hand variants are sent).
    Ctrl,
    Shift,
    Alt,
    /// Windows key / Super / Meta.
    Super,
    // Letters
    A,
    B,
    C,
    D,
    E,
    F,
    G,
    H,
    I,
    J,
    K,
    L,
    M,
    N,
    O,
    P,
    Q,
    R,
    S,
    T,
    U,
    V,
    W,
    X,
    Y,
    Z,
    // Top-row digits
    Digit0,
    Digit1,
    Digit2,
    Digit3,
    Digit4,
    Digit5,
    Digit6,
    Digit7,
    Digit8,
    Digit9,
    // Function keys
    F1,
    F2,
    F3,
    F4,
    F5,
    F6,
    F7,
    F8,
    F9,
    F10,
    F11,
    F12,
    F13,
    F14,
    F15,
    F16,
    F17,
    F18,
    F19,
    F20,
    F21,
    F22,
    F23,
    F24,
    // Editing and navigation
    Escape,
    Tab,
    CapsLock,
    Space,
    Enter,
    Backspace,
    Delete,
    Insert,
    Home,
    End,
    PageUp,
    PageDown,
    Up,
    Down,
    Left,
    Right,
    PrintScreen,
    ScrollLock,
    Pause,
    Menu,
    // Punctuation (US layout positions)
    Minus,
    Equal,
    LeftBracket,
    RightBracket,
    Backslash,
    Semicolon,
    Apostrophe,
    Grave,
    Comma,
    Period,
    Slash,
    // Media and browser
    VolumeUp,
    VolumeDown,
    VolumeMute,
    MediaPlayPause,
    MediaNext,
    MediaPrevious,
    MediaStop,
    BrowserBack,
    BrowserForward,
    BrowserRefresh,
    BrowserHome,
}

impl Key {
    /// Every key variant in enum order.
    pub const COUNT: usize = 106;
    pub const ALL: [Key; Self::COUNT] = [
        Key::Ctrl,
        Key::Shift,
        Key::Alt,
        Key::Super,
        Key::A,
        Key::B,
        Key::C,
        Key::D,
        Key::E,
        Key::F,
        Key::G,
        Key::H,
        Key::I,
        Key::J,
        Key::K,
        Key::L,
        Key::M,
        Key::N,
        Key::O,
        Key::P,
        Key::Q,
        Key::R,
        Key::S,
        Key::T,
        Key::U,
        Key::V,
        Key::W,
        Key::X,
        Key::Y,
        Key::Z,
        Key::Digit0,
        Key::Digit1,
        Key::Digit2,
        Key::Digit3,
        Key::Digit4,
        Key::Digit5,
        Key::Digit6,
        Key::Digit7,
        Key::Digit8,
        Key::Digit9,
        Key::F1,
        Key::F2,
        Key::F3,
        Key::F4,
        Key::F5,
        Key::F6,
        Key::F7,
        Key::F8,
        Key::F9,
        Key::F10,
        Key::F11,
        Key::F12,
        Key::F13,
        Key::F14,
        Key::F15,
        Key::F16,
        Key::F17,
        Key::F18,
        Key::F19,
        Key::F20,
        Key::F21,
        Key::F22,
        Key::F23,
        Key::F24,
        Key::Escape,
        Key::Tab,
        Key::CapsLock,
        Key::Space,
        Key::Enter,
        Key::Backspace,
        Key::Delete,
        Key::Insert,
        Key::Home,
        Key::End,
        Key::PageUp,
        Key::PageDown,
        Key::Up,
        Key::Down,
        Key::Left,
        Key::Right,
        Key::PrintScreen,
        Key::ScrollLock,
        Key::Pause,
        Key::Menu,
        Key::Minus,
        Key::Equal,
        Key::LeftBracket,
        Key::RightBracket,
        Key::Backslash,
        Key::Semicolon,
        Key::Apostrophe,
        Key::Grave,
        Key::Comma,
        Key::Period,
        Key::Slash,
        Key::VolumeUp,
        Key::VolumeDown,
        Key::VolumeMute,
        Key::MediaPlayPause,
        Key::MediaNext,
        Key::MediaPrevious,
        Key::MediaStop,
        Key::BrowserBack,
        Key::BrowserForward,
        Key::BrowserRefresh,
        Key::BrowserHome,
    ];

    /// Dense 0-based index, below [`Key::COUNT`]: the position in [`Key::ALL`].
    pub const fn index(self) -> usize {
        self as usize
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    fn every_button() -> impl Iterator<Item = Button> {
        Button::ALL
            .into_iter()
            .chain(Key::ALL.into_iter().map(Button::Key))
    }

    #[test]
    fn indexes_are_dense_and_ordered() {
        for (i, key) in Key::ALL.into_iter().enumerate() {
            assert_eq!(key.index(), i);
        }
        let buttons: Vec<Button> = every_button().collect();
        assert_eq!(buttons.len(), Button::COUNT);
        for (i, button) in buttons.iter().enumerate() {
            assert_eq!(button.index(), i);
            assert_eq!(button.is_key(), i >= Button::ALL.len());
        }
        assert!(buttons.is_sorted());
        assert_eq!(Button::ALL.len(), 20);
    }

    #[test]
    fn names_roundtrip_as_json_values_and_map_keys() {
        for button in every_button() {
            let json = serde_json::to_string(&button).unwrap();
            assert_eq!(json, format!("\"{}\"", button.name()));
            assert_eq!(serde_json::from_str::<Button>(&json).unwrap(), button);
        }
        // Key trigger names are exactly the key's own serialized name.
        for key in Key::ALL {
            let name = serde_json::to_value(key).unwrap();
            assert_eq!(
                Button::Key(key).name(),
                format!("key_{}", name.as_str().unwrap())
            );
        }
        let map: BTreeMap<Button, Button> = [
            (Button::Extra11, Button::Key(Key::F13)),
            (Button::Key(Key::Digit1), Button::Extra4),
        ]
        .into();
        let json = serde_json::to_string(&map).unwrap();
        assert_eq!(json, r#"{"extra11":"key_f13","key_digit1":"extra4"}"#);
        assert_eq!(
            serde_json::from_str::<BTreeMap<Button, Button>>(&json).unwrap(),
            map
        );
        let text = toml::to_string(&map).unwrap();
        assert_eq!(text, "extra11 = \"key_f13\"\nkey_digit1 = \"extra4\"\n");
        assert_eq!(
            toml::from_str::<BTreeMap<Button, Button>>(&text).unwrap(),
            map
        );
    }

    #[test]
    fn unknown_names_are_reported() {
        for name in ["key_", "key_f99", "extra12", "f13", "Left"] {
            let error = serde_json::from_str::<Button>(&format!("\"{name}\"")).unwrap_err();
            assert!(
                error
                    .to_string()
                    .contains(&format!("unknown button name `{name}`")),
                "{error}"
            );
        }
    }
}
