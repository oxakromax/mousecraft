//! View-model of the settings window. No GPUI here: everything is unit-testable.
//!
//! Nothing in this module calls `Config::validate` or other logic that lives in
//! `mousecraft-core`; [`Editor::problems`] only covers what this UI can produce.

use std::collections::BTreeMap;

use mousecraft_core::config::{
    Action, AppMatch, KeyMode, MAX_LAYERS, ScrollDirection, ScrollMode, SequenceStep,
};
use mousecraft_core::{Button, Config, Key, Layer, Profile};

/// What the action dropdown offers. `Unset` removes the binding (so layer 1 or
/// the Default profile can provide one); `PassThrough` is `Action::Default`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActionKind {
    Unset,
    PassThrough,
    Disabled,
    Button,
    DoubleClick,
    Keys,
    Scroll,
    LayerHold,
    LayerToggle,
    LayerNext,
    Run,
    Sequence,
}

impl ActionKind {
    pub const ALL: [ActionKind; 12] = [
        ActionKind::Unset,
        ActionKind::PassThrough,
        ActionKind::Disabled,
        ActionKind::Button,
        ActionKind::DoubleClick,
        ActionKind::Keys,
        ActionKind::Scroll,
        ActionKind::LayerHold,
        ActionKind::LayerToggle,
        ActionKind::LayerNext,
        ActionKind::Run,
        ActionKind::Sequence,
    ];

    pub fn of(action: Option<&Action>) -> Self {
        match action {
            None => Self::Unset,
            Some(Action::Default) => Self::PassThrough,
            Some(Action::Disabled) => Self::Disabled,
            Some(Action::Button { .. }) => Self::Button,
            Some(Action::DoubleClick { .. }) => Self::DoubleClick,
            Some(Action::Keys { .. }) => Self::Keys,
            Some(Action::Scroll { .. }) => Self::Scroll,
            Some(Action::LayerHold { .. }) => Self::LayerHold,
            Some(Action::LayerToggle { .. }) => Self::LayerToggle,
            Some(Action::LayerNext) => Self::LayerNext,
            Some(Action::Run { .. }) => Self::Run,
            Some(Action::Sequence { .. }) => Self::Sequence,
        }
    }

    /// A freshly chosen action. `layers` is the profile's layer count.
    pub fn build(self, button: Button, layers: usize) -> Option<Action> {
        let target = if button.is_wheel() {
            Button::Middle
        } else {
            button
        };
        let layer = 2.min(layers.max(1));
        Some(match self {
            Self::Unset => return None,
            Self::PassThrough => Action::Default,
            Self::Disabled => Action::Disabled,
            Self::Button => Action::Button { button: target },
            Self::DoubleClick => Action::DoubleClick { button: target },
            Self::Keys => Action::Keys {
                keys: vec![],
                mode: KeyMode::Tap,
            },
            Self::Scroll => default_scroll(if button == Button::Forward {
                ScrollDirection::Up
            } else {
                ScrollDirection::Down
            }),
            Self::LayerHold => Action::LayerHold { layer },
            Self::LayerToggle => Action::LayerToggle { layer },
            Self::LayerNext => Action::LayerNext,
            Self::Run => Action::Run { argv: vec![] },
            Self::Sequence => Action::Sequence {
                steps: vec![SequenceStep::Keys { keys: vec![] }],
            },
        })
    }
}

/// Same defaults as the serde ones in `mousecraft-core`.
pub fn default_scroll(direction: ScrollDirection) -> Action {
    Action::Scroll {
        direction,
        mode: ScrollMode::Smooth,
        speed: 30.0,
        max_speed: 90.0,
        acceleration: 60.0,
        inertia_ms: 0,
        rate_hz: 240,
        steps: 3,
        repeat_ms: 0,
    }
}

/// Numeric fields of `Action::Scroll`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ScrollField {
    Speed,
    MaxSpeed,
    Acceleration,
    Inertia,
    Rate,
    Steps,
    Repeat,
}

