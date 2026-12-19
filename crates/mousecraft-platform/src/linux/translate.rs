//! Pure translations between Linux evdev events and mousecraft's input/output model.
//!
//! Everything in this module is deterministic and free of file descriptors so it can be
//! unit-tested without touching real input devices.

use std::time::Duration;

use evdev::{EventType, InputEvent, KeyCode, RelativeAxisCode, SynchronizationCode};
use mousecraft_core::{Button, Key, WheelAxis};

/// Physical mouse buttons understood by the engine: `BTN_LEFT` through `BTN_TASK`.
pub const POINTER_BUTTONS: [KeyCode; 8] = [
    KeyCode::BTN_LEFT,
    KeyCode::BTN_RIGHT,
    KeyCode::BTN_MIDDLE,
    KeyCode::BTN_SIDE,
    KeyCode::BTN_EXTRA,
    KeyCode::BTN_FORWARD,
    KeyCode::BTN_BACK,
    KeyCode::BTN_TASK,
];

pub const WHEEL_AXES: [RelativeAxisCode; 4] = [
    RelativeAxisCode::REL_WHEEL,
    RelativeAxisCode::REL_HWHEEL,
    RelativeAxisCode::REL_WHEEL_HI_RES,
    RelativeAxisCode::REL_HWHEEL_HI_RES,
];

/// Mouse buttons 9 to 16, where the kernel's HID driver maps them: `Extra4` through
/// `Extra11`, codes without a name in `BTN_MISC` style.
pub const EXTRA_BUTTONS: [KeyCode; 8] = [
    KeyCode(0x118),
    KeyCode(0x119),
    KeyCode(0x11a),
    KeyCode(0x11b),
    KeyCode(0x11c),
    KeyCode(0x11d),
    KeyCode(0x11e),
    KeyCode(0x11f),
];

/// Names starting with this prefix belong to mousecraft's own uinput devices.
pub const VIRTUAL_PREFIX: &str = "mousecraft:";

/// Map a Linux key code to a mousecraft button, if it is one of the pointer buttons.
pub fn button_from_evdev(code: u16) -> Option<Button> {
    match code {
        c if c == KeyCode::BTN_LEFT.0 => Some(Button::Left),
        c if c == KeyCode::BTN_RIGHT.0 => Some(Button::Right),
        c if c == KeyCode::BTN_MIDDLE.0 => Some(Button::Middle),
        c if c == KeyCode::BTN_SIDE.0 => Some(Button::Back),
        c if c == KeyCode::BTN_EXTRA.0 => Some(Button::Forward),
        c if c == KeyCode::BTN_FORWARD.0 => Some(Button::Extra1),
        c if c == KeyCode::BTN_BACK.0 => Some(Button::Extra2),
        c if c == KeyCode::BTN_TASK.0 => Some(Button::Extra3),
        0x118 => Some(Button::Extra4),
        0x119 => Some(Button::Extra5),
        0x11a => Some(Button::Extra6),
        0x11b => Some(Button::Extra7),
        0x11c => Some(Button::Extra8),
        0x11d => Some(Button::Extra9),
        0x11e => Some(Button::Extra10),
        0x11f => Some(Button::Extra11),
        _ => None,
    }
}

