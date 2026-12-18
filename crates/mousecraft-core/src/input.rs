//! Events exchanged between a platform backend and the [`crate::Engine`].
//!
//! Units and signs are the same on every platform; each backend converts:
//! - Wheel deltas are in hi-res units, 120 per notch (Windows `WHEEL_DELTA`,
//!   Linux `REL_WHEEL_HI_RES`). Positive vertical = scroll up (content moves down,
//!   "away from the user"); positive horizontal = scroll right.
//! - Linux backends also emit a classic `REL_WHEEL`/`REL_HWHEEL` notch each time the
//!   accumulated hi-res value crosses a multiple of 120.

use serde::{Deserialize, Serialize};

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

/// A physical mouse button or wheel direction that can be bound.
///
/// Serialized in snake_case: `"left"`, `"back"`, `"wheel_up"`, `"extra1"`...
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Button {
    Left,
    Right,
    Middle,
    /// Side button, usually "back" (Linux `BTN_SIDE`, Windows `XBUTTON1`).
    Back,
    /// Side button, usually "forward" (Linux `BTN_EXTRA`, Windows `XBUTTON2`).
    Forward,
    /// Linux `BTN_FORWARD`/`BTN_BACK`/`BTN_TASK`... Windows has no equivalent.
    Extra1,
    Extra2,
    Extra3,
    /// One wheel notch (or partial notch on hi-res wheels) is treated as a press+release.
    WheelUp,
    WheelDown,
    WheelLeft,
    WheelRight,
}

impl Button {
    pub const ALL: [Button; 12] = [
        Button::Left,
        Button::Right,
        Button::Middle,
        Button::Back,
        Button::Forward,
        Button::Extra1,
        Button::Extra2,
        Button::Extra3,
        Button::WheelUp,
        Button::WheelDown,
        Button::WheelLeft,
        Button::WheelRight,
    ];

    pub const fn is_wheel(self) -> bool {
        matches!(
            self,
            Button::WheelUp | Button::WheelDown | Button::WheelLeft | Button::WheelRight
        )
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
    /// Press or release a mouse button. Only `Left..=Extra3` are valid here.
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
    /// Every key variant in enum order (index matches the internal dispatch table).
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
}
