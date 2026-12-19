//! View-model of the settings window. No GPUI here: everything is unit-testable.

use std::collections::{BTreeMap, BTreeSet};

use mousecraft_core::config::{
    Action, AppMatch, ConfigError, KeyMode, MAX_LAYERS, Playback, ScrollDirection, ScrollMode,
    SequenceStep,
};
use mousecraft_core::{AppInfo, Button, Config, Key, Layer, Profile};

pub mod presets;
pub mod recorder;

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
    Sequence,
    Scroll,
    LayerHold,
    LayerToggle,
    LayerNext,
    Run,
}

impl ActionKind {
    pub const ALL: [ActionKind; 12] = [
        ActionKind::Unset,
        ActionKind::PassThrough,
        ActionKind::Disabled,
        ActionKind::Button,
        ActionKind::DoubleClick,
        ActionKind::Keys,
        ActionKind::Sequence,
        ActionKind::Scroll,
        ActionKind::LayerHold,
        ActionKind::LayerToggle,
        ActionKind::LayerNext,
        ActionKind::Run,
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
        // Only mouse buttons can be pressed by an action.
        let target = if button.is_wheel() || button.is_key() {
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
                steps: vec![],
                playback: Default::default(),
                times: 1,
                gap_ms: 0,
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
    /// (min, max, step) of the slider: the useful part of [`Self::range`], so
    /// that everyday values are not crammed into its left end. A larger value
    /// leaves the slider at its end and is kept as it is.
    pub fn slider_range(self) -> (f32, f32, f32) {
        let (min, max, step) = self.range();
        let max = match self {
            Self::Speed => 200.0,
            Self::MaxSpeed => 300.0,
            Self::Acceleration => 1000.0,
            Self::Inertia => 2000.0,
            Self::Rate | Self::Steps | Self::Repeat => max,
        };
        (min, max, step)
    }

    /// (min, max, step) of the values the number fields accept.
    pub fn range(self) -> (f32, f32, f32) {
        match self {
            Self::Speed => (1.0, 1000.0, 1.0),
            Self::MaxSpeed => (1.0, 1000.0, 1.0),
            Self::Acceleration => (0.0, 10_000.0, 10.0),
            Self::Inertia => (0.0, 5000.0, 10.0),
            Self::Rate => (30.0, 1000.0, 10.0),
            Self::Steps => (1.0, 100.0, 1.0),
            // Validation has no upper limit for this one.
            Self::Repeat => (0.0, 1000.0, 10.0),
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

    /// What a typed number means for this field; `None` if it is not valid.
    pub fn parse(self, text: &str) -> Option<f64> {
        let value: f64 = text.trim().parse().ok()?;
        let (min, max, _) = self.range();
        let (min, max) = (f64::from(min), f64::from(max));
        let valid = match self {
            // Anything above zero is a speed.
            Self::Speed | Self::MaxSpeed => value > 0.0 && value <= max,
            Self::Acceleration => (min..=max).contains(&value),
            Self::Inertia | Self::Rate | Self::Steps => {
                value.fract() == 0.0 && (min..=max).contains(&value)
            }
            Self::Repeat => {
                value.fract() == 0.0
                    && (value == 0.0 || (10.0..=f64::from(u32::MAX)).contains(&value))
            }
        };
        valid.then_some(value)
    }

    /// Set the value from a slider, dragging the other speed along so that
    /// `max_speed >= speed` holds.
    pub fn set(self, action: &mut Action, value: f64) {
        self.set_raw(action, value);
        let Action::Scroll {
            speed, max_speed, ..
        } = action
        else {
            return;
        };
        match self {
            Self::Speed => *max_speed = max_speed.max(value),
            Self::MaxSpeed => *speed = speed.min(value),
            _ => {}
        }
    }

    /// Set the value from a number field. The digits typed on the way to a
    /// value are smaller than it, so `speed` may safely raise `max_speed`, but a
    /// partial `max_speed` must not overwrite `speed`.
    pub fn set_typed(self, action: &mut Action, value: f64) {
        match self {
            Self::Speed => self.set(action, value),
            _ => self.set_raw(action, value),
        }
    }

    /// Set only this field.
    fn set_raw(self, action: &mut Action, value: f64) {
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
            Self::Speed => *speed = value,
            Self::MaxSpeed => *max_speed = value,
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
    ButtonDown,
    ButtonUp,
    Wheel,
}

impl StepKind {
    pub const ALL: [StepKind; 8] = [
        StepKind::Keys,
        StepKind::KeyDown,
        StepKind::KeyUp,
        StepKind::Click,
        StepKind::Delay,
        StepKind::ButtonDown,
        StepKind::ButtonUp,
        StepKind::Wheel,
    ];

    pub fn of(step: &SequenceStep) -> Self {
        match step {
            SequenceStep::Keys { .. } => Self::Keys,
            SequenceStep::KeyDown { .. } => Self::KeyDown,
            SequenceStep::KeyUp { .. } => Self::KeyUp,
            SequenceStep::Click { .. } => Self::Click,
            SequenceStep::Delay { .. } => Self::Delay,
            SequenceStep::ButtonDown { .. } => Self::ButtonDown,
            SequenceStep::ButtonUp { .. } => Self::ButtonUp,
            SequenceStep::Wheel { .. } => Self::Wheel,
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
            Self::ButtonDown => SequenceStep::ButtonDown {
                button: Button::Left,
            },
            Self::ButtonUp => SequenceStep::ButtonUp {
                button: Button::Left,
            },
            Self::Wheel => SequenceStep::Wheel {
                direction: ScrollDirection::Down,
                notches: 1,
            },
        }
    }
}

pub const MAX_STEPS: usize = 512;
pub const MAX_CHORD_KEYS: usize = 16;
pub const MAX_DELAY_MS: u32 = 60_000;

/// A typed delay; `None` unless it is a whole number of milliseconds.
pub fn parse_delay(text: &str) -> Option<u32> {
    let text = text.trim();
    let digits = !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit());
    digits.then(|| text.parse().ok()).flatten()
}

/// How a macro repeats, as the window offers it: `Playback::Once` is split by
/// whether the steps run once or several times.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunMode {
    Once,
    Times,
    WhileHeld,
    Toggle,
}

impl RunMode {
    pub const ALL: [RunMode; 4] = [
        RunMode::Once,
        RunMode::Times,
        RunMode::WhileHeld,
        RunMode::Toggle,
    ];

    /// `counting` keeps "N times" chosen while its number happens to be 1.
    pub fn of(playback: Playback, times: u32, counting: bool) -> Self {
        match playback {
            Playback::Once if times > 1 || counting => Self::Times,
            Playback::Once => Self::Once,
            Playback::WhileHeld => Self::WhileHeld,
            Playback::Toggle => Self::Toggle,
        }
    }

    /// Whether the pause between runs means anything.
    pub fn has_pause(self) -> bool {
        self != Self::Once
    }

    /// Change how the macro `action` runs.
    pub fn apply(self, action: &mut Action) {
        let Action::Sequence {
            playback, times, ..
        } = action
        else {
            return;
        };
        *playback = match self {
            Self::Once | Self::Times => Playback::Once,
            Self::WhileHeld => Playback::WhileHeld,
            Self::Toggle => Playback::Toggle,
        };
        match self {
            Self::Once => *times = 1,
            Self::Times => *times = (*times).max(2),
            Self::WhileHeld | Self::Toggle => *times = 1,
        }
    }
}

/// Edits to the step list of a macro. An index out of range does nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StepEdit {
    Up(usize),
    Down(usize),
    Duplicate(usize),
    Remove(usize),
    /// Insert an empty step at this position.
    Insert(usize),
}

impl StepEdit {
    /// Returns the position of the step the edit is about afterwards.
    pub fn apply(self, steps: &mut Vec<SequenceStep>) -> Option<usize> {
        let room = steps.len() < MAX_STEPS;
        match self {
            Self::Up(i) if i > 0 && i < steps.len() => {
                steps.swap(i - 1, i);
                Some(i - 1)
            }
            Self::Down(i) if i + 1 < steps.len() => {
                steps.swap(i, i + 1);
                Some(i + 1)
            }
            Self::Duplicate(i) if i < steps.len() && room => {
                steps.insert(i + 1, steps[i].clone());
                Some(i + 1)
            }
            Self::Remove(i) if i < steps.len() => {
                steps.remove(i);
                Some(i.min(steps.len().saturating_sub(1)))
            }
            Self::Insert(i) if i <= steps.len() && room => {
                steps.insert(i, StepKind::Keys.build());
                Some(i)
            }
            _ => None,
        }
    }
}

/// The buttons every mouse is shown with.
const BASE_ROWS: [Button; 9] = [
    Button::Left,
    Button::Right,
    Button::Middle,
    Button::Back,
    Button::Forward,
    Button::WheelUp,
    Button::WheelDown,
    Button::WheelLeft,
    Button::WheelRight,
];

/// Why the draft would be rejected, and what it is about.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Invalid {
    /// 0-based, when it is about one profile.
    pub profile: Option<usize>,
    pub place: Place,
    pub message: String,
    /// The window's own rule: a macro needs steps. It has no `message`.
    pub empty_macro: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Place {
    Name,
    /// The app match entries.
    Matches,
    /// A binding in the 0-based layer.
    Binding {
        layer: usize,
        button: Button,
        /// 0-based macro step.
        step: Option<usize>,
    },
    Other,
}

/// Read `ConfigError::Invalid { at, .. }`, such as
/// `profiles[1].layers[0].bindings.back.steps[2]`.
fn locate(at: &str) -> (Option<usize>, Place) {
    let index = |part: &str, name: &str| -> Option<usize> {
        part.strip_prefix(name)?
            .strip_prefix('[')?
            .strip_suffix(']')?
            .parse()
            .ok()
    };
    let parts: Vec<&str> = at.split('.').collect();
    let Some(profile) = parts.first().and_then(|p| index(p, "profiles")) else {
        return (None, Place::Other);
    };
    let place = match parts.get(1..) {
        Some(["name"]) => Place::Name,
        Some([first, ..]) if first.starts_with("matches") => Place::Matches,
        Some([layer, "bindings", button, rest @ ..]) => {
            match (index(layer, "layers"), button_from_key(button)) {
                (Some(layer), Some(button)) => Place::Binding {
                    layer,
                    button,
                    step: rest.first().and_then(|p| index(p, "steps")),
                },
                _ => Place::Other,
            }
        }
        _ => Place::Other,
    };
    (Some(profile), place)
}

/// The names bindings have in the config file.
fn button_from_key(key: &str) -> Option<Button> {
    Button::ALL
        .into_iter()
        .chain(ALL_KEYS.into_iter().map(Button::Key))
        .find(|button| button.name() == key)
}

/// The profile to offer for a recently used app: its name and match. `None` if
/// the app has nothing to match it by.
pub fn recent_entry(app: &AppInfo) -> Option<(String, AppMatch)> {
    let filled = |text: &str| Some(text.trim().to_string()).filter(|t| !t.is_empty());
    if let Some(process) = filled(&app.process_name) {
        let entry = AppMatch {
            process: Some(process.clone()),
            ..Default::default()
        };
        return Some((process, entry));
    }
    let class = filled(app.window_class.as_deref()?)?;
    let entry = AppMatch {
        class: Some(class.clone()),
        ..Default::default()
    };
    Some((class, entry))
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

    /// The stored config, as last seen.
    pub fn saved(&self) -> &Config {
        &self.saved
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

    /// The rows of the button table: the usual ones, whatever the selected
    /// profile binds in any layer or inherits from Default, and `added`.
    pub fn visible_buttons(&self, added: &BTreeSet<Button>) -> Vec<Button> {
        let mut rows: BTreeSet<Button> =
            BASE_ROWS.into_iter().chain(added.iter().copied()).collect();
        let profile = self.profile();
        let inherited =
            (self.profile > 0 && profile.inherit_default).then(|| &self.draft.profiles[0]);
        for profile in [Some(profile), inherited].into_iter().flatten() {
            for layer in &profile.layers {
                rows.extend(layer.bindings.keys().copied());
            }
        }
        rows.into_iter().collect()
    }

    /// Set or, with `None`, remove the binding of `button` in the selected layer.
    pub fn set_action(&mut self, button: Button, action: Option<Action>) {
        let bindings = &mut self.layer_mut().bindings;
        match action {
            Some(action) => bindings.insert(button, action),
            None => bindings.remove(&button),
        };
    }

    pub fn set_action_kind(&mut self, button: Button, kind: ActionKind) {
        if ActionKind::of(self.action(button)) == kind {
            return;
        }
        let action = kind.build(button, self.profile().layers.len());
        self.set_action(button, action);
    }

    pub fn can_add_layer(&self) -> bool {
        self.profile().layers.len() < MAX_LAYERS
    }

    pub fn add_layer(&mut self) {
        if !self.can_add_layer() {
            return;
        }
        self.profile_mut().layers.push(empty_layer());
        self.layer = self.profile().layers.len() - 1;
    }

    pub fn can_remove_layer(&self) -> bool {
        self.layer > 0
    }

    /// Whether removing the selected layer moves what app profiles inherit,
    /// which goes by layer number.
    pub fn removal_shifts_inherited(&self) -> bool {
        self.profile == 0
            && self
                .draft
                .profiles
                .iter()
                .skip(1)
                .any(|p| p.inherit_default)
    }

    /// Remove the selected layer (never layer 1). Bindings that pointed at it
    /// become `Disabled` and the ones pointing past it are renumbered. Returns
    /// the disabled ones as (layer number after removal, button).
    pub fn remove_layer(&mut self) -> Vec<(usize, Button)> {
        let mut disabled = Vec::new();
        if !self.can_remove_layer() {
            return disabled;
        }
        let removed = self.layer + 1;
        let profile = self.profile_mut();
        profile.layers.remove(removed - 1);
        for (index, layer) in profile.layers.iter_mut().enumerate() {
            for (&button, action) in &mut layer.bindings {
                let (Action::LayerHold { layer } | Action::LayerToggle { layer }) = action else {
                    continue;
                };
                if *layer > removed {
                    *layer -= 1;
                } else if *layer == removed {
                    *action = Action::Disabled;
                    disabled.push((index + 1, button));
                }
            }
        }
        self.layer = removed - 2;
        disabled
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
            layers: vec![empty_layer()],
        });
        self.select_profile(self.draft.profiles.len() - 1);
        true
    }

    /// Copy the selected profile under `copy_name` and select the copy. The
    /// first match wins, so a copy with the same matches would never apply: it
    /// gets an empty match entry to fill in instead.
    pub fn duplicate_profile(&mut self, copy_name: &str) {
        let mut copy = self.profile().clone();
        copy.name = self.unique_name(copy_name);
        copy.matches = vec![AppMatch::default()];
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

    /// The earlier profile that wins for everything the selected one matches,
    /// so that the selected one never applies.
    pub fn shadowed_by(&self) -> Option<&str> {
        let profiles = &self.draft.profiles;
        let selected = &profiles[self.profile];
        if self.profile == 0 || !selected.enabled {
            return None;
        }
        // The first match wins, and Default is not matched at all.
        let earlier = &profiles[1..self.profile];
        let winner = |entry: &AppMatch| {
            earlier
                .iter()
                .find(|p| p.enabled && p.matches.iter().any(|m| covers(m, entry)))
        };
        let winners: Option<Vec<&Profile>> = selected.matches.iter().map(winner).collect();
        winners?.first().map(|p| p.name.as_str())
    }

    /// The first thing wrong with the draft: what `mousecraft-core` rejects,
    /// or else an empty macro in the selected profile and layer.
    pub fn invalid(&self) -> Option<Invalid> {
        let Err(error) = self.draft.validate() else {
            return self.find_empty_macro(true);
        };
        let ((profile, place), message) = match error {
            ConfigError::Invalid { at, message } => (locate(&at), message),
            other => ((None, Place::Other), other.to_string()),
        };
        Some(Invalid {
            profile,
            place,
            message,
            empty_macro: false,
        })
    }

    /// An empty macro outside the selected profile and layer, which is only a
    /// warning and does not block Apply.
    pub fn empty_macro_warning(&self) -> Option<Invalid> {
        self.find_empty_macro(false)
    }

    fn find_empty_macro(&self, selected: bool) -> Option<Invalid> {
        let here = (self.profile, self.layer);
        for (profile, p) in self.draft.profiles.iter().enumerate() {
            for (layer, l) in p.layers.iter().enumerate() {
                if selected != ((profile, layer) == here) {
                    continue;
                }
                for (&button, action) in &l.bindings {
                    if matches!(action, Action::Sequence { steps, .. } if steps.is_empty()) {
                        return Some(Invalid {
                            profile: Some(profile),
                            place: Place::Binding {
                                layer,
                                button,
                                step: None,
                            },
                            message: String::new(),
                            empty_macro: true,
                        });
                    }
                }
            }
        }
        None
    }
}

/// Whether every app `later` matches is matched by `earlier` too: it asks for
/// nothing that `later` does not ask for. Case is ignored, as when matching.
fn covers(earlier: &AppMatch, later: &AppMatch) -> bool {
    let filled = |text: &Option<String>| {
        text.as_deref()
            .filter(|t| !t.trim().is_empty())
            .map(str::to_lowercase)
    };
    let fields = [
        (&earlier.process, &later.process),
        (&earlier.class, &later.class),
        (&earlier.title_contains, &later.title_contains),
    ];
    fields.iter().any(|(a, _)| filled(a).is_some())
        && fields
            .iter()
            .all(|(a, b)| a.is_none() || (filled(a).is_some() && filled(a) == filled(b)))
}

/// Whether the Left button still left-clicks, or is left to do so.
pub fn left_still_clicks(action: Option<&Action>) -> bool {
    matches!(
        action,
        None | Some(
            Action::Default
                | Action::Button {
                    button: Button::Left
                }
        )
    )
}

fn empty_layer() -> Layer {
    // An empty name is shown as the translated "Layer N".
    Layer {
        name: String::new(),
        bindings: BTreeMap::new(),
    }
}

/// The UI indexes `profiles[0]` and `layers[0]`, so make sure they exist. Also
/// drop layer names that only repeat the position, so they are translated and
/// follow the layer when an earlier one is removed.
pub(crate) fn normalize(config: &mut Config) {
    if config.profiles.is_empty() {
        config.profiles = Config::default().profiles;
    }
    for profile in &mut config.profiles {
        if profile.layers.is_empty() {
            profile.layers.push(empty_layer());
        }
        for (index, layer) in profile.layers.iter_mut().enumerate() {
            if layer.name == format!("Layer {}", index + 1) {
                layer.name.clear();
            }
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

/// What a recorded keystroke means: the key, and whether Shift goes with it.
///
/// GPUI reports the character the layout produced, not the physical key, and
/// for symbols it also drops the Shift flag, so `shift` must be the real state
/// of the modifier. Symbols are read as US positions; on a Spanish layout they
/// are read with that layout's positions instead. `None` means the key cannot be
/// recorded.
pub fn recorded_key(
    name: &str,
    key_char: Option<&str>,
    shift: bool,
    ctrl_or_super: bool,
    spanish: bool,
) -> Option<(Key, bool)> {
    use Key::*;
    let mut chars = name.chars();
    let symbol = match (chars.next(), chars.next()) {
        (Some(c), None) if !c.is_ascii_alphanumeric() => c,
        _ => return key_from_name(name).map(|key| (key, shift)),
    };
    match key_char {
        // The platform guessed a US key for a character such as "ñ".
        Some(typed) if !typed.is_ascii() => return None,
        // A dead key types nothing. Ctrl also suppresses the character.
        None if !ctrl_or_super => return None,
        _ => {}
    }
    let key = if spanish {
        match (symbol, shift) {
            ('\'', false) => Minus,
            ('-', false) => Slash,
            (',', false) => Comma,
            ('.', false) => Period,
            ('!', true) => Digit1,
            ('"', true) => Digit2,
            ('#', true) => Digit3,
            ('$', true) => Digit4,
            ('%', true) => Digit5,
            ('&', true) => Digit6,
            ('/', true) => Digit7,
            ('(', true) => Digit8,
            (')', true) => Digit9,
            ('=', true) => Digit0,
            ('?', true) => Minus,
            ('_', true) => Slash,
            (';', true) => Comma,
            (':', true) => Period,
            _ => return None,
        }
    } else if shift {
        match symbol {
            '!' => Digit1,
            '@' => Digit2,
            '#' => Digit3,
            '$' => Digit4,
            '%' => Digit5,
            '^' => Digit6,
            '&' => Digit7,
            '*' => Digit8,
            '(' => Digit9,
            ')' => Digit0,
            '_' => Minus,
            '+' => Equal,
            '{' => LeftBracket,
            '}' => RightBracket,
            '|' => Backslash,
            ':' => Semicolon,
            '"' => Apostrophe,
            '<' => Comma,
            '>' => Period,
            '?' => Slash,
            '~' => Grave,
            _ => return None,
        }
    } else {
        // A shifted-US symbol typed without Shift is another layout's key.
        key_from_name(name)?
    };
    Some((key, shift))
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
        assert_eq!(ed.action(Button::Extra1), Some(&Action::Disabled));
        assert_eq!(
            ed.action(Button::Extra2),
            Some(&Action::LayerToggle { layer: 2 })
        );
        assert_eq!(ed.profile().layers[1].name, "");
    }

    #[test]
    fn removing_a_layer_reports_disabled_bindings_and_keeps_custom_names() {
        let mut ed = editor();
        ed.add_layer();
        ed.add_layer();
        // A custom name that looks like a default one for another position.
        ed.draft.profiles[0].layers[0].name = "Layer 3".into();
        ed.select_layer(0);
        ed.set_action_kind(Button::Extra1, ActionKind::LayerHold);
        ed.select_layer(1);
        assert_eq!(ed.remove_layer(), vec![(1, Button::Extra1)]);
        assert_eq!(ed.profile().layers[0].name, "Layer 3");
    }

    #[test]
    fn only_default_layers_shift_inherited_ones() {
        let mut ed = editor();
        assert!(!ed.removal_shifts_inherited());
        ed.add_profile("Firefox", firefox());
        assert!(!ed.removal_shifts_inherited());
        ed.select_profile(0);
        assert!(ed.removal_shifts_inherited());
    }

    #[test]
    fn positional_layer_names_are_stored_empty() {
        let mut ed = editor();
        assert_eq!(ed.draft.profiles[0].layers[0].name, "");
        assert!(!ed.is_dirty());
        ed.add_layer();
        assert_eq!(ed.profile().layers[1].name, "");
    }

    #[test]
    fn typed_numbers() {
        assert_eq!(parse_delay(" 120 "), Some(120));
        for bad in ["", "abc", "-5", "1.5", "2 s", "5000000000", "+1"] {
            assert_eq!(parse_delay(bad), None, "{bad:?}");
        }
        assert_eq!(ScrollField::Speed.parse("1000"), Some(1000.0));
        assert_eq!(ScrollField::Speed.parse("0.5"), Some(0.5));
        assert_eq!(ScrollField::Speed.parse("0"), None);
        assert_eq!(ScrollField::Speed.parse("1001"), None);
        assert_eq!(ScrollField::Acceleration.parse("10000"), Some(10_000.0));
        assert_eq!(ScrollField::Inertia.parse("5001"), None);
        assert_eq!(ScrollField::Steps.parse("100"), Some(100.0));
        assert_eq!(ScrollField::Steps.parse("2.5"), None);
        assert_eq!(ScrollField::Repeat.parse("0"), Some(0.0));
        assert_eq!(ScrollField::Repeat.parse("5"), None);
        assert_eq!(ScrollField::Repeat.parse("nan"), None);
    }

    #[test]
    fn typing_a_maximum_does_not_lower_the_speed() {
        let mut action = default_scroll(ScrollDirection::Down);
        ScrollField::MaxSpeed.set_typed(&mut action, 1.0);
        assert_eq!(ScrollField::Speed.get(&action), Some(30.0));
        ScrollField::Speed.set_typed(&mut action, 750.0);
        assert_eq!(ScrollField::MaxSpeed.get(&action), Some(750.0));
    }

    #[test]
    fn us_symbols_record_as_base_key_plus_shift() {
        let us = |c: &str, shift| recorded_key(c, Some(c), shift, false, false);
        let shifted = "!@#$%^&*()_+{}|:\"<>?~";
        let base = "1234567890-=[]\\;',./`";
        for (symbol, base) in shifted.chars().zip(base.chars()) {
            let key = key_from_name(&base.to_string()).expect("base key");
            assert_eq!(us(&symbol.to_string(), true), Some((key, true)), "{symbol}");
            assert_eq!(us(&base.to_string(), false), Some((key, false)), "{base}");
        }
        assert_eq!(us("a", true), Some((Key::A, true)));
        assert_eq!(us("tab", true), Some((Key::Tab, true)));
        // Ctrl suppresses the character.
        assert_eq!(
            recorded_key("[", None, false, true, false),
            Some((Key::LeftBracket, false))
        );
    }

    #[test]
    fn spanish_layout_characters() {
        let es =
            |name: &str, typed: Option<&str>, shift| recorded_key(name, typed, shift, false, true);
        assert_eq!(es("a", Some("a"), false), Some((Key::A, false)));
        assert_eq!(es("7", Some("7"), false), Some((Key::Digit7, false)));
        for (symbol, digit) in [("\"", Key::Digit2), ("/", Key::Digit7), ("=", Key::Digit0)] {
            assert_eq!(es(symbol, Some(symbol), true), Some((digit, true)));
        }
        // What GPUI reports for +, ñ, ´ (dead), ç, ¡ and ¿.
        assert_eq!(es("+", Some("+"), false), None);
        assert_eq!(es(";", Some("ñ"), false), None);
        assert_eq!(es("'", None, false), None);
        assert_eq!(es("\\", Some("ç"), false), None);
        assert_eq!(es("exclamdown", Some("¡"), false), None);
        assert_eq!(es("questiondown", Some("¿"), true), None);
        // The same guesses are refused without knowing the layout.
        assert_eq!(recorded_key("+", Some("+"), false, false, false), None);
        assert_eq!(recorded_key(";", Some("ñ"), false, false, false), None);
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

    fn rejected(ed: &Editor) -> (Option<usize>, Place) {
        let invalid = ed.invalid().expect("the draft is valid");
        (invalid.profile, invalid.place)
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
        assert_eq!(ed.profile().matches, vec![AppMatch::default()]);
        assert_eq!(rejected(&ed), (Some(2), Place::Matches));
    }

    #[test]
    fn duplicating_default_asks_for_an_app() {
        let mut ed = editor();
        ed.duplicate_profile("Default copy");
        assert_eq!(rejected(&ed), (Some(1), Place::Matches));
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
    fn invalid_says_where_the_draft_is_wrong() {
        let mut ed = editor();
        assert_eq!(ed.invalid(), None);
        for (button, incomplete) in [
            (Button::Back, ActionKind::Keys),
            (Button::Forward, ActionKind::Run),
            (Button::Middle, ActionKind::Sequence),
        ] {
            ed.set_action_kind(button, incomplete);
            let place = Place::Binding {
                layer: 0,
                button,
                step: None,
            };
            assert_eq!(rejected(&ed), (Some(0), place));
            ed.set_action_kind(button, ActionKind::Unset);
        }
        assert!(ed.add_profile("Firefox", firefox()));
        ed.draft.profiles[1].name = "default".into();
        assert_eq!(rejected(&ed), (Some(1), Place::Name));
        ed.draft.version += 1;
        assert_eq!(rejected(&ed), (None, Place::Other));
    }

    #[test]
    fn a_recent_app_never_matches_an_empty_name() {
        let mut app = AppInfo {
            process_name: "  firefox  ".into(),
            window_class: Some("Navigator".into()),
            title: None,
        };
        let by_process = AppMatch {
            process: Some("firefox".into()),
            ..AppMatch::default()
        };
        assert_eq!(recent_entry(&app), Some(("firefox".into(), by_process)));
        app.process_name = "  ".into();
        let by_class = AppMatch {
            class: Some("Navigator".into()),
            ..AppMatch::default()
        };
        assert_eq!(recent_entry(&app), Some(("Navigator".into(), by_class)));
        app.window_class = Some(" ".into());
        assert_eq!(recent_entry(&app), None);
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

    #[test]
    fn a_shadowed_profile_is_pointed_out() {
        let mut editor = Editor::new(Config::default());
        let firefox = |title: Option<&str>| AppMatch {
            process: Some("Firefox".into()),
            title_contains: title.map(str::to_string),
            ..Default::default()
        };
        editor.add_profile("a", firefox(None));
        assert_eq!(editor.shadowed_by(), None);
        editor.add_profile("b", firefox(Some("docs")));
        assert_eq!(editor.shadowed_by(), Some("a"));
        // Another way in that nothing earlier takes.
        editor.profile_mut().matches.push(AppMatch {
            process: Some("code".into()),
            ..Default::default()
        });
        assert_eq!(editor.shadowed_by(), None);
        // The more general one still applies after the specific one.
        editor.draft.profiles.swap(1, 2);
        editor.profile_mut().matches.truncate(1);
        editor.select_profile(2);
        assert_eq!(editor.shadowed_by(), None);
    }

    #[test]
    fn only_the_usual_and_the_bound_buttons_have_rows() {
        let mut ed = editor();
        let none = BTreeSet::new();
        assert_eq!(ed.visible_buttons(&none), BASE_ROWS);
        ed.set_action_kind(Button::Extra2, ActionKind::Disabled);
        ed.add_layer();
        ed.set_action_kind(Button::Key(Key::F13), ActionKind::Disabled);
        ed.select_layer(0);
        let rows = ed.visible_buttons(&none);
        assert_eq!(rows.len(), BASE_ROWS.len() + 2);
        assert_eq!(rows.last(), Some(&Button::Key(Key::F13)));

        assert!(ed.add_profile("Firefox", firefox()));
        assert_eq!(ed.visible_buttons(&none), rows, "inherited from Default");
        ed.profile_mut().inherit_default = false;
        assert_eq!(ed.visible_buttons(&none), BASE_ROWS);
        let added = BTreeSet::from([Button::Extra11]);
        assert!(ed.visible_buttons(&added).contains(&Button::Extra11));
    }

    #[test]
    fn step_edits() {
        let mut steps: Vec<SequenceStep> = [1, 2, 3].map(|ms| SequenceStep::Delay { ms }).into();
        let order = |steps: &[SequenceStep]| -> Vec<u32> {
            steps
                .iter()
                .map(|s| match s {
                    SequenceStep::Delay { ms } => *ms,
                    _ => 0,
                })
                .collect()
        };
        assert_eq!(StepEdit::Up(0).apply(&mut steps), None);
        assert_eq!(StepEdit::Down(2).apply(&mut steps), None);
        assert_eq!(StepEdit::Down(0).apply(&mut steps), Some(1));
        assert_eq!(order(&steps), [2, 1, 3]);
        assert_eq!(StepEdit::Duplicate(2).apply(&mut steps), Some(3));
        assert_eq!(StepEdit::Insert(0).apply(&mut steps), Some(0));
        assert_eq!(order(&steps), [0, 2, 1, 3, 3]);
        assert_eq!(StepEdit::Remove(4).apply(&mut steps), Some(3));
        assert_eq!(StepEdit::Up(1).apply(&mut steps), Some(0));
        assert_eq!(order(&steps), [2, 0, 1, 3]);
        let mut full = vec![SequenceStep::Delay { ms: 1 }; MAX_STEPS];
        assert_eq!(StepEdit::Insert(0).apply(&mut full), None);
        assert_eq!(StepEdit::Duplicate(0).apply(&mut full), None);
    }

    #[test]
    fn run_modes() {
        let mut action = ActionKind::Sequence.build(Button::Back, 1).unwrap();
        let state = |action: &Action, counting| match action {
            Action::Sequence {
                playback,
                times,
                gap_ms,
                ..
            } => (RunMode::of(*playback, *times, counting), *times, *gap_ms),
            _ => panic!("not a macro"),
        };
        assert_eq!(state(&action, false), (RunMode::Once, 1, 0));
        RunMode::Times.apply(&mut action);
        assert_eq!(state(&action, false), (RunMode::Times, 2, 0));
        if let Action::Sequence { gap_ms, times, .. } = &mut action {
            (*gap_ms, *times) = (30, 1);
        }
        assert_eq!(state(&action, true).0, RunMode::Times);
        RunMode::Toggle.apply(&mut action);
        assert_eq!(state(&action, false), (RunMode::Toggle, 1, 30));
        RunMode::Once.apply(&mut action);
        assert_eq!(state(&action, false), (RunMode::Once, 1, 30));
    }

    #[test]
    fn macro_errors_name_the_step() {
        let mut ed = editor();
        ed.set_action_kind(Button::Back, ActionKind::Sequence);
        assert!(ed.invalid().expect("empty").empty_macro);
        if let Some(Action::Sequence { steps, .. }) = ed.action_mut(Button::Back) {
            steps.push(SequenceStep::Delay { ms: 1 });
            steps.push(SequenceStep::Keys { keys: vec![] });
        }
        let place = Place::Binding {
            layer: 0,
            button: Button::Back,
            step: Some(1),
        };
        assert_eq!(rejected(&ed), (Some(0), place));
    }

    #[test]
    fn actions_of_a_key_trigger_press_a_mouse_button() {
        assert_eq!(
            ActionKind::Button.build(Button::Key(Key::F13), 1),
            Some(Action::Button {
                button: Button::Middle
            })
        );
    }
}