/// Map a mousecraft button (Left..=Extra11) back to its Linux key code.
pub fn button_to_evdev(button: Button) -> Option<KeyCode> {
    match button {
        Button::Left => Some(KeyCode::BTN_LEFT),
        Button::Right => Some(KeyCode::BTN_RIGHT),
        Button::Middle => Some(KeyCode::BTN_MIDDLE),
        Button::Back => Some(KeyCode::BTN_SIDE),
        Button::Forward => Some(KeyCode::BTN_EXTRA),
        Button::Extra1 => Some(KeyCode::BTN_FORWARD),
        Button::Extra2 => Some(KeyCode::BTN_BACK),
        Button::Extra3 => Some(KeyCode::BTN_TASK),
        Button::Extra4 => Some(EXTRA_BUTTONS[0]),
        Button::Extra5 => Some(EXTRA_BUTTONS[1]),
        Button::Extra6 => Some(EXTRA_BUTTONS[2]),
        Button::Extra7 => Some(EXTRA_BUTTONS[3]),
        Button::Extra8 => Some(EXTRA_BUTTONS[4]),
        Button::Extra9 => Some(EXTRA_BUTTONS[5]),
        Button::Extra10 => Some(EXTRA_BUTTONS[6]),
        Button::Extra11 => Some(EXTRA_BUTTONS[7]),
        Button::WheelUp
        | Button::WheelDown
        | Button::WheelLeft
        | Button::WheelRight
        | Button::Key(_) => None,
    }
}

/// Map a keyboard code to the [`Key`] a key trigger is bound to. Both modifiers of a
/// pair give the same [`Key`]: side buttons may send either one. Mouse buttons and
/// codes without a [`Key`] give `None`.
pub fn key_from_evdev(code: u16) -> Option<Key> {
    let code = match KeyCode(code) {
        KeyCode::KEY_RIGHTCTRL => KeyCode::KEY_LEFTCTRL,
        KeyCode::KEY_RIGHTSHIFT => KeyCode::KEY_LEFTSHIFT,
        KeyCode::KEY_RIGHTALT => KeyCode::KEY_LEFTALT,
        KeyCode::KEY_RIGHTMETA => KeyCode::KEY_LEFTMETA,
        code => code,
    };
    Key::ALL.into_iter().find(|key| key_to_evdev(*key) == code)
}

/// Map a relative axis code to its wheel axis and whether it is a hi-res axis.
pub fn wheel_axis_from_rel(code: u16) -> Option<(WheelAxis, bool)> {
    match code {
        c if c == RelativeAxisCode::REL_WHEEL.0 => Some((WheelAxis::Vertical, false)),
        c if c == RelativeAxisCode::REL_WHEEL_HI_RES.0 => Some((WheelAxis::Vertical, true)),
        c if c == RelativeAxisCode::REL_HWHEEL.0 => Some((WheelAxis::Horizontal, false)),
        c if c == RelativeAxisCode::REL_HWHEEL_HI_RES.0 => Some((WheelAxis::Horizontal, true)),
        _ => None,
    }
}

/// How a wheel event in a frame should be handled. A hi-res wheel sends both a
/// hi-res event and a matching classic low-res event in the same frame; only the
/// hi-res value goes to the engine, and the low-res event is dropped when it is
/// consumed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WheelRole {
    HiRes(WheelAxis),
    PairedLowRes(WheelAxis),
    ClassicLowRes(WheelAxis),
    Other,
}

fn wheel_axis_index(axis: WheelAxis) -> usize {
    match axis {
        WheelAxis::Vertical => 0,
        WheelAxis::Horizontal => 1,
    }
}

/// Classify each event of a frame for wheel input handling.
pub fn classify_wheel_events(frame: &[InputEvent]) -> Vec<WheelRole> {
    let mut has_hi = [false; 2];
    for event in frame {
        if event.event_type() == EventType::RELATIVE
            && let Some((axis, true)) = wheel_axis_from_rel(event.code())
        {
            has_hi[wheel_axis_index(axis)] = true;
        }
    }
    frame
        .iter()
        .map(|event| {
            if event.event_type() != EventType::RELATIVE {
                return WheelRole::Other;
            }
            match wheel_axis_from_rel(event.code()) {
                Some((axis, true)) => WheelRole::HiRes(axis),
                Some((axis, false)) if has_hi[wheel_axis_index(axis)] => {
                    WheelRole::PairedLowRes(axis)
                }
                Some((axis, false)) => WheelRole::ClassicLowRes(axis),
                None => WheelRole::Other,
            }
        })
        .collect()
}