impl ScrollField {
    /// (min, max, step) offered by the sliders, inside what validation accepts.
    pub fn range(self) -> (f32, f32, f32) {
        match self {
            Self::Speed => (1.0, 100.0, 1.0),
            Self::MaxSpeed => (1.0, 300.0, 1.0),
            Self::Acceleration => (0.0, 300.0, 5.0),
            Self::Inertia => (0.0, 1000.0, 10.0),
            Self::Rate => (30.0, 1000.0, 10.0),
            Self::Steps => (1.0, 20.0, 1.0),
            Self::Repeat => (0.0, 500.0, 10.0),
        }
    }

    pub fn get(self, action: &Action) -> Option<f64> {
        let Action::Scroll {
            speed,
            max_speed,
            acceleration,
            inertia_ms,
            rate_hz,
            steps,
            repeat_ms,
            ..
        } = action
        else {
            return None;
        };
        Some(match self {
            Self::Speed => *speed,
            Self::MaxSpeed => *max_speed,
            Self::Acceleration => *acceleration,
            Self::Inertia => f64::from(*inertia_ms),
            Self::Rate => f64::from(*rate_hz),
            Self::Steps => f64::from(*steps),
            Self::Repeat => f64::from(*repeat_ms),
        })
    }

    /// Set the value, keeping `max_speed >= speed`.
    pub fn set(self, action: &mut Action, value: f64) {
        let Action::Scroll {
            speed,
            max_speed,
            acceleration,
            inertia_ms,
            rate_hz,
            steps,
            repeat_ms,
            ..
        } = action
        else {
            return;
        };
        match self {
            Self::Speed => {
                *speed = value;
                *max_speed = max_speed.max(value);
            }
            Self::MaxSpeed => {
                *max_speed = value;
                *speed = speed.min(value);
            }
            Self::Acceleration => *acceleration = value,
            Self::Inertia => *inertia_ms = value.round() as u32,
            Self::Rate => *rate_hz = value.round() as u32,
            Self::Steps => *steps = value.round() as u32,
            Self::Repeat => *repeat_ms = value.round() as u32,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StepKind {
    Keys,
    KeyDown,
    KeyUp,
    Click,
    Delay,
}

impl StepKind {
    pub const ALL: [StepKind; 5] = [
        StepKind::Keys,
        StepKind::KeyDown,
        StepKind::KeyUp,
        StepKind::Click,
        StepKind::Delay,
    ];

    pub fn of(step: &SequenceStep) -> Self {
        match step {
            SequenceStep::Keys { .. } => Self::Keys,
            SequenceStep::KeyDown { .. } => Self::KeyDown,
            SequenceStep::KeyUp { .. } => Self::KeyUp,
            SequenceStep::Click { .. } => Self::Click,
            SequenceStep::Delay { .. } => Self::Delay,
        }
    }

    pub fn build(self) -> SequenceStep {
        match self {
            Self::Keys => SequenceStep::Keys { keys: vec![] },
            Self::KeyDown => SequenceStep::KeyDown { key: Key::Ctrl },
            Self::KeyUp => SequenceStep::KeyUp { key: Key::Ctrl },
            Self::Click => SequenceStep::Click {
                button: Button::Left,
            },
            Self::Delay => SequenceStep::Delay { ms: 50 },
        }
    }
}

pub const MAX_STEPS: usize = 64;
pub const MAX_TOTAL_DELAY_MS: u64 = 10_000;

/// Something that would make the daemon reject the config.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Problem {
    EmptyProfileName,
    DuplicateProfileName(String),
    NoMatch(String),
    NoKeys {
        profile: String,
        layer: usize,
        button: Button,
    },
    NoProgram {
        profile: String,
        layer: usize,
        button: Button,
    },
    OutOfRange {
        profile: String,
        layer: usize,
        button: Button,
    },
}

/// The draft being edited, next to the last saved config.
#[derive(Debug, Clone)]
pub struct Editor {
    saved: Config,
    pub draft: Config,
    profile: usize,
    /// 0-based.
    layer: usize,
}

impl Editor {
    pub fn new(mut config: Config) -> Self {
        normalize(&mut config);
        Self {
            saved: config.clone(),
            draft: config,
            profile: 0,
            layer: 0,
        }
    }

    pub fn is_dirty(&self) -> bool {
        self.draft != self.saved
    }

    pub fn revert(&mut self) {
        self.draft = self.saved.clone();
        self.clamp_selection();
    }

    /// `config` is now what is stored. The draft may already have moved on.
    pub fn mark_saved(&mut self, config: Config) {
        self.saved = config;
    }

    /// The stored config changed outside this window. The draft follows unless
    /// it has unsaved edits. Returns `true` when those edits now conflict.
    pub fn external_change(&mut self, mut config: Config) -> bool {
        normalize(&mut config);
        if config == self.saved {
            return false;
        }
        let dirty = self.is_dirty();
        self.saved = config;
        if !dirty {
            self.revert();
        }
        dirty
    }

    pub fn profile_index(&self) -> usize {
        self.profile
    }

    pub fn layer_index(&self) -> usize {
        self.layer
    }

    pub fn profile(&self) -> &Profile {
        &self.draft.profiles[self.profile]
    }

    pub fn profile_mut(&mut self) -> &mut Profile {
        &mut self.draft.profiles[self.profile]
    }

    pub fn layer(&self) -> &Layer {
        &self.profile().layers[self.layer]
    }

    pub fn layer_mut(&mut self) -> &mut Layer {
        let layer = self.layer;
        &mut self.profile_mut().layers[layer]
    }

    pub fn select_profile(&mut self, index: usize) {
        if index < self.draft.profiles.len() {
            self.profile = index;
            self.layer = 0;
        }
    }

    pub fn select_layer(&mut self, index: usize) {
        if index < self.profile().layers.len() {
            self.layer = index;
        }
    }

    fn clamp_selection(&mut self) {
        self.profile = self.profile.min(self.draft.profiles.len() - 1);
        self.layer = self.layer.min(self.profile().layers.len() - 1);
    }

    pub fn action(&self, button: Button) -> Option<&Action> {
        self.layer().bindings.get(&button)
    }

    pub fn action_mut(&mut self, button: Button) -> Option<&mut Action> {
        self.layer_mut().bindings.get_mut(&button)
    }

    pub fn set_action_kind(&mut self, button: Button, kind: ActionKind) {
        if ActionKind::of(self.action(button)) == kind {
            return;
        }
        let action = kind.build(button, self.profile().layers.len());
        let bindings = &mut self.layer_mut().bindings;
        match action {
            Some(action) => bindings.insert(button, action),
            None => bindings.remove(&button),
        };
    }

    pub fn can_add_layer(&self) -> bool {
        self.profile().layers.len() < MAX_LAYERS
    }

    pub fn add_layer(&mut self) {
        if !self.can_add_layer() {
            return;
        }
        let number = self.profile().layers.len() + 1;
        self.profile_mut().layers.push(Layer {
            name: format!("Layer {number}"),
            bindings: BTreeMap::new(),
        });
        self.layer = number - 1;
    }

    pub fn can_remove_layer(&self) -> bool {
        self.layer > 0
    }

    /// Remove the selected layer (never layer 1). Bindings that pointed at it
    /// are removed and the ones pointing past it are renumbered.
    pub fn remove_layer(&mut self) {
        if !self.can_remove_layer() {
            return;
        }
        let removed = self.layer + 1;
        let profile = self.profile_mut();
        profile.layers.remove(removed - 1);
        for (index, layer) in profile.layers.iter_mut().enumerate() {
            layer.bindings.retain(|_, action| match action {
                Action::LayerHold { layer } | Action::LayerToggle { layer } => {
                    if *layer == removed {
                        return false;
                    }
                    if *layer > removed {
                        *layer -= 1;
                    }
                    true
                }
                _ => true,
            });
            if layer.name == format!("Layer {}", index + 2) {
                layer.name = format!("Layer {}", index + 1);
            }
        }
        self.layer = removed - 2;
    }

    /// `name`, or `name 2`, `name 3`... so it does not clash (case-insensitive).
    pub fn unique_name(&self, name: &str) -> String {
        let taken = |candidate: &str| {
            let candidate = candidate.to_lowercase();
            self.draft
                .profiles
                .iter()
                .any(|p| p.name.to_lowercase() == candidate)
        };
        let mut candidate = name.to_string();
        let mut n = 2;
        while taken(&candidate) {
            candidate = format!("{name} {n}");
            n += 1;
        }
        candidate
    }

    /// Add an app profile with one empty layer. Returns `false` if `entry`
    /// would match nothing.
    pub fn add_profile(&mut self, name: &str, entry: AppMatch) -> bool {
        if entry == AppMatch::default() {
            return false;
        }
        let name = name.trim();
        let name = if name.is_empty() {
            entry
                .process
                .as_deref()
                .or(entry.class.as_deref())
                .or(entry.title_contains.as_deref())
                .unwrap_or_default()
        } else {
            name
        };
        let name = self.unique_name(name);
        self.draft.profiles.push(Profile {
            name,
            enabled: true,
            matches: vec![entry],
            inherit_default: true,
            layers: vec![Layer {
                name: "Layer 1".into(),
                bindings: BTreeMap::new(),
            }],
        });
        self.select_profile(self.draft.profiles.len() - 1);
        true
    }

    /// Copy the selected profile under `copy_name` and select the copy. A copy
    /// of Default has no app yet, so it gets an empty match entry to fill in.
    pub fn duplicate_profile(&mut self, copy_name: &str) {
        let mut copy = self.profile().clone();
        copy.name = self.unique_name(copy_name);
        if copy.matches.is_empty() {
            copy.matches.push(AppMatch::default());
        }
        let at = self.profile + 1;
        self.draft.profiles.insert(at, copy);
        self.select_profile(at);
    }

    pub fn can_delete_profile(&self) -> bool {
        self.profile > 0
    }

    pub fn delete_profile(&mut self) {
        if !self.can_delete_profile() {
            return;
        }
        let at = self.profile;
        self.draft.profiles.remove(at);
        self.select_profile(at.min(self.draft.profiles.len() - 1));
    }

    pub fn problems(&self) -> Vec<Problem> {
        let mut problems = Vec::new();
        let mut names = Vec::new();
        for (index, profile) in self.draft.profiles.iter().enumerate() {
            let lower = profile.name.to_lowercase();
            if profile.name.trim().is_empty() {
                problems.push(Problem::EmptyProfileName);
            } else if names.contains(&lower) {
                problems.push(Problem::DuplicateProfileName(profile.name.clone()));
            }
            names.push(lower);
            if index > 0 && !profile.matches.iter().any(|m| *m != AppMatch::default()) {
                problems.push(Problem::NoMatch(profile.name.clone()));
            }
            for (layer, l) in profile.layers.iter().enumerate() {
                for (&button, action) in &l.bindings {
                    let profile = profile.name.clone();
                    let layer = layer + 1;
                    match action {
                        Action::Keys { keys, .. } if keys.is_empty() => {
                            problems.push(Problem::NoKeys {
                                profile,
                                layer,
                                button,
                            })
                        }
                        Action::Run { argv } if argv.first().is_none_or(String::is_empty) => {
                            problems.push(Problem::NoProgram {
                                profile,
                                layer,
                                button,
                            })
                        }
                        Action::Sequence { steps } => {
                            let delay: u64 = steps
                                .iter()
                                .map(|s| match s {
                                    SequenceStep::Delay { ms } => u64::from(*ms),
                                    _ => 0,
                                })
                                .sum();
                            if steps.iter().any(
                                |s| matches!(s, SequenceStep::Keys { keys } if keys.is_empty()),
                            ) {
                                problems.push(Problem::NoKeys {
                                    profile,
                                    layer,
                                    button,
                                });
                            } else if steps.len() > MAX_STEPS || delay > MAX_TOTAL_DELAY_MS {
                                problems.push(Problem::OutOfRange {
                                    profile,
                                    layer,
                                    button,
                                });
                            }
                        }
                        Action::Scroll {
                            speed,
                            max_speed,
                            acceleration,
                            rate_hz,
                            steps,
                            repeat_ms,
                            ..
                        } => {
                            let ok = speed.is_finite()
                                && *speed > 0.0
                                && max_speed.is_finite()
                                && max_speed >= speed
                                && acceleration.is_finite()
                                && *acceleration >= 0.0
                                && (30..=1000).contains(rate_hz)
                                && (1..=100).contains(steps)
                                && (*repeat_ms == 0 || *repeat_ms >= 10);
                            if !ok {
                                problems.push(Problem::OutOfRange {
                                    profile,
                                    layer,
                                    button,
                                });
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
        problems
    }
}

/// The UI indexes `profiles[0]` and `layers[0]`, so make sure they exist.
fn normalize(config: &mut Config) {
    if config.profiles.is_empty() {
        config.profiles = Config::default().profiles;
    }
    for profile in &mut config.profiles {
        if profile.layers.is_empty() {
            profile.layers.push(Layer {
                name: "Layer 1".into(),
                bindings: BTreeMap::new(),
            });
        }
    }
}

/// Split a command line into argv. Single and double quotes group words; a
/// backslash escapes the next character only inside double quotes (so Windows
/// paths survive unquoted).
pub fn split_command(line: &str) -> Vec<String> {
    let mut argv = Vec::new();
    let mut word: Option<String> = None;
    let mut quote = None;
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        match quote {
            Some(q) if c == q => quote = None,
            Some('"') if c == '\\' && matches!(chars.peek(), Some('"' | '\\')) => {
                word.get_or_insert_default().extend(chars.next());
            }
            Some(_) => word.get_or_insert_default().push(c),
            None if c == '"' || c == '\'' => {
                quote = Some(c);
                word.get_or_insert_default();
            }
            None if c.is_whitespace() => argv.extend(word.take()),
            None => word.get_or_insert_default().push(c),
        }
    }
    argv.extend(word);
    argv
}

/// Inverse of [`split_command`].
pub fn join_command(argv: &[String]) -> String {
    argv.iter()
        .map(|arg| {
            if arg.is_empty() || arg.contains(|c: char| c.is_whitespace() || c == '"' || c == '\'')
            {
                format!("\"{}\"", arg.replace('\\', "\\\\").replace('"', "\\\""))
            } else {
                arg.clone()
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Map a GPUI key name (`Keystroke::key`) to a [`Key`].
pub fn key_from_name(name: &str) -> Option<Key> {
    use Key::*;
    const LETTERS: [Key; 26] = [
        A, B, C, D, E, F, G, H, I, J, K, L, M, N, O, P, Q, R, S, T, U, V, W, X, Y, Z,
    ];
    const DIGITS: [Key; 10] = [
        Digit0, Digit1, Digit2, Digit3, Digit4, Digit5, Digit6, Digit7, Digit8, Digit9,
    ];
    const FUNCTION: [Key; 24] = [
        F1, F2, F3, F4, F5, F6, F7, F8, F9, F10, F11, F12, F13, F14, F15, F16, F17, F18, F19, F20,
        F21, F22, F23, F24,
    ];
    let mut chars = name.chars();
    if let (Some(c), None) = (chars.next(), chars.next()) {
        if c.is_ascii_lowercase() {
            return Some(LETTERS[usize::from(c as u8 - b'a')]);
        }
        if c.is_ascii_digit() {
            return Some(DIGITS[usize::from(c as u8 - b'0')]);
        }
    }
    if let Some(n) = name.strip_prefix('f').and_then(|n| n.parse::<usize>().ok()) {
        return FUNCTION.get(n.wrapping_sub(1)).copied();
    }
    Some(match name {
        "escape" => Escape,
        "tab" => Tab,
        "space" => Space,
        "enter" => Enter,
        "backspace" => Backspace,
        "delete" => Delete,
        "insert" => Insert,
        "home" => Home,
        "end" => End,
        "pageup" => PageUp,
        "pagedown" => PageDown,
        "up" => Up,
        "down" => Down,
        "left" => Left,
        "right" => Right,
        "menu" => Menu,
        "-" => Minus,
        "=" => Equal,
        "[" => LeftBracket,
        "]" => RightBracket,
        "\\" => Backslash,
        ";" => Semicolon,
        "'" => Apostrophe,
        "`" => Grave,
        "," => Comma,
        "." => Period,
        "/" => Slash,
        "back" => BrowserBack,
        "forward" => BrowserForward,
        _ => return None,
    })
}

/// Every key, for the "add key" dropdown (covers media keys the recorder
/// cannot see).
pub const ALL_KEYS: [Key; 106] = {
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
};

#[cfg(test)]
mod tests {
    use super::*;

    fn editor() -> Editor {
        Editor::new(Config::default())
    }

    fn firefox() -> AppMatch {
        AppMatch {
            process: Some("firefox".into()),
            ..Default::default()
        }
    }

    #[test]
    fn editing_a_binding_marks_dirty_and_revert_undoes_it() {
        let mut ed = editor();
        assert!(!ed.is_dirty());
        ed.set_action_kind(Button::Back, ActionKind::Scroll);
        assert!(ed.is_dirty());
        ScrollField::Speed.set(ed.action_mut(Button::Back).unwrap(), 120.0);
        assert_eq!(
            ScrollField::MaxSpeed.get(ed.action(Button::Back).unwrap()),
            Some(120.0)
        );
        ed.revert();
        assert!(!ed.is_dirty());
        assert_eq!(ed.action(Button::Back), None);
    }

    #[test]
    fn choosing_not_set_removes_the_binding() {
        let mut ed = editor();
        ed.set_action_kind(Button::Back, ActionKind::PassThrough);
        assert_eq!(ed.action(Button::Back), Some(&Action::Default));
        ed.set_action_kind(Button::Back, ActionKind::Unset);
        assert!(!ed.is_dirty());
    }

    #[test]
    fn choosing_the_same_kind_keeps_parameters() {
        let mut ed = editor();
        ed.set_action_kind(Button::Back, ActionKind::Run);
        *ed.action_mut(Button::Back).unwrap() = Action::Run {
            argv: vec!["konsole".into()],
        };
        ed.set_action_kind(Button::Back, ActionKind::Run);
        assert_eq!(
            ed.action(Button::Back),
            Some(&Action::Run {
                argv: vec!["konsole".into()]
            })
        );
    }

    #[test]
    fn wheel_sources_default_to_a_real_button_target() {
        assert_eq!(
            ActionKind::Button.build(Button::WheelUp, 1),
            Some(Action::Button {
                button: Button::Middle
            })
        );
    }

    #[test]
    fn mark_saved_clears_dirty_only_if_nothing_changed_meanwhile() {
        let mut ed = editor();
        ed.set_action_kind(Button::Back, ActionKind::Disabled);
        let sent = ed.draft.clone();
        ed.set_action_kind(Button::Forward, ActionKind::Disabled);
        ed.mark_saved(sent);
        assert!(ed.is_dirty());
        ed.mark_saved(ed.draft.clone());
        assert!(!ed.is_dirty());
    }

    #[test]
    fn external_change_follows_clean_drafts_and_flags_dirty_ones() {
        let mut other = editor();
        other.add_profile("Firefox", firefox());

        let mut clean = editor();
        assert!(!clean.external_change(other.draft.clone()));
        assert_eq!(clean.draft, other.draft);

        let mut dirty = editor();
        dirty.set_action_kind(Button::Back, ActionKind::Disabled);
        assert!(dirty.external_change(other.draft.clone()));
        assert_eq!(dirty.action(Button::Back), Some(&Action::Disabled));
        dirty.revert();
        assert_eq!(dirty.draft, other.draft);
    }

    #[test]
    fn add_and_remove_layer_renumbers_references() {
        let mut ed = editor();
        ed.add_layer();
        ed.add_layer();
        assert_eq!(ed.profile().layers.len(), 3);
        assert_eq!(ed.layer_index(), 2);

        ed.select_layer(0);
        ed.set_action_kind(Button::Extra1, ActionKind::LayerHold); // layer 2
        ed.set_action_kind(Button::Extra2, ActionKind::LayerToggle);
        *ed.action_mut(Button::Extra2).unwrap() = Action::LayerToggle { layer: 3 };

        ed.select_layer(1);
        ed.remove_layer();
        assert_eq!(ed.layer_index(), 0);
        assert_eq!(ed.profile().layers.len(), 2);
        assert_eq!(ed.action(Button::Extra1), None);
        assert_eq!(
            ed.action(Button::Extra2),
            Some(&Action::LayerToggle { layer: 2 })
        );
        assert_eq!(ed.profile().layers[1].name, "Layer 2");
    }

    #[test]
    fn layer_limits() {
        let mut ed = editor();
        assert!(!ed.can_remove_layer());
        ed.remove_layer();
        for _ in 0..20 {
            ed.add_layer();
        }
        assert_eq!(ed.profile().layers.len(), MAX_LAYERS);
    }

    #[test]
    fn duplicating_a_profile_copies_bindings_with_a_unique_name() {
        let mut ed = editor();
        assert!(ed.add_profile("Firefox", firefox()));
        ed.set_action_kind(Button::Middle, ActionKind::Disabled);
        ed.duplicate_profile("Firefox");
        assert_eq!(ed.profile_index(), 2);
        assert_eq!(ed.profile().name, "Firefox 2");
        assert_eq!(ed.action(Button::Middle), Some(&Action::Disabled));
        assert_eq!(ed.profile().matches, vec![firefox()]);
        assert!(ed.problems().is_empty());
    }

    #[test]
    fn duplicating_default_asks_for_an_app() {
        let mut ed = editor();
        ed.duplicate_profile("Default copy");
        assert_eq!(ed.problems(), vec![Problem::NoMatch("Default copy".into())]);
    }

    #[test]
    fn profiles_need_a_match_and_default_cannot_be_deleted() {
        let mut ed = editor();
        assert!(!ed.add_profile("x", AppMatch::default()));
        assert!(!ed.can_delete_profile());
        ed.delete_profile();
        assert_eq!(ed.draft.profiles.len(), 1);
        assert!(ed.add_profile("", firefox()));
        assert_eq!(ed.profile().name, "firefox");
        ed.delete_profile();
        assert_eq!(ed.profile_index(), 0);
        assert!(!ed.is_dirty());
    }

    #[test]
    fn incomplete_actions_are_reported() {
        let mut ed = editor();
        ed.set_action_kind(Button::Back, ActionKind::Keys);
        ed.set_action_kind(Button::Forward, ActionKind::Run);
        ed.set_action_kind(Button::Middle, ActionKind::Sequence);
        assert_eq!(ed.problems().len(), 3);
        ed.set_action_kind(Button::Back, ActionKind::Scroll);
        ed.set_action_kind(Button::Forward, ActionKind::LayerNext);
        ed.set_action_kind(Button::Middle, ActionKind::Unset);
        assert!(ed.problems().is_empty());
    }

    #[test]
    fn command_lines_round_trip() {
        let argv: Vec<String> = [r"C:\bin\app.exe", "a b", "say \"hi\"", ""]
            .map(String::from)
            .to_vec();
        assert_eq!(split_command(&join_command(&argv)), argv);
        assert_eq!(
            split_command("  konsole -e 'ls -l' "),
            ["konsole", "-e", "ls -l"]
        );
        assert!(split_command("   ").is_empty());
    }

    #[test]
    fn key_names() {
        assert_eq!(key_from_name("a"), Some(Key::A));
        assert_eq!(key_from_name("z"), Some(Key::Z));
        assert_eq!(key_from_name("0"), Some(Key::Digit0));
        assert_eq!(key_from_name("f12"), Some(Key::F12));
        assert_eq!(key_from_name("f"), Some(Key::F));
        assert_eq!(key_from_name("f0"), None);
        assert_eq!(key_from_name("pageup"), Some(Key::PageUp));
        assert_eq!(key_from_name("shift"), None);
    }

    #[test]
    fn all_keys_are_unique() {
        let mut keys = ALL_KEYS.to_vec();
        keys.sort();
        keys.dedup();
        assert_eq!(keys.len(), ALL_KEYS.len());
    }
}