/// A classic wheel event (`REL_WHEEL`/`REL_HWHEEL` value, usually ±1) expressed in
/// hi-res units (120 per notch).
pub fn classic_wheel_delta(value: i32) -> i32 {
    value.saturating_mul(120)
}

pub fn hi_res_rel(axis: WheelAxis) -> RelativeAxisCode {
    match axis {
        WheelAxis::Vertical => RelativeAxisCode::REL_WHEEL_HI_RES,
        WheelAxis::Horizontal => RelativeAxisCode::REL_HWHEEL_HI_RES,
    }
}

pub fn low_res_rel(axis: WheelAxis) -> RelativeAxisCode {
    match axis {
        WheelAxis::Vertical => RelativeAxisCode::REL_WHEEL,
        WheelAxis::Horizontal => RelativeAxisCode::REL_HWHEEL,
    }
}

pub fn is_syn_report(event: &InputEvent) -> bool {
    event.event_type() == EventType::SYNCHRONIZATION
        && event.code() == SynchronizationCode::SYN_REPORT.0
}

/// Split a stream of evdev events into SYN_REPORT-terminated frames.
#[derive(Debug, Default)]
pub struct FrameSplitter {
    pending: Vec<InputEvent>,
}

impl FrameSplitter {
    pub fn new() -> Self {
        Self::default()
    }

    /// Drop a partial frame (after SYN_DROPPED).
    pub fn clear(&mut self) {
        self.pending.clear();
    }

    /// Add events read from one `read(2)` and return any frames that are now complete.
    /// The final SYN_REPORT is kept as the last event of each returned frame.
    pub fn push(&mut self, events: impl IntoIterator<Item = InputEvent>) -> Vec<Vec<InputEvent>> {
        let mut frames = Vec::new();
        for event in events {
            self.pending.push(event);
            if is_syn_report(&event) {
                frames.push(std::mem::take(&mut self.pending));
            }
        }
        frames
    }
}

/// Persistent per-device (per-clone) accumulator that turns hi-res wheel output into
/// classic `REL_WHEEL`/`REL_HWHEEL` notches.
#[derive(Debug, Default, Clone)]
pub struct WheelOutputAcc {
    rem: [i32; 2],
}

/// Maximum classic notches emitted in one REL_WHEEL/REL_HWHEEL event.
pub const MAX_WHEEL_NOTCHES: i32 = 32;

impl WheelOutputAcc {
    fn index(axis: WheelAxis) -> usize {
        match axis {
            WheelAxis::Vertical => 0,
            WheelAxis::Horizontal => 1,
        }
    }

    /// Feed `delta` hi-res units for `axis`; returns the single classic
    /// REL_WHEEL/REL_HWHEEL value to emit (clamped to ±32), or 0 for no event.
    pub fn push(&mut self, axis: WheelAxis, delta: i32) -> i32 {
        let idx = Self::index(axis);
        let total = i64::from(self.rem[idx]) + i64::from(delta);
        let notches = total / 120;
        self.rem[idx] = (total % 120) as i32;
        notches.clamp(i64::from(-MAX_WHEEL_NOTCHES), i64::from(MAX_WHEEL_NOTCHES)) as i32
    }
}

/// Whether a device name belongs to one of our own virtual devices.
pub fn is_own_virtual_name(name: &str) -> bool {
    name.starts_with(VIRTUAL_PREFIX)
}

/// Synthetic capability/property set used by the eligibility rule.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DeviceTraits {
    pub udev_mouse: bool,
    /// udev `ID_INPUT_KEYBOARD=1`: a real keyboard or a combined mouse node.
    pub udev_keyboard: bool,
    /// udev `MOUSECRAFT_MOUSE=1`, set by our rule for known combined mice.
    pub allowed_combined: bool,
    /// udev `MOUSECRAFT_MOUSE_KEYS=1`, set by our rule for the keyboard interfaces of
    /// known gaming mice.
    pub mouse_keys: bool,
    /// REL_X, REL_Y and BTN_LEFT are all present.
    pub relative_pointer: bool,
    /// Any of ABS_X, ABS_Y or ABS_MT_*.
    pub abs_position: bool,
    pub direct: bool,
    pub buttonpad: bool,
    pub semi_mt: bool,
    pub top_button_pad: bool,
}

/// Outcome of the eligibility rule.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Eligibility {
    Eligible,
    /// The separate keyboard interface of a gaming mouse.
    KeyNode,
    /// A mouse that also reports as a keyboard and is not on the allow list.
    CombinedNotAllowed,
    NotAMouse,
}

/// Decide whether the backend may grab this device at all, before asking `wants_device`.
///
/// Only relative pointing devices that udev classifies as mice are ever grabbed.
/// Absolute pointers, touchpads and tablets are left to the desktop. A node that is also
/// a keyboard needs `MOUSECRAFT_MOUSE=1`, so keystrokes of real keyboards stay unreadable.
/// The one other kind of node is a keyboard that the udev rule marks as part of a
/// mouse (`MOUSECRAFT_MOUSE_KEYS=1`) and that is not itself a mouse.
pub fn device_eligibility(traits: DeviceTraits) -> Eligibility {
    let mouse = traits.udev_mouse
        && traits.relative_pointer
        && !traits.abs_position
        && !traits.direct
        && !traits.buttonpad
        && !traits.semi_mt
        && !traits.top_button_pad;
    if mouse && (!traits.udev_keyboard || traits.allowed_combined) {
        Eligibility::Eligible
    } else if traits.udev_keyboard && traits.mouse_keys && !traits.udev_mouse {
        Eligibility::KeyNode
    } else if mouse {
        Eligibility::CombinedNotAllowed
    } else {
        Eligibility::NotAMouse
    }
}

/// Longest device name evdev's uinput builder accepts without panicking.
pub const MAX_UINPUT_NAME: usize = 78;

/// Name of the clone of `source`, truncated at a char boundary to fit uinput.
pub fn clone_name(source: &str) -> String {
    let mut name = format!("{VIRTUAL_PREFIX} {source}");
    let mut end = name.len().min(MAX_UINPUT_NAME);
    while !name.is_char_boundary(end) {
        end -= 1;
    }
    name.truncate(end);
    name
}

/// Exponential backoff: `initial`, doubling up to `max`.
#[derive(Debug, Clone, Copy)]
pub struct Backoff {
    initial: Duration,
    max: Duration,
    next: Duration,
}

impl Backoff {
    pub fn new(initial: Duration, max: Duration) -> Self {
        Self {
            initial,
            max,
            next: initial,
        }
    }

    /// The delay to wait now; the following one is twice as long.
    pub fn next_delay(&mut self) -> Duration {
        let delay = self.next;
        self.next = (delay * 2).min(self.max);
        delay
    }

    pub fn reset(&mut self) {
        self.next = self.initial;
    }
}

/// Map a mousecraft [`Key`] to its Linux `KEY_*` code.
pub fn key_to_evdev(key: Key) -> KeyCode {
    use Key::*;
    match key {
        Ctrl => KeyCode::KEY_LEFTCTRL,
        Shift => KeyCode::KEY_LEFTSHIFT,
        Alt => KeyCode::KEY_LEFTALT,
        Super => KeyCode::KEY_LEFTMETA,

        A => KeyCode::KEY_A,
        B => KeyCode::KEY_B,
        C => KeyCode::KEY_C,
        D => KeyCode::KEY_D,
        E => KeyCode::KEY_E,
        F => KeyCode::KEY_F,
        G => KeyCode::KEY_G,
        H => KeyCode::KEY_H,
        I => KeyCode::KEY_I,
        J => KeyCode::KEY_J,
        K => KeyCode::KEY_K,
        L => KeyCode::KEY_L,
        M => KeyCode::KEY_M,
        N => KeyCode::KEY_N,
        O => KeyCode::KEY_O,
        P => KeyCode::KEY_P,
        Q => KeyCode::KEY_Q,
        R => KeyCode::KEY_R,
        S => KeyCode::KEY_S,
        T => KeyCode::KEY_T,
        U => KeyCode::KEY_U,
        V => KeyCode::KEY_V,
        W => KeyCode::KEY_W,
        X => KeyCode::KEY_X,
        Y => KeyCode::KEY_Y,
        Z => KeyCode::KEY_Z,

        Digit0 => KeyCode::KEY_0,
        Digit1 => KeyCode::KEY_1,
        Digit2 => KeyCode::KEY_2,
        Digit3 => KeyCode::KEY_3,
        Digit4 => KeyCode::KEY_4,
        Digit5 => KeyCode::KEY_5,
        Digit6 => KeyCode::KEY_6,
        Digit7 => KeyCode::KEY_7,
        Digit8 => KeyCode::KEY_8,
        Digit9 => KeyCode::KEY_9,

        F1 => KeyCode::KEY_F1,
        F2 => KeyCode::KEY_F2,
        F3 => KeyCode::KEY_F3,
        F4 => KeyCode::KEY_F4,
        F5 => KeyCode::KEY_F5,
        F6 => KeyCode::KEY_F6,
        F7 => KeyCode::KEY_F7,
        F8 => KeyCode::KEY_F8,
        F9 => KeyCode::KEY_F9,
        F10 => KeyCode::KEY_F10,
        F11 => KeyCode::KEY_F11,
        F12 => KeyCode::KEY_F12,
        F13 => KeyCode::KEY_F13,
        F14 => KeyCode::KEY_F14,
        F15 => KeyCode::KEY_F15,
        F16 => KeyCode::KEY_F16,
        F17 => KeyCode::KEY_F17,
        F18 => KeyCode::KEY_F18,
        F19 => KeyCode::KEY_F19,
        F20 => KeyCode::KEY_F20,
        F21 => KeyCode::KEY_F21,
        F22 => KeyCode::KEY_F22,
        F23 => KeyCode::KEY_F23,
        F24 => KeyCode::KEY_F24,

        Escape => KeyCode::KEY_ESC,
        Tab => KeyCode::KEY_TAB,
        CapsLock => KeyCode::KEY_CAPSLOCK,
        Space => KeyCode::KEY_SPACE,
        Enter => KeyCode::KEY_ENTER,
        Backspace => KeyCode::KEY_BACKSPACE,
        Delete => KeyCode::KEY_DELETE,
        Insert => KeyCode::KEY_INSERT,
        Home => KeyCode::KEY_HOME,
        End => KeyCode::KEY_END,
        PageUp => KeyCode::KEY_PAGEUP,
        PageDown => KeyCode::KEY_PAGEDOWN,
        Up => KeyCode::KEY_UP,
        Down => KeyCode::KEY_DOWN,
        Left => KeyCode::KEY_LEFT,
        Right => KeyCode::KEY_RIGHT,
        PrintScreen => KeyCode::KEY_SYSRQ,
        ScrollLock => KeyCode::KEY_SCROLLLOCK,
        Pause => KeyCode::KEY_PAUSE,
        Menu => KeyCode::KEY_COMPOSE,

        Minus => KeyCode::KEY_MINUS,
        Equal => KeyCode::KEY_EQUAL,
        LeftBracket => KeyCode::KEY_LEFTBRACE,
        RightBracket => KeyCode::KEY_RIGHTBRACE,
        Backslash => KeyCode::KEY_BACKSLASH,
        Semicolon => KeyCode::KEY_SEMICOLON,
        Apostrophe => KeyCode::KEY_APOSTROPHE,
        Grave => KeyCode::KEY_GRAVE,
        Comma => KeyCode::KEY_COMMA,
        Period => KeyCode::KEY_DOT,
        Slash => KeyCode::KEY_SLASH,

        VolumeUp => KeyCode::KEY_VOLUMEUP,
        VolumeDown => KeyCode::KEY_VOLUMEDOWN,
        VolumeMute => KeyCode::KEY_MUTE,
        MediaPlayPause => KeyCode::KEY_PLAYPAUSE,
        MediaNext => KeyCode::KEY_NEXTSONG,
        MediaPrevious => KeyCode::KEY_PREVIOUSSONG,
        MediaStop => KeyCode::KEY_STOPCD,
        BrowserBack => KeyCode::KEY_BACK,
        BrowserForward => KeyCode::KEY_FORWARD,
        BrowserRefresh => KeyCode::KEY_REFRESH,
        BrowserHome => KeyCode::KEY_HOMEPAGE,
    }
}

/// Every mapped key code, for setting up the virtual keyboard capabilities.
pub fn all_evdev_keys() -> Vec<KeyCode> {
    use Key::*;
    [
        Ctrl,
        Shift,
        Alt,
        Super,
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
    ]
    .into_iter()
    .map(key_to_evdev)
    .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key_event(code: KeyCode, value: i32) -> InputEvent {
        InputEvent::new(EventType::KEY.0, code.0, value)
    }

    fn rel_event(code: RelativeAxisCode, value: i32) -> InputEvent {
        InputEvent::new(EventType::RELATIVE.0, code.0, value)
    }

    fn syn_report() -> InputEvent {
        InputEvent::new(
            EventType::SYNCHRONIZATION.0,
            SynchronizationCode::SYN_REPORT.0,
            0,
        )
    }

    #[test]
    fn button_translation_roundtrips() {
        for (code, button) in [
            (KeyCode::BTN_LEFT, Button::Left),
            (KeyCode::BTN_RIGHT, Button::Right),
            (KeyCode::BTN_MIDDLE, Button::Middle),
            (KeyCode::BTN_SIDE, Button::Back),
            (KeyCode::BTN_EXTRA, Button::Forward),
            (KeyCode::BTN_FORWARD, Button::Extra1),
            (KeyCode::BTN_BACK, Button::Extra2),
            (KeyCode::BTN_TASK, Button::Extra3),
            (KeyCode(0x118), Button::Extra4),
            (KeyCode(0x11f), Button::Extra11),
        ] {
            assert_eq!(button_from_evdev(code.0), Some(button));
            assert_eq!(button_to_evdev(button), Some(code));
        }
        assert_eq!(button_from_evdev(KeyCode::KEY_A.0), None);
        assert_eq!(button_to_evdev(Button::WheelUp), None);
        assert_eq!(button_to_evdev(Button::Key(Key::F13)), None);
    }

    #[test]
    fn key_triggers_map_every_key_and_both_modifiers() {
        for key in Key::ALL {
            assert_eq!(key_from_evdev(key_to_evdev(key).0), Some(key));
        }
        for (code, key) in [
            (KeyCode::KEY_RIGHTCTRL, Key::Ctrl),
            (KeyCode::KEY_RIGHTSHIFT, Key::Shift),
            (KeyCode::KEY_RIGHTALT, Key::Alt),
            (KeyCode::KEY_RIGHTMETA, Key::Super),
        ] {
            assert_eq!(key_from_evdev(code.0), Some(key));
        }
        for code in POINTER_BUTTONS.into_iter().chain(EXTRA_BUTTONS) {
            assert_eq!(key_from_evdev(code.0), None);
        }
    }

    #[test]
    fn wheel_translation() {
        assert_eq!(
            wheel_axis_from_rel(RelativeAxisCode::REL_WHEEL.0),
            Some((WheelAxis::Vertical, false))
        );
        assert_eq!(
            wheel_axis_from_rel(RelativeAxisCode::REL_WHEEL_HI_RES.0),
            Some((WheelAxis::Vertical, true))
        );
        assert_eq!(
            wheel_axis_from_rel(RelativeAxisCode::REL_HWHEEL.0),
            Some((WheelAxis::Horizontal, false))
        );
        assert_eq!(
            wheel_axis_from_rel(RelativeAxisCode::REL_HWHEEL_HI_RES.0),
            Some((WheelAxis::Horizontal, true))
        );
        assert_eq!(wheel_axis_from_rel(RelativeAxisCode::REL_X.0), None);
        assert_eq!(classic_wheel_delta(1), 120);
        assert_eq!(classic_wheel_delta(-2), -240);
        assert_eq!(classic_wheel_delta(0), 0);
    }

    #[test]
    fn key_translation_covers_every_key_uniquely() {
        let keys = all_evdev_keys();
        let unique: std::collections::BTreeSet<u16> = keys.iter().map(|k| k.0).collect();
        assert_eq!(unique.len(), keys.len());
        assert_eq!(key_to_evdev(Key::A), KeyCode::KEY_A);
        assert_eq!(key_to_evdev(Key::Digit1), KeyCode::KEY_1);
        assert_eq!(key_to_evdev(Key::Ctrl), KeyCode::KEY_LEFTCTRL);
        assert_eq!(key_to_evdev(Key::Menu), KeyCode::KEY_COMPOSE);
        assert_eq!(key_to_evdev(Key::MediaPlayPause), KeyCode::KEY_PLAYPAUSE);
    }

    #[test]
    fn wheel_events_pair_hires_with_lowres_per_axis() {
        let hi_v = rel_event(RelativeAxisCode::REL_WHEEL_HI_RES, 120);
        let lo_v = rel_event(RelativeAxisCode::REL_WHEEL, 1);
        let hi_h = rel_event(RelativeAxisCode::REL_HWHEEL_HI_RES, 60);
        let lo_h = rel_event(RelativeAxisCode::REL_HWHEEL, -1);

        let frame = [
            hi_v,
            lo_v,
            hi_h,
            lo_h,
            rel_event(RelativeAxisCode::REL_X, 1),
        ];
        assert_eq!(
            classify_wheel_events(&frame),
            vec![
                WheelRole::HiRes(WheelAxis::Vertical),
                WheelRole::PairedLowRes(WheelAxis::Vertical),
                WheelRole::HiRes(WheelAxis::Horizontal),
                WheelRole::PairedLowRes(WheelAxis::Horizontal),
                WheelRole::Other,
            ]
        );

        // Pairing does not depend on event order inside the frame.
        let frame = [lo_v, hi_v];
        assert_eq!(
            classify_wheel_events(&frame),
            vec![
                WheelRole::PairedLowRes(WheelAxis::Vertical),
                WheelRole::HiRes(WheelAxis::Vertical),
            ]
        );

        // A low-res event without a hi-res partner comes from a classic wheel.
        let frame = [lo_v, hi_h];
        assert_eq!(
            classify_wheel_events(&frame),
            vec![
                WheelRole::ClassicLowRes(WheelAxis::Vertical),
                WheelRole::HiRes(WheelAxis::Horizontal),
            ]
        );
    }

    #[test]
    fn frame_splitter_preserves_syn_framing() {
        let mut splitter = FrameSplitter::new();
        let a = rel_event(RelativeAxisCode::REL_X, 5);
        assert!(splitter.push([a]).is_empty());
        let b = rel_event(RelativeAxisCode::REL_Y, -2);
        let frames = splitter.push([b, syn_report()]);
        assert_eq!(frames.len(), 1);
        assert_eq!(frames[0], vec![a, b, syn_report()]);

        let c = key_event(KeyCode::BTN_LEFT, 1);
        let d = key_event(KeyCode::BTN_LEFT, 0);
        let frames = splitter.push([c, syn_report(), d, syn_report()]);
        assert_eq!(frames.len(), 2);
        assert_eq!(frames[0], vec![c, syn_report()]);
        assert_eq!(frames[1], vec![d, syn_report()]);
    }

    #[test]
    fn wheel_output_accumulates_and_crosses_notches() {
        let mut acc = WheelOutputAcc::default();
        assert_eq!(acc.push(WheelAxis::Vertical, 60), 0);
        assert_eq!(acc.push(WheelAxis::Vertical, 60), 1);
        assert_eq!(acc.push(WheelAxis::Vertical, 40), 0);
        assert_eq!(acc.push(WheelAxis::Vertical, 30), 0);
        assert_eq!(acc.push(WheelAxis::Vertical, 50), 1);
        // Remaining 0.

        assert_eq!(acc.push(WheelAxis::Horizontal, -60), 0);
        assert_eq!(acc.push(WheelAxis::Horizontal, -60), -1);
        assert_eq!(acc.push(WheelAxis::Horizontal, -1), 0);
        assert_eq!(acc.push(WheelAxis::Horizontal, -119), -1);
        // Vertical and horizontal accumulators are independent.
        assert_eq!(acc.push(WheelAxis::Vertical, 120), 1);
        assert_eq!(acc.push(WheelAxis::Vertical, 240), 2);
        // A single frame is clamped to ±32 notches.
        assert_eq!(acc.push(WheelAxis::Vertical, 120 * 100), 32);
        assert_eq!(acc.push(WheelAxis::Vertical, -120 * 100), -32);
    }

    #[test]
    fn eligibility_requires_relative_udev_mouse() {
        let mouse = DeviceTraits {
            udev_mouse: true,
            relative_pointer: true,
            ..Default::default()
        };
        assert_eq!(device_eligibility(mouse), Eligibility::Eligible);
        for excluded in [
            DeviceTraits {
                udev_mouse: false,
                ..mouse
            },
            DeviceTraits {
                relative_pointer: false,
                ..mouse
            },
            DeviceTraits {
                abs_position: true,
                ..mouse
            },
            DeviceTraits {
                direct: true,
                ..mouse
            },
            DeviceTraits {
                buttonpad: true,
                ..mouse
            },
            DeviceTraits {
                semi_mt: true,
                ..mouse
            },
            DeviceTraits {
                top_button_pad: true,
                ..mouse
            },
        ] {
            assert_eq!(device_eligibility(excluded), Eligibility::NotAMouse);
        }
        let combined = DeviceTraits {
            udev_keyboard: true,
            ..mouse
        };
        assert_eq!(
            device_eligibility(combined),
            Eligibility::CombinedNotAllowed
        );
        assert_eq!(
            device_eligibility(DeviceTraits {
                allowed_combined: true,
                ..combined
            }),
            Eligibility::Eligible
        );
        let keyboard = DeviceTraits {
            udev_keyboard: true,
            mouse_keys: true,
            ..Default::default()
        };
        assert_eq!(device_eligibility(keyboard), Eligibility::KeyNode);
        for ignored in [
            DeviceTraits {
                mouse_keys: false,
                ..keyboard
            },
            DeviceTraits {
                udev_keyboard: false,
                ..keyboard
            },
        ] {
            assert_eq!(device_eligibility(ignored), Eligibility::NotAMouse);
        }
    }

    #[test]
    fn clone_name_is_truncated_at_a_char_boundary() {
        assert_eq!(clone_name("Mouse"), "mousecraft: Mouse");
        for source in ["x".repeat(200), "é".repeat(100), "€".repeat(100)] {
            let name = clone_name(&source);
            assert!(name.len() <= MAX_UINPUT_NAME && name.len() > MAX_UINPUT_NAME - 4);
            assert!(is_own_virtual_name(&name));
        }
    }

    #[test]
    fn backoff_doubles_up_to_the_maximum_and_resets() {
        let secs = Duration::from_secs;
        let mut backoff = Backoff::new(secs(1), secs(60));
        let delays: Vec<u64> = (0..8).map(|_| backoff.next_delay().as_secs()).collect();
        assert_eq!(delays, [1, 2, 4, 8, 16, 32, 60, 60]);
        backoff.reset();
        assert_eq!(backoff.next_delay(), secs(1));
    }
}
