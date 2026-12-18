//! The remapping state machine.
//!
//! A backend owns the event loop. For every intercepted button/wheel event it calls
//! [`Engine::handle`], forwards the original event if told [`Disposition::Pass`], and
//! injects the returned [`OutputEvent`]s in order. It also calls [`Engine::tick`]
//! whenever `now >= next_deadline()` (smooth scrolling, key repeat, sequence delays),
//! and [`Engine::set_active_app`] when focus changes.
//!
//! # Rules
//!
//! **Resolution.** For a button, the binding is looked up in: the active layer of the
//! active profile → layer 1 of the active profile → (if `inherit_default` and the
//! active profile is not the Default one) the Default profile's layer with the same
//! number, then its layer 1. No binding, or `Action::Default` found first, means Pass.
//! Disabled profiles never become active.
//!
//! **Press/release pairing.** The action chosen on ButtonDown is remembered per
//! button and its ButtonUp is handled by that same action, even if the profile,
//! layer or config changed in between. A ButtonUp without a remembered press is
//! Passed. Repeated ButtonDown of an already-held button (key-repeat style) is
//! Consumed without effect when the first press was consumed. A consumed press that
//! `set_config` or `set_paused(true)` releases early leaves a one-shot marker, so its
//! next physical ButtonUp is Consumed (and then forgotten) instead of passed through.
//!
//! **Wheel input.** `InputEvent::Wheel` maps to `WheelUp/Down/Left/Right` by sign.
//! If that wheel button has a binding, the event is Consumed and the binding runs as
//! a press immediately followed by a release (hold-style actions such as `Button`
//! or `Keys{mode: Hold}` therefore tap). Hi-res wheels send fractions of a notch: the
//! engine accumulates per direction and fires once per full 120 units; partial
//! accumulations are still Consumed. A reversal zeroes the opposite direction's
//! accumulator on the same axis, and at most 16 fires are performed per
//! `InputEvent::Wheel` (any excess is dropped). `Scroll` bound to a wheel button
//! sends `steps` notches per fire regardless of `mode`. A `Run` binding spawns at
//! most once per `InputEvent::Wheel`, regardless of how many notches fire.
//!
//! **Outputs.** Keyboard keys and mouse buttons are reference-counted engine-wide:
//! a down is emitted only on a 0→1 transition and an up only on 1→0. Releasing one
//! source therefore never releases an output another held source still needs.
//! Tap-style actions (`Keys{Tap}`, `DoubleClick`, and the `Keys`/`Click` sequence
//! steps) are net-zero: if their output is already held by another binding, their
//! down/up pair cancels in the count and emits no events at all rather than
//! releasing and re-pressing the held output.
//!
//! **Actions** (press = ButtonDown or a wheel fire):
//! - `Default`: Pass. `Disabled`: Consume, no output.
//! - `Button{b}`: press → `Button{b, true}`, release → `Button{b, false}`.
//! - `DoubleClick{b}`: press → down, up, down, up. Release → nothing.
//! - `Keys{Tap}`: press → all keys down in order then up in reverse. Release → nothing.
//! - `Keys{Hold}`: press → downs in order; release → ups in reverse.
//! - `Scroll{Smooth}`: while held, emit `Wheel` events at `rate_hz`. Speed starts at
//!   `speed` notches/s and grows by `acceleration` per second up to `max_speed`.
//!   Emitted units accumulate fractions, so over time Σdelta = ∫speed·120 dt exactly
//!   (± 1 unit). The first event goes out on press (one interval's worth). On release,
//!   if `inertia_ms > 0` the speed decays as `v·e^(-t/inertia_ms)` until it is below
//!   0.5 notches/s; otherwise output stops at once. Pressing again during inertia
//!   restarts from `speed`. Up/Right are positive, Down/Left negative.
//! - `Scroll{Steps}`: press → one `Wheel` of `steps*120`. If `repeat_ms > 0`, repeat
//!   every `repeat_ms` after a first delay of `2*repeat_ms` while held.
//! - `LayerHold{n}`: layer n active from press until release. If several are held,
//!   the most recently pressed wins; releasing it reveals the previous one.
//! - `LayerToggle{n}`: press → toggled layer becomes n, or 1 if it was already n.
//! - `LayerNext`: press → toggled layer cycles 1..=len.
//!   (The active layer is the top held LayerHold, else the toggled layer.)
//! - `Run{argv}`: press → `Spawn{argv}`.
//! - `Sequence`: press → run steps; `Delay` schedules the rest via `next_deadline`.
//!   A new press of the same button while running restarts it after first releasing
//!   anything the sequence holds down. A sequence `KeyUp` only releases a key that
//!   same sequence previously pressed with `KeyDown`; otherwise it is ignored.
//!
//! **Switching.** `set_active_app` changes the active profile and, only when the
//! resolved profile index changes, resets the toggled layer to 1 and the wheel
//! accumulators; it does not touch held buttons, which finish with their original
//! actions. `set_config` and `set_paused(true)` first release everything currently held
//! (keys, buttons, sequences; smooth scroll stops without inertia), flush any
//! reference-counted outputs still down, and return those release events. While paused
//! every event is Passed, except a one-shot swallowed ButtonUp for a consumed press
//! released earlier, which is Consumed.

use std::collections::BTreeSet;

use crate::config::{Action, Config, KeyMode, ScrollDirection, ScrollMode, SequenceStep};
use crate::input::{AppInfo, Button, InputEvent, Key, OutputEvent, Timestamp, WheelAxis};

const BUTTON_COUNT: usize = 12;
const KEY_COUNT: usize = Key::COUNT;
const ALL_KEYS: [Key; KEY_COUNT] = Key::ALL;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Disposition {
    /// Forward the original event unchanged.
    Pass,
    /// Drop the original event.
    Consume,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EngineOutput {
    pub disposition: Disposition,
    /// Inject these, in order, after deciding on the original event.
    pub events: Vec<OutputEvent>,
}

/// A reference to the binding that was chosen on press. Config changes release every
/// held button, so this index stays valid for as long as the press is remembered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ActionRef {
    profile: usize,
    layer: usize,
    button: Button,
}

impl ActionRef {
    fn action(self, config: &Config) -> Option<&Action> {
        config
            .profiles
            .get(self.profile)?
            .layers
            .get(self.layer)?
            .bindings
            .get(&self.button)
    }
}

#[derive(Debug, Clone, Copy)]
struct HeldButton {
    action: Option<ActionRef>,
}

#[derive(Debug, Clone, Copy)]
struct HeldSmooth {
    direction: ScrollDirection,
    rate_hz: u32,
    base_speed: f64,
    max_speed: f64,
    acceleration: f64,
    inertia_ms: u32,
    start: Timestamp,
    /// Ordinal of the next interval to emit (the press emits ordinal 0).
    next_index: u64,
    units_acc: f64,
}

#[derive(Debug, Clone, Copy)]
struct InertiaSmooth {
    direction: ScrollDirection,
    rate_hz: u32,
    speed0: f64,
    tau_secs: f64,
    anchor: Timestamp,
    /// Ordinal of the next interval to emit (starts at 1; emits [index-1, index]).
    next_index: u64,
    units_acc: f64,
}

#[derive(Debug, Clone, Copy)]
struct StepsScroll {
    direction: ScrollDirection,
    steps: u32,
    repeat_ms: u32,
    next_deadline: Timestamp,
}

#[derive(Debug, Clone, Copy)]
enum ScrollState {
    Held(HeldSmooth),
    Inertia(InertiaSmooth),
    Steps(StepsScroll),
}

struct SequenceRun {
    action: ActionRef,
    next_step: usize,
    deadline: Option<Timestamp>,
    held_keys: Vec<Key>,
}

#[derive(Debug, Clone, Copy)]
enum Activity {
    Sequence(usize),
    Scroll(usize),
}

/// See the module docs for the full behaviour. The config must already be validated.
pub struct Engine {
    config: Config,
    active_profile: usize,
    active_app: Option<AppInfo>,
    paused: bool,
    toggled_layer: usize,
    layer_holds: Vec<(Button, usize)>,
    held: [Option<HeldButton>; BUTTON_COUNT],
    scrolls: [Option<ScrollState>; BUTTON_COUNT],
    sequences: [Option<SequenceRun>; BUTTON_COUNT],
    wheel_accum: [u32; 4],
    swallow_next_up: [bool; BUTTON_COUNT],
    key_counts: [u32; KEY_COUNT],
    button_counts: [u32; BUTTON_COUNT],
}

impl Engine {
    pub fn new(config: Config) -> Self {
        Engine {
            config,
            active_profile: 0,
            active_app: None,
            paused: false,
            toggled_layer: 1,
            layer_holds: Vec::with_capacity(BUTTON_COUNT),
            held: std::array::from_fn(|_| None),
            scrolls: std::array::from_fn(|_| None),
            sequences: std::array::from_fn(|_| None),
            wheel_accum: [0; 4],
            swallow_next_up: [false; BUTTON_COUNT],
            key_counts: [0; KEY_COUNT],
            button_counts: [0; BUTTON_COUNT],
        }
    }

    pub fn config(&self) -> &Config {
        &self.config
    }

    /// Replace the config. Returns release events for everything held.
    pub fn set_config(&mut self, config: Config, now: Timestamp) -> Vec<OutputEvent> {
        let out = self.release_all(now);
        self.toggled_layer = 1;
        self.active_profile = match &self.active_app {
            Some(app) => config.profile_for(app),
            None => 0,
        };
        self.config = config;
        out
    }

    /// Returns release events when pausing with things held.
    pub fn set_paused(&mut self, paused: bool, now: Timestamp) -> Vec<OutputEvent> {
        let out = if paused && !self.paused {
            self.release_all(now)
        } else {
            Vec::new()
        };
        self.paused = paused;
        out
    }

    pub fn is_paused(&self) -> bool {
        self.paused
    }

    pub fn set_active_app(&mut self, app: &AppInfo, now: Timestamp) {
        let _ = now;
        let profile = self.config.profile_for(app);
        self.active_app = Some(app.clone());
        if profile != self.active_profile {
            self.active_profile = profile;
            self.toggled_layer = 1;
            self.wheel_accum = [0; 4];
        }
    }

    pub fn handle(&mut self, event: InputEvent, now: Timestamp) -> EngineOutput {
        if let InputEvent::ButtonUp(button) = event {
            let idx = button_index(button);
            if self.swallow_next_up[idx] {
                self.swallow_next_up[idx] = false;
                return EngineOutput {
                    disposition: Disposition::Consume,
                    events: Vec::new(),
                };
            }
        }
        if self.paused {
            return EngineOutput {
                disposition: Disposition::Pass,
                events: Vec::new(),
            };
        }
        match event {
            InputEvent::ButtonDown(button) => self.handle_button_down(button, now),
            InputEvent::ButtonUp(button) => self.handle_button_up(button, now),
            InputEvent::Wheel { axis, delta } => self.handle_wheel(axis, delta, now),
        }
    }

    /// Advance timers. Call when `now >= next_deadline()`; calling earlier is harmless.
    pub fn tick(&mut self, now: Timestamp) -> Vec<OutputEvent> {
        let mut out = Vec::new();
        if self.paused {
            return out;
        }
        loop {
            let mut best: Option<(Timestamp, Activity)> = None;
            for (i, run) in self.sequences.iter().enumerate() {
                if let Some(run) = run
                    && let Some(d) = run.deadline
                    && d <= now
                    && best.is_none_or(|(bd, _)| d < bd)
                {
                    best = Some((d, Activity::Sequence(i)));
                }
            }
            for (i, state) in self.scrolls.iter().enumerate() {
                if let Some(state) = state {
                    let d = scroll_deadline(state);
                    if d <= now && best.is_none_or(|(bd, _)| d < bd) {
                        best = Some((d, Activity::Scroll(i)));
                    }
                }
            }
            let Some((_, activity)) = best else {
                break;
            };
            match activity {
                Activity::Sequence(i) => self.tick_sequence_at(i, now, &mut out),
                Activity::Scroll(i) => self.tick_scroll_at(i, &mut out),
            }
        }
        out
    }

    /// When `tick` next needs to run, or `None` if nothing is scheduled.
    pub fn next_deadline(&self) -> Option<Timestamp> {
        if self.paused {
            return None;
        }
        let mut best: Option<Timestamp> = None;
        for run in self.sequences.iter().flatten() {
            if let Some(d) = run.deadline {
                best = Some(best.map_or(d, |b| b.min(d)));
            }
        }
        for state in self.scrolls.iter().flatten() {
            let d = scroll_deadline(state);
            best = Some(best.map_or(d, |b| b.min(d)));
        }
        best
    }

    /// Name of the active profile.
    pub fn active_profile(&self) -> &str {
        self.config
            .profiles
            .get(self.active_profile)
            .map(|p| p.name.as_str())
            .unwrap_or("")
    }

    /// Active layer, 1-based.
    pub fn active_layer(&self) -> usize {
        self.layer_holds
            .last()
            .map(|(_, layer)| *layer)
            .unwrap_or(self.toggled_layer)
    }

    /// Every button bound to something other than `Action::Default` in any enabled
    /// profile and layer. Backends use it to decide what to intercept.
    pub fn bound_buttons(&self) -> BTreeSet<Button> {
        let mut set = BTreeSet::new();
        for profile in &self.config.profiles {
            if !profile.enabled {
                continue;
            }
            for layer in &profile.layers {
                for (button, action) in &layer.bindings {
                    if !matches!(action, Action::Default) {
                        set.insert(*button);
                    }
                }
            }
        }
        set
    }

    fn handle_button_down(&mut self, button: Button, now: Timestamp) -> EngineOutput {
        let idx = button_index(button);
        self.swallow_next_up[idx] = false;
        if let Some(held) = self.held[idx] {
            let disposition = if held.action.is_some() {
                Disposition::Consume
            } else {
                Disposition::Pass
            };
            return EngineOutput {
                disposition,
                events: Vec::new(),
            };
        }
        match self.resolve(button) {
            None => {
                self.held[idx] = Some(HeldButton { action: None });
                EngineOutput {
                    disposition: Disposition::Pass,
                    events: Vec::new(),
                }
            }
            Some(aref) => {
                self.held[idx] = Some(HeldButton { action: Some(aref) });
                let mut events = Vec::new();
                self.press_action(button, aref, now, false, &mut events);
                EngineOutput {
                    disposition: Disposition::Consume,
                    events,
                }
            }
        }
    }

    fn handle_button_up(&mut self, button: Button, now: Timestamp) -> EngineOutput {
        let idx = button_index(button);
        let Some(held) = self.held[idx].take() else {
            return EngineOutput {
                disposition: Disposition::Pass,
                events: Vec::new(),
            };
        };
        match held.action {
            None => EngineOutput {
                disposition: Disposition::Pass,
                events: Vec::new(),
            },
            Some(aref) => {
                let mut events = Vec::new();
                self.release_action(button, aref, now, false, false, &mut events);
                EngineOutput {
                    disposition: Disposition::Consume,
                    events,
                }
            }
        }
    }

    fn handle_wheel(&mut self, axis: WheelAxis, delta: i32, now: Timestamp) -> EngineOutput {
        if delta == 0 {
            return EngineOutput {
                disposition: Disposition::Pass,
                events: Vec::new(),
            };
        }
        let (button, dir_idx, opposite_idx) = match (axis, delta > 0) {
            (WheelAxis::Vertical, true) => (Button::WheelUp, 0, 1),
            (WheelAxis::Vertical, false) => (Button::WheelDown, 1, 0),
            (WheelAxis::Horizontal, false) => (Button::WheelLeft, 2, 3),
            (WheelAxis::Horizontal, true) => (Button::WheelRight, 3, 2),
        };
        self.wheel_accum[opposite_idx] = 0;
        let Some(aref) = self.resolve(button) else {
            self.wheel_accum[dir_idx] = 0;
            return EngineOutput {
                disposition: Disposition::Pass,
                events: Vec::new(),
            };
        };
        let total = self.wheel_accum[dir_idx].saturating_add(delta.unsigned_abs());
        let fires = (total / 120).min(16);
        self.wheel_accum[dir_idx] = total % 120;
        let is_run = matches!(aref.action(&self.config), Some(Action::Run { .. }));
        let action_fires = if is_run { fires.min(1) } else { fires };
        let mut events = Vec::new();
        for _ in 0..action_fires {
            self.press_action(button, aref, now, true, &mut events);
            self.release_action(button, aref, now, true, false, &mut events);
        }
        EngineOutput {
            disposition: Disposition::Consume,
            events,
        }
    }

    fn resolve(&self, button: Button) -> Option<ActionRef> {
        let profile_idx = self.active_profile;
        let layer_idx = self.active_layer().saturating_sub(1);

        match self.lookup_one(profile_idx, layer_idx, button) {
            Lookup::Pass => return None,
            Lookup::Action(r) => return Some(r),
            Lookup::NotFound => {}
        }
        if layer_idx != 0 {
            match self.lookup_one(profile_idx, 0, button) {
                Lookup::Pass => return None,
                Lookup::Action(r) => return Some(r),
                Lookup::NotFound => {}
            }
        }
        if profile_idx != 0
            && let Some(profile) = self.config.profiles.get(profile_idx)
            && profile.inherit_default
        {
            match self.lookup_one(0, layer_idx, button) {
                Lookup::Pass => return None,
                Lookup::Action(r) => return Some(r),
                Lookup::NotFound => {}
            }
            if layer_idx != 0 {
                match self.lookup_one(0, 0, button) {
                    Lookup::Pass => return None,
                    Lookup::Action(r) => return Some(r),
                    Lookup::NotFound => {}
                }
            }
        }
        None
    }

    fn lookup_one(&self, profile_idx: usize, layer_idx: usize, button: Button) -> Lookup {
        let Some(profile) = self.config.profiles.get(profile_idx) else {
            return Lookup::NotFound;
        };
        if !profile.enabled {
            return Lookup::NotFound;
        }
        let Some(action) = profile
            .layers
            .get(layer_idx)
            .and_then(|layer| layer.bindings.get(&button))
        else {
            return Lookup::NotFound;
        };
        if matches!(action, Action::Default) {
            Lookup::Pass
        } else {
            Lookup::Action(ActionRef {
                profile: profile_idx,
                layer: layer_idx,
                button,
            })
        }
    }

    fn press_action(
        &mut self,
        source: Button,
        aref: ActionRef,
        now: Timestamp,
        from_wheel: bool,
        out: &mut Vec<OutputEvent>,
    ) {
        if matches!(
            aref.action(&self.config),
            None | Some(Action::Default) | Some(Action::Disabled)
        ) {
            return;
        }
        let target_button = match aref.action(&self.config) {
            Some(Action::Button { button }) => Some(*button),
            _ => None,
        };
        if let Some(button) = target_button {
            button_down(&mut self.button_counts, button, out);
            return;
        }
        let double = match aref.action(&self.config) {
            Some(Action::DoubleClick { button }) => Some(*button),
            _ => None,
        };
        if let Some(button) = double {
            button_down(&mut self.button_counts, button, out);
            button_up(&mut self.button_counts, button, out);
            button_down(&mut self.button_counts, button, out);
            button_up(&mut self.button_counts, button, out);
            return;
        }
        let keys_mode = match aref.action(&self.config) {
            Some(Action::Keys { mode, .. }) => Some(*mode),
            _ => None,
        };
        if let Some(mode) = keys_mode {
            if let Some(Action::Keys { keys, .. }) = aref.action(&self.config) {
                match mode {
                    KeyMode::Tap => {
                        for key in keys {
                            key_down(&mut self.key_counts, *key, out);
                        }
                        for key in keys.iter().rev() {
                            key_up(&mut self.key_counts, *key, out);
                        }
                    }
                    KeyMode::Hold => {
                        for key in keys {
                            key_down(&mut self.key_counts, *key, out);
                        }
                    }
                }
            }
            return;
        }
        let scroll_params = match aref.action(&self.config) {
            Some(Action::Scroll {
                direction,
                mode,
                speed,
                max_speed,
                acceleration,
                inertia_ms,
                rate_hz,
                steps,
                repeat_ms,
            }) => Some(ScrollParams {
                direction: *direction,
                mode: *mode,
                speed: *speed,
                max_speed: *max_speed,
                acceleration: *acceleration,
                inertia_ms: *inertia_ms,
                rate_hz: *rate_hz,
                steps: *steps,
                repeat_ms: *repeat_ms,
            }),
            _ => None,
        };
        if let Some(params) = scroll_params {
            self.press_scroll(source, params, now, from_wheel, out);
            return;
        }
        let hold_layer = match aref.action(&self.config) {
            Some(Action::LayerHold { layer }) => Some(*layer),
            _ => None,
        };
        if let Some(layer) = hold_layer {
            self.layer_holds.push((source, layer));
            return;
        }
        let toggle_layer = match aref.action(&self.config) {
            Some(Action::LayerToggle { layer }) => Some(*layer),
            _ => None,
        };
        if let Some(layer) = toggle_layer {
            if self.toggled_layer == layer {
                self.toggled_layer = 1;
            } else {
                self.toggled_layer = layer;
            }
            return;
        }
        if matches!(aref.action(&self.config), Some(Action::LayerNext)) {
            let len = self
                .config
                .profiles
                .get(self.active_profile)
                .map(|p| p.layers.len())
                .unwrap_or(0);
            if len == 0 || self.toggled_layer >= len {
                self.toggled_layer = 1;
            } else {
                self.toggled_layer += 1;
            }
            return;
        }
        let argv = match aref.action(&self.config) {
            Some(Action::Run { argv }) => Some(argv.clone()),
            _ => None,
        };
        if let Some(argv) = argv {
            out.push(OutputEvent::Spawn { argv });
            return;
        }
        let is_sequence = matches!(aref.action(&self.config), Some(Action::Sequence { .. }));
        if is_sequence {
            self.start_sequence(source, aref, now, out);
        }
    }

    fn release_action(
        &mut self,
        source: Button,
        aref: ActionRef,
        now: Timestamp,
        from_wheel: bool,
        stop_scroll: bool,
        out: &mut Vec<OutputEvent>,
    ) {
        let target_button = match aref.action(&self.config) {
            Some(Action::Button { button }) => Some(*button),
            _ => None,
        };
        if let Some(button) = target_button {
            button_up(&mut self.button_counts, button, out);
            return;
        }
        let keys_hold = match aref.action(&self.config) {
            Some(Action::Keys {
                keys,
                mode: KeyMode::Hold,
            }) => {
                for key in keys.iter().rev() {
                    key_up(&mut self.key_counts, *key, out);
                }
                true
            }
            _ => false,
        };
        if keys_hold {
            return;
        }
        let is_scroll = matches!(aref.action(&self.config), Some(Action::Scroll { .. }));
        if is_scroll {
            self.release_scroll(source, now, from_wheel, stop_scroll);
            return;
        }
        let is_layer_hold = matches!(aref.action(&self.config), Some(Action::LayerHold { .. }));
        if is_layer_hold
            && let Some(pos) = self
                .layer_holds
                .iter()
                .rposition(|&(button, _)| button == source)
        {
            self.layer_holds.remove(pos);
        }
    }

    fn press_scroll(
        &mut self,
        source: Button,
        params: ScrollParams,
        now: Timestamp,
        from_wheel: bool,
        out: &mut Vec<OutputEvent>,
    ) {
        if from_wheel {
            // A Scroll bound to a wheel button always sends steps per fire.
            emit_wheel_steps(params.direction, params.steps, out);
            return;
        }
        let idx = button_index(source);
        match params.mode {
            ScrollMode::Smooth => {
                let dt = 1.0 / params.rate_hz as f64;
                let mut held = HeldSmooth {
                    direction: params.direction,
                    rate_hz: params.rate_hz,
                    base_speed: params.speed,
                    max_speed: params.max_speed,
                    acceleration: params.acceleration,
                    inertia_ms: params.inertia_ms,
                    start: now,
                    next_index: 1,
                    units_acc: 0.0,
                };
                let units =
                    integrate_linear(params.speed, params.acceleration, dt, params.max_speed)
                        * 120.0;
                accumulate_units(params.direction, &mut held.units_acc, units, out);
                self.scrolls[idx] = Some(ScrollState::Held(held));
            }
            ScrollMode::Steps => {
                emit_wheel_steps(params.direction, params.steps, out);
                if params.repeat_ms > 0 {
                    let due = now.0.saturating_add(2 * params.repeat_ms as u64 * 1000);
                    self.scrolls[idx] = Some(ScrollState::Steps(StepsScroll {
                        direction: params.direction,
                        steps: params.steps,
                        repeat_ms: params.repeat_ms,
                        next_deadline: Timestamp(due),
                    }));
                } else {
                    self.scrolls[idx] = None;
                }
            }
        }
    }

    fn release_scroll(
        &mut self,
        source: Button,
        now: Timestamp,
        from_wheel: bool,
        stop_scroll: bool,
    ) {
        if from_wheel && !stop_scroll {
            return;
        }
        let idx = button_index(source);
        if stop_scroll {
            self.scrolls[idx] = None;
            return;
        }
        let Some(state) = self.scrolls[idx].take() else {
            return;
        };
        match state {
            ScrollState::Held(held) => {
                let elapsed = now.secs_since(held.start);
                let speed = (held.base_speed + held.acceleration * elapsed).min(held.max_speed);
                if held.inertia_ms > 0 && speed >= 0.5 {
                    let tau_secs = held.inertia_ms as f64 / 1000.0;
                    self.scrolls[idx] = Some(ScrollState::Inertia(InertiaSmooth {
                        direction: held.direction,
                        rate_hz: held.rate_hz,
                        speed0: speed,
                        tau_secs,
                        anchor: now,
                        next_index: 1,
                        units_acc: held.units_acc,
                    }));
                }
            }
            ScrollState::Inertia(inertia) => {
                self.scrolls[idx] = Some(ScrollState::Inertia(inertia));
            }
            ScrollState::Steps(_) => {}
        }
    }

    fn start_sequence(
        &mut self,
        source: Button,
        aref: ActionRef,
        now: Timestamp,
        out: &mut Vec<OutputEvent>,
    ) {
        let idx = button_index(source);
        self.finish_sequence(idx, out);
        self.sequences[idx] = Some(SequenceRun {
            action: aref,
            next_step: 0,
            deadline: None,
            held_keys: Vec::new(),
        });
        self.advance_sequence(idx, now, out);
    }

    fn finish_sequence(&mut self, idx: usize, out: &mut Vec<OutputEvent>) {
        if let Some(run) = self.sequences[idx].take() {
            for key in run.held_keys.iter().rev() {
                key_up(&mut self.key_counts, *key, out);
            }
        }
    }

    fn tick_sequence_at(&mut self, idx: usize, now: Timestamp, out: &mut Vec<OutputEvent>) {
        let due = self.sequences[idx]
            .as_ref()
            .and_then(|run| run.deadline)
            .is_some_and(|deadline| deadline <= now);
        if !due {
            return;
        }
        if let Some(run) = self.sequences[idx].as_mut() {
            run.deadline = None;
        }
        self.advance_sequence(idx, now, out);
    }

    fn advance_sequence(&mut self, idx: usize, now: Timestamp, out: &mut Vec<OutputEvent>) {
        loop {
            let Some(run) = self.sequences[idx].as_ref() else {
                return;
            };
            let aref = run.action;
            let next_step = run.next_step;
            let step_next = match aref.action(&self.config) {
                Some(Action::Sequence { steps }) => match steps.get(next_step) {
                    None => StepNext::Finish,
                    Some(SequenceStep::Keys { keys }) => {
                        for key in keys {
                            key_down(&mut self.key_counts, *key, out);
                        }
                        for key in keys.iter().rev() {
                            key_up(&mut self.key_counts, *key, out);
                        }
                        StepNext::Continue
                    }
                    Some(SequenceStep::KeyDown { key }) => StepNext::KeyDown(*key),
                    Some(SequenceStep::KeyUp { key }) => StepNext::KeyUp(*key),
                    Some(SequenceStep::Click { button }) => StepNext::Click(*button),
                    Some(SequenceStep::Delay { ms }) => StepNext::Delay(*ms),
                },
                _ => StepNext::Finish,
            };
            match step_next {
                StepNext::Finish => {
                    self.finish_sequence(idx, out);
                    return;
                }
                StepNext::Continue => {
                    if let Some(run) = self.sequences[idx].as_mut() {
                        run.next_step = next_step + 1;
                    }
                }
                StepNext::KeyDown(key) => {
                    key_down(&mut self.key_counts, key, out);
                    if let Some(run) = self.sequences[idx].as_mut() {
                        run.held_keys.push(key);
                        run.next_step = next_step + 1;
                    }
                }
                StepNext::KeyUp(key) => {
                    if let Some(run) = self.sequences[idx].as_mut() {
                        if let Some(pos) = run.held_keys.iter().rposition(|&k| k == key) {
                            run.held_keys.remove(pos);
                            key_up(&mut self.key_counts, key, out);
                        }
                        run.next_step = next_step + 1;
                    }
                }
                StepNext::Click(button) => {
                    button_down(&mut self.button_counts, button, out);
                    button_up(&mut self.button_counts, button, out);
                    if let Some(run) = self.sequences[idx].as_mut() {
                        run.next_step = next_step + 1;
                    }
                }
                StepNext::Delay(ms) => {
                    if let Some(run) = self.sequences[idx].as_mut() {
                        run.next_step = next_step + 1;
                    }
                    if ms == 0 {
                        continue;
                    }
                    let due = now.0.saturating_add(ms as u64 * 1000);
                    if let Some(run) = self.sequences[idx].as_mut() {
                        run.deadline = Some(Timestamp(due));
                    }
                    return;
                }
            }
        }
    }

    fn tick_scroll_at(&mut self, idx: usize, out: &mut Vec<OutputEvent>) {
        let Some(state) = self.scrolls[idx] else {
            return;
        };
        match state {
            ScrollState::Held(mut held) => {
                if held.rate_hz == 0 {
                    self.scrolls[idx] = None;
                    return;
                }
                let k = held.next_index;
                let dt = 1.0 / held.rate_hz as f64;
                let a = k as f64 * dt;
                let speed_a = (held.base_speed + held.acceleration * a).min(held.max_speed);
                let units =
                    integrate_linear(speed_a, held.acceleration, dt, held.max_speed) * 120.0;
                accumulate_units(held.direction, &mut held.units_acc, units, out);
                held.next_index = k.saturating_add(1);
                self.scrolls[idx] = Some(ScrollState::Held(held));
            }
            ScrollState::Inertia(mut inertia) => {
                if inertia.rate_hz == 0 || inertia.tau_secs <= 0.0 {
                    self.scrolls[idx] = None;
                    return;
                }
                let k = inertia.next_index;
                let dt = 1.0 / inertia.rate_hz as f64;
                let a = (k - 1) as f64 * dt;
                let b = k as f64 * dt;
                let speed_a = inertia.speed0 * (-a / inertia.tau_secs).exp();
                if speed_a < 0.5 {
                    self.scrolls[idx] = None;
                    return;
                }
                let stop_t = inertia.tau_secs * (inertia.speed0 / 0.5).ln();
                let b_eff = b.min(stop_t);
                if b_eff > a {
                    let units = inertia.speed0
                        * inertia.tau_secs
                        * ((-a / inertia.tau_secs).exp() - (-b_eff / inertia.tau_secs).exp())
                        * 120.0;
                    accumulate_units(inertia.direction, &mut inertia.units_acc, units, out);
                }
                if b >= stop_t {
                    self.scrolls[idx] = None;
                } else {
                    inertia.next_index = k.saturating_add(1);
                    self.scrolls[idx] = Some(ScrollState::Inertia(inertia));
                }
            }
            ScrollState::Steps(mut steps) => {
                let inc = steps.repeat_ms as u64 * 1000;
                if inc == 0 {
                    self.scrolls[idx] = None;
                    return;
                }
                emit_wheel_steps(steps.direction, steps.steps, out);
                steps.next_deadline = Timestamp(steps.next_deadline.0.saturating_add(inc));
                self.scrolls[idx] = Some(ScrollState::Steps(steps));
            }
        }
    }

    fn release_all(&mut self, now: Timestamp) -> Vec<OutputEvent> {
        let mut out = Vec::new();
        for &button in &Button::ALL {
            let idx = button_index(button);
            if let Some(held) = self.held[idx].take() {
                if held.action.is_some() {
                    self.swallow_next_up[idx] = true;
                }
                if let Some(aref) = held.action {
                    self.release_action(button, aref, now, false, true, &mut out);
                }
            }
        }
        for idx in 0..BUTTON_COUNT {
            self.finish_sequence(idx, &mut out);
        }
        // Flush anything still counted as down (normally already released above,
        // but this guarantees no output is left stuck on config replacement/pause).
        for (idx, &key) in ALL_KEYS.iter().enumerate() {
            if self.key_counts[idx] > 0 {
                self.key_counts[idx] = 0;
                out.push(OutputEvent::Key {
                    key,
                    pressed: false,
                });
            }
        }
        for (idx, &button) in Button::ALL.iter().enumerate() {
            if self.button_counts[idx] > 0 {
                self.button_counts[idx] = 0;
                out.push(OutputEvent::Button {
                    button,
                    pressed: false,
                });
            }
        }
        self.scrolls.fill(None);
        self.layer_holds.clear();
        self.wheel_accum = [0; 4];
        out
    }
}

enum Lookup {
    NotFound,
    Pass,
    Action(ActionRef),
}

#[derive(Debug, Clone, Copy)]
struct ScrollParams {
    direction: ScrollDirection,
    mode: ScrollMode,
    speed: f64,
    max_speed: f64,
    acceleration: f64,
    inertia_ms: u32,
    rate_hz: u32,
    steps: u32,
    repeat_ms: u32,
}

enum StepNext {
    Continue,
    KeyDown(Key),
    KeyUp(Key),
    Click(Button),
    Delay(u32),
    Finish,
}

fn key_index(key: Key) -> usize {
    // Exhaustive so adding a Key variant fails to compile until it is mapped.
    match key {
        Key::Ctrl => 0,
        Key::Shift => 1,
        Key::Alt => 2,
        Key::Super => 3,
        Key::A => 4,
        Key::B => 5,
        Key::C => 6,
        Key::D => 7,
        Key::E => 8,
        Key::F => 9,
        Key::G => 10,
        Key::H => 11,
        Key::I => 12,
        Key::J => 13,
        Key::K => 14,
        Key::L => 15,
        Key::M => 16,
        Key::N => 17,
        Key::O => 18,
        Key::P => 19,
        Key::Q => 20,
        Key::R => 21,
        Key::S => 22,
        Key::T => 23,
        Key::U => 24,
        Key::V => 25,
        Key::W => 26,
        Key::X => 27,
        Key::Y => 28,
        Key::Z => 29,
        Key::Digit0 => 30,
        Key::Digit1 => 31,
        Key::Digit2 => 32,
        Key::Digit3 => 33,
        Key::Digit4 => 34,
        Key::Digit5 => 35,
        Key::Digit6 => 36,
        Key::Digit7 => 37,
        Key::Digit8 => 38,
        Key::Digit9 => 39,
        Key::F1 => 40,
        Key::F2 => 41,
        Key::F3 => 42,
        Key::F4 => 43,
        Key::F5 => 44,
        Key::F6 => 45,
        Key::F7 => 46,
        Key::F8 => 47,
        Key::F9 => 48,
        Key::F10 => 49,
        Key::F11 => 50,
        Key::F12 => 51,
        Key::F13 => 52,
        Key::F14 => 53,
        Key::F15 => 54,
        Key::F16 => 55,
        Key::F17 => 56,
        Key::F18 => 57,
        Key::F19 => 58,
        Key::F20 => 59,
        Key::F21 => 60,
        Key::F22 => 61,
        Key::F23 => 62,
        Key::F24 => 63,
        Key::Escape => 64,
        Key::Tab => 65,
        Key::CapsLock => 66,
        Key::Space => 67,
        Key::Enter => 68,
        Key::Backspace => 69,
        Key::Delete => 70,
        Key::Insert => 71,
        Key::Home => 72,
        Key::End => 73,
        Key::PageUp => 74,
        Key::PageDown => 75,
        Key::Up => 76,
        Key::Down => 77,
        Key::Left => 78,
        Key::Right => 79,
        Key::PrintScreen => 80,
        Key::ScrollLock => 81,
        Key::Pause => 82,
        Key::Menu => 83,
        Key::Minus => 84,
        Key::Equal => 85,
        Key::LeftBracket => 86,
        Key::RightBracket => 87,
        Key::Backslash => 88,
        Key::Semicolon => 89,
        Key::Apostrophe => 90,
        Key::Grave => 91,
        Key::Comma => 92,
        Key::Period => 93,
        Key::Slash => 94,
        Key::VolumeUp => 95,
        Key::VolumeDown => 96,
        Key::VolumeMute => 97,
        Key::MediaPlayPause => 98,
        Key::MediaNext => 99,
        Key::MediaPrevious => 100,
        Key::MediaStop => 101,
        Key::BrowserBack => 102,
        Key::BrowserForward => 103,
        Key::BrowserRefresh => 104,
        Key::BrowserHome => 105,
    }
}

fn key_down(counts: &mut [u32; KEY_COUNT], key: Key, out: &mut Vec<OutputEvent>) {
    let idx = key_index(key);
    if counts[idx] == 0 {
        out.push(OutputEvent::Key { key, pressed: true });
    }
    counts[idx] = counts[idx].saturating_add(1);
}

fn key_up(counts: &mut [u32; KEY_COUNT], key: Key, out: &mut Vec<OutputEvent>) {
    let idx = key_index(key);
    if counts[idx] > 0 {
        counts[idx] -= 1;
        if counts[idx] == 0 {
            out.push(OutputEvent::Key {
                key,
                pressed: false,
            });
        }
    }
}

fn button_down(counts: &mut [u32; BUTTON_COUNT], button: Button, out: &mut Vec<OutputEvent>) {
    let idx = button_index(button);
    if counts[idx] == 0 {
        out.push(OutputEvent::Button {
            button,
            pressed: true,
        });
    }
    counts[idx] = counts[idx].saturating_add(1);
}

fn button_up(counts: &mut [u32; BUTTON_COUNT], button: Button, out: &mut Vec<OutputEvent>) {
    let idx = button_index(button);
    if counts[idx] > 0 {
        counts[idx] -= 1;
        if counts[idx] == 0 {
            out.push(OutputEvent::Button {
                button,
                pressed: false,
            });
        }
    }
}

fn button_index(button: Button) -> usize {
    match button {
        Button::Left => 0,
        Button::Right => 1,
        Button::Middle => 2,
        Button::Back => 3,
        Button::Forward => 4,
        Button::Extra1 => 5,
        Button::Extra2 => 6,
        Button::Extra3 => 7,
        Button::WheelUp => 8,
        Button::WheelDown => 9,
        Button::WheelLeft => 10,
        Button::WheelRight => 11,
    }
}

fn scroll_deadline(state: &ScrollState) -> Timestamp {
    match *state {
        ScrollState::Held(held) => deadline_for_interval(held.start, held.next_index, held.rate_hz),
        ScrollState::Inertia(inertia) => {
            deadline_for_interval(inertia.anchor, inertia.next_index, inertia.rate_hz)
        }
        ScrollState::Steps(steps) => steps.next_deadline,
    }
}

fn deadline_for_interval(start: Timestamp, index: u64, rate_hz: u32) -> Timestamp {
    if rate_hz == 0 {
        return start;
    }
    let add = (index as u128 * 1_000_000u128 / rate_hz as u128).min(u64::MAX as u128) as u64;
    Timestamp(start.0.saturating_add(add))
}

fn direction_axis_sign(direction: ScrollDirection) -> (WheelAxis, i32) {
    match direction {
        ScrollDirection::Up => (WheelAxis::Vertical, 1),
        ScrollDirection::Down => (WheelAxis::Vertical, -1),
        ScrollDirection::Left => (WheelAxis::Horizontal, -1),
        ScrollDirection::Right => (WheelAxis::Horizontal, 1),
    }
}

fn emit_wheel_steps(direction: ScrollDirection, steps: u32, out: &mut Vec<OutputEvent>) {
    let (axis, sign) = direction_axis_sign(direction);
    let delta = sign.saturating_mul((steps as i32).saturating_mul(120));
    out.push(OutputEvent::Wheel { axis, delta });
}

fn accumulate_units(
    direction: ScrollDirection,
    acc: &mut f64,
    units: f64,
    out: &mut Vec<OutputEvent>,
) {
    *acc += units;
    let whole = acc.trunc();
    if whole != 0.0 {
        *acc -= whole;
        let (axis, sign) = direction_axis_sign(direction);
        let delta = (whole * sign as f64) as i32;
        if delta != 0 {
            out.push(OutputEvent::Wheel { axis, delta });
        }
    }
}

/// Integral of `min(max_speed, v_start + acceleration * t)` over `t in [0, dt]`.
fn integrate_linear(v_start: f64, acceleration: f64, dt: f64, max_speed: f64) -> f64 {
    if dt <= 0.0 {
        return 0.0;
    }
    let v_start = v_start.min(max_speed);
    if acceleration <= 0.0 || v_start >= max_speed {
        return v_start * dt;
    }
    let t_cap = (max_speed - v_start) / acceleration;
    if t_cap >= dt {
        v_start * dt + 0.5 * acceleration * dt * dt
    } else if t_cap <= 0.0 {
        max_speed * dt
    } else {
        v_start * t_cap + 0.5 * acceleration * t_cap * t_cap + max_speed * (dt - t_cap)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{AppMatch, CONFIG_VERSION, Layer, Profile, SequenceStep};
    use crate::input::AppInfo;
    use std::collections::BTreeMap;

    const MS: u64 = 1_000;
    const S: u64 = 1_000_000;

    fn ts(us: u64) -> Timestamp {
        Timestamp(us)
    }

    fn key_tap(key: Key) -> Action {
        Action::Keys {
            keys: vec![key],
            mode: KeyMode::Tap,
        }
    }

    fn keys_hold(keys: &[Key]) -> Action {
        Action::Keys {
            keys: keys.to_vec(),
            mode: KeyMode::Hold,
        }
    }

    fn layer_of(bindings: Vec<(Button, Action)>) -> Layer {
        Layer {
            name: "Layer".into(),
            bindings: bindings.into_iter().collect(),
        }
    }

    fn profile_of(
        name: &str,
        enabled: bool,
        matches: Vec<AppMatch>,
        inherit_default: bool,
        layers: Vec<Layer>,
    ) -> Profile {
        Profile {
            name: name.into(),
            enabled,
            matches,
            inherit_default,
            layers,
        }
    }

    fn config_with(profiles: Vec<Profile>) -> Config {
        Config {
            version: CONFIG_VERSION,
            profiles,
            devices: Default::default(),
        }
    }

    fn engine_with(profiles: Vec<Profile>) -> Engine {
        let config = config_with(profiles);
        config.validate().expect("test config must validate");
        Engine::new(config)
    }

    fn engine_for(layers: Vec<Layer>) -> Engine {
        engine_with(vec![profile_of("Default", true, vec![], true, layers)])
    }

    fn app(process: &str) -> AppInfo {
        AppInfo {
            process_name: process.into(),
            window_class: None,
            title: None,
        }
    }

    fn pressed_keys(events: &[OutputEvent]) -> Vec<Key> {
        events
            .iter()
            .filter_map(|event| match event {
                OutputEvent::Key { key, pressed: true } => Some(*key),
                _ => None,
            })
            .collect()
    }

    fn key_events(events: &[OutputEvent]) -> Vec<(Key, bool)> {
        events
            .iter()
            .filter_map(|event| match event {
                OutputEvent::Key { key, pressed } => Some((*key, *pressed)),
                _ => None,
            })
            .collect()
    }

    fn button_events(events: &[OutputEvent]) -> Vec<(Button, bool)> {
        events
            .iter()
            .filter_map(|event| match event {
                OutputEvent::Button { button, pressed } => Some((*button, *pressed)),
                _ => None,
            })
            .collect()
    }

    fn wheel_sum(events: &[OutputEvent], axis: WheelAxis) -> i64 {
        events
            .iter()
            .filter_map(|event| match event {
                OutputEvent::Wheel { axis: a, delta } if *a == axis => Some(*delta as i64),
                _ => None,
            })
            .sum()
    }

    fn wheel_steps(direction: ScrollDirection, steps: u32, repeat_ms: u32) -> Action {
        Action::Scroll {
            direction,
            mode: ScrollMode::Steps,
            speed: 30.0,
            max_speed: 90.0,
            acceleration: 60.0,
            inertia_ms: 0,
            rate_hz: 240,
            steps,
            repeat_ms,
        }
    }

    fn smooth_scroll(
        direction: ScrollDirection,
        speed: f64,
        max_speed: f64,
        acceleration: f64,
        inertia_ms: u32,
        rate_hz: u32,
    ) -> Action {
        Action::Scroll {
            direction,
            mode: ScrollMode::Smooth,
            speed,
            max_speed,
            acceleration,
            inertia_ms,
            rate_hz,
            steps: 3,
            repeat_ms: 0,
        }
    }

    #[test]
    fn resolution_order_and_inherit_default() {
        let default_profile = profile_of(
            "Default",
            true,
            vec![],
            true,
            vec![
                layer_of(vec![
                    (Button::Left, key_tap(Key::A)),
                    (Button::Back, key_tap(Key::F1)),
                    (Button::Forward, key_tap(Key::F2)),
                ]),
                layer_of(vec![
                    (Button::Left, key_tap(Key::B)),
                    (Button::Back, key_tap(Key::F3)),
                    (Button::Forward, key_tap(Key::F4)),
                    (Button::Right, key_tap(Key::F5)),
                    (Button::Extra1, key_tap(Key::F6)),
                ]),
            ],
        );
        let app_profile = profile_of(
            "App",
            true,
            vec![AppMatch {
                process: Some("app".into()),
                ..Default::default()
            }],
            true,
            vec![
                layer_of(vec![
                    (Button::Left, key_tap(Key::C)),
                    (Button::Right, key_tap(Key::D)),
                    (Button::Middle, Action::LayerToggle { layer: 2 }),
                ]),
                layer_of(vec![
                    (Button::Left, key_tap(Key::E)),
                    (Button::Extra1, Action::Default),
                ]),
            ],
        );
        let mut engine = engine_with(vec![default_profile, app_profile]);
        engine.set_active_app(&app("app"), ts(0));
        assert_eq!(engine.active_profile(), "App");
        assert_eq!(engine.active_layer(), 1);

        // Active layer of active profile wins.
        let out = engine.handle(InputEvent::ButtonDown(Button::Left), ts(0));
        assert_eq!(pressed_keys(&out.events), vec![Key::C]);
        engine.handle(InputEvent::ButtonUp(Button::Left), ts(1));

        // Active layer unbound -> layer 1 of active profile wins over Default.
        let out = engine.handle(InputEvent::ButtonDown(Button::Right), ts(2));
        assert_eq!(pressed_keys(&out.events), vec![Key::D]);
        engine.handle(InputEvent::ButtonUp(Button::Right), ts(3));

        // Unbound in active profile entirely -> Default's layer 1 (same layer here).
        let out = engine.handle(InputEvent::ButtonDown(Button::Back), ts(4));
        assert_eq!(pressed_keys(&out.events), vec![Key::F1]);
        engine.handle(InputEvent::ButtonUp(Button::Back), ts(5));

        // Toggle to layer 2.
        engine.handle(InputEvent::ButtonDown(Button::Middle), ts(6));
        engine.handle(InputEvent::ButtonUp(Button::Middle), ts(7));
        assert_eq!(engine.active_layer(), 2);

        // App layer 2 wins.
        let out = engine.handle(InputEvent::ButtonDown(Button::Left), ts(8));
        assert_eq!(pressed_keys(&out.events), vec![Key::E]);
        engine.handle(InputEvent::ButtonUp(Button::Left), ts(9));

        // App layer 2 unbound, app layer 1 is checked before Default same layer.
        let out = engine.handle(InputEvent::ButtonDown(Button::Right), ts(10));
        assert_eq!(pressed_keys(&out.events), vec![Key::D]);
        engine.handle(InputEvent::ButtonUp(Button::Right), ts(11));

        // Unbound in app layers -> Default layer with same number.
        let out = engine.handle(InputEvent::ButtonDown(Button::Forward), ts(12));
        assert_eq!(pressed_keys(&out.events), vec![Key::F4]);
        engine.handle(InputEvent::ButtonUp(Button::Forward), ts(13));

        // Action::Default in app layer 2 stops lookup and passes.
        let out = engine.handle(InputEvent::ButtonDown(Button::Extra1), ts(14));
        assert_eq!(out.disposition, Disposition::Pass);
        assert!(out.events.is_empty());
        engine.handle(InputEvent::ButtonUp(Button::Extra1), ts(15));

        // inherit_default = false does not fall back to Default.
        let no_inherit = profile_of(
            "NoInherit",
            true,
            vec![AppMatch {
                process: Some("noinherit".into()),
                ..Default::default()
            }],
            false,
            vec![layer_of(vec![])],
        );
        let mut engine2 = engine_with(vec![
            profile_of(
                "Default",
                true,
                vec![],
                true,
                vec![layer_of(vec![(Button::Back, key_tap(Key::A))])],
            ),
            no_inherit,
        ]);
        engine2.set_active_app(&app("noinherit"), ts(0));
        let out = engine2.handle(InputEvent::ButtonDown(Button::Back), ts(0));
        assert_eq!(out.disposition, Disposition::Pass);
        assert!(out.events.is_empty());
    }

    #[test]
    fn disabled_profile_is_skipped_and_active_app_resets_toggled_layer() {
        let default = profile_of(
            "Default",
            true,
            vec![],
            true,
            vec![
                layer_of(vec![(Button::Left, key_tap(Key::A))]),
                layer_of(vec![(Button::Left, key_tap(Key::B))]),
            ],
        );
        let disabled = profile_of(
            "Disabled",
            false,
            vec![AppMatch {
                process: Some("firefox".into()),
                ..Default::default()
            }],
            true,
            vec![layer_of(vec![(Button::Left, key_tap(Key::C))])],
        );
        let enabled = profile_of(
            "Enabled",
            true,
            vec![AppMatch {
                process: Some("firefox".into()),
                ..Default::default()
            }],
            true,
            vec![
                layer_of(vec![(Button::Middle, Action::LayerNext)]),
                layer_of(vec![(Button::Left, key_tap(Key::D))]),
            ],
        );
        let mut engine = engine_with(vec![default, disabled, enabled]);
        engine.set_active_app(&app("firefox"), ts(0));
        assert_eq!(engine.active_profile(), "Enabled");
        engine.handle(InputEvent::ButtonDown(Button::Middle), ts(0));
        engine.handle(InputEvent::ButtonUp(Button::Middle), ts(1));
        assert_eq!(engine.active_layer(), 2);
        let out = engine.handle(InputEvent::ButtonDown(Button::Left), ts(2));
        assert_eq!(pressed_keys(&out.events), vec![Key::D]);
        engine.handle(InputEvent::ButtonUp(Button::Left), ts(3));
        // Re-activating an app that resolves to the same profile keeps the
        // toggled layer.
        engine.set_active_app(&app("firefox"), ts(4));
        assert_eq!(engine.active_layer(), 2);
        let out = engine.handle(InputEvent::ButtonDown(Button::Left), ts(5));
        assert_eq!(pressed_keys(&out.events), vec![Key::D]);
        engine.handle(InputEvent::ButtonUp(Button::Left), ts(6));
        // A focus change to a different profile resets the toggled layer to 1.
        engine.set_active_app(&app("unknown"), ts(7));
        assert_eq!(engine.active_profile(), "Default");
        assert_eq!(engine.active_layer(), 1);
    }

    #[test]
    fn press_release_pairing_survives_app_switch_and_config_change() {
        let default = profile_of(
            "Default",
            true,
            vec![],
            true,
            vec![layer_of(vec![(
                Button::Left,
                Action::Button {
                    button: Button::Right,
                },
            )])],
        );
        let app_profile = profile_of(
            "App",
            true,
            vec![AppMatch {
                process: Some("app".into()),
                ..Default::default()
            }],
            true,
            vec![layer_of(vec![(
                Button::Left,
                Action::Button {
                    button: Button::Middle,
                },
            )])],
        );
        let mut engine = engine_with(vec![default, app_profile]);

        let out = engine.handle(InputEvent::ButtonDown(Button::Left), ts(0));
        assert_eq!(out.disposition, Disposition::Consume);
        assert_eq!(button_events(&out.events), vec![(Button::Right, true)]);

        // Switching app does not touch the held button; release uses old action.
        engine.set_active_app(&app("app"), ts(1));
        assert_eq!(engine.active_profile(), "App");
        let out = engine.handle(InputEvent::ButtonUp(Button::Left), ts(2));
        assert_eq!(out.disposition, Disposition::Consume);
        assert_eq!(button_events(&out.events), vec![(Button::Right, false)]);

        // Press under App, then replace config: old action releases immediately.
        let out = engine.handle(InputEvent::ButtonDown(Button::Left), ts(3));
        assert_eq!(button_events(&out.events), vec![(Button::Middle, true)]);
        let new_config = config_with(vec![profile_of(
            "Default",
            true,
            vec![],
            true,
            vec![layer_of(vec![(Button::Left, key_tap(Key::A))])],
        )]);
        new_config.validate().unwrap();
        let releases = engine.set_config(new_config, ts(4));
        assert_eq!(button_events(&releases), vec![(Button::Middle, false)]);
        assert_eq!(engine.active_profile(), "Default");
        // The consumed press released by set_config swallows its next physical up.
        let out = engine.handle(InputEvent::ButtonUp(Button::Left), ts(5));
        assert_eq!(out.disposition, Disposition::Consume);
        assert!(out.events.is_empty());
        // The marker is one-shot: another stray up is Passed.
        let out = engine.handle(InputEvent::ButtonUp(Button::Left), ts(6));
        assert_eq!(out.disposition, Disposition::Pass);
        // New binding works.
        let out = engine.handle(InputEvent::ButtonDown(Button::Left), ts(7));
        assert_eq!(pressed_keys(&out.events), vec![Key::A]);
    }

    #[test]
    fn duplicate_button_down_consumed_without_effect() {
        let mut engine = engine_for(vec![layer_of(vec![
            (Button::Left, key_tap(Key::A)),
            (Button::Back, Action::Disabled),
        ])]);
        let first = engine.handle(InputEvent::ButtonDown(Button::Left), ts(0));
        assert_eq!(first.disposition, Disposition::Consume);
        assert_eq!(
            key_events(&first.events),
            vec![(Key::A, true), (Key::A, false)]
        );
        for _ in 0..3 {
            let repeated = engine.handle(InputEvent::ButtonDown(Button::Left), ts(1));
            assert_eq!(repeated.disposition, Disposition::Consume);
            assert!(repeated.events.is_empty());
        }
        let up = engine.handle(InputEvent::ButtonUp(Button::Left), ts(2));
        assert_eq!(up.disposition, Disposition::Consume);
        assert!(up.events.is_empty());

        // Disabled behaves the same way for repeats.
        let down = engine.handle(InputEvent::ButtonDown(Button::Back), ts(3));
        assert_eq!(down.disposition, Disposition::Consume);
        assert!(down.events.is_empty());
        let repeated = engine.handle(InputEvent::ButtonDown(Button::Back), ts(4));
        assert_eq!(repeated.disposition, Disposition::Consume);
        assert!(repeated.events.is_empty());

        // An unbound/passed press repeats as Pass, and its release is Pass.
        let down = engine.handle(InputEvent::ButtonDown(Button::Right), ts(5));
        assert_eq!(down.disposition, Disposition::Pass);
        let repeated = engine.handle(InputEvent::ButtonDown(Button::Right), ts(6));
        assert_eq!(repeated.disposition, Disposition::Pass);
        assert!(repeated.events.is_empty());
        let up = engine.handle(InputEvent::ButtonUp(Button::Right), ts(7));
        assert_eq!(up.disposition, Disposition::Pass);

        // ButtonUp without a remembered press is Passed.
        let up = engine.handle(InputEvent::ButtonUp(Button::Left), ts(8));
        assert_eq!(up.disposition, Disposition::Pass);
    }

    #[test]
    fn wheel_input_hi_res_accumulates_and_fires_once_per_notch() {
        let mut engine = engine_for(vec![layer_of(vec![
            (
                Button::WheelUp,
                Action::Button {
                    button: Button::Back,
                },
            ),
            (Button::WheelDown, Action::Disabled),
        ])]);
        for i in 0..7 {
            let out = engine.handle(
                InputEvent::Wheel {
                    axis: WheelAxis::Vertical,
                    delta: 15,
                },
                ts(i),
            );
            assert_eq!(out.disposition, Disposition::Consume);
            assert!(out.events.is_empty());
        }
        let out = engine.handle(
            InputEvent::Wheel {
                axis: WheelAxis::Vertical,
                delta: 15,
            },
            ts(7),
        );
        assert_eq!(out.disposition, Disposition::Consume);
        assert_eq!(
            button_events(&out.events),
            vec![(Button::Back, true), (Button::Back, false)]
        );
        // Partial accumulations are per direction and remain consumed.
        let out = engine.handle(
            InputEvent::Wheel {
                axis: WheelAxis::Vertical,
                delta: -60,
            },
            ts(8),
        );
        assert_eq!(out.disposition, Disposition::Consume);
        assert!(out.events.is_empty());

        // Unbound wheel directions pass through unchanged.
        let out = engine.handle(
            InputEvent::Wheel {
                axis: WheelAxis::Horizontal,
                delta: 120,
            },
            ts(9),
        );
        assert_eq!(out.disposition, Disposition::Pass);
        assert!(out.events.is_empty());
    }

    #[test]
    fn wheel_scroll_binding_emits_steps_per_fire_regardless_of_mode() {
        let mut engine = engine_for(vec![layer_of(vec![(
            Button::WheelDown,
            Action::Scroll {
                direction: ScrollDirection::Down,
                mode: ScrollMode::Smooth,
                speed: 30.0,
                max_speed: 90.0,
                acceleration: 60.0,
                inertia_ms: 1000,
                rate_hz: 240,
                steps: 4,
                repeat_ms: 0,
            },
        )])]);
        let out = engine.handle(
            InputEvent::Wheel {
                axis: WheelAxis::Vertical,
                delta: -60,
            },
            ts(0),
        );
        assert_eq!(out.disposition, Disposition::Consume);
        assert!(out.events.is_empty());
        let out = engine.handle(
            InputEvent::Wheel {
                axis: WheelAxis::Vertical,
                delta: -60,
            },
            ts(1),
        );
        assert_eq!(out.disposition, Disposition::Consume);
        assert_eq!(
            out.events,
            vec![OutputEvent::Wheel {
                axis: WheelAxis::Vertical,
                delta: -480,
            }]
        );
        assert!(engine.next_deadline().is_none());
    }

    #[test]
    fn smooth_scroll_accuracy_cap_and_deadline_rate() {
        let mut engine = engine_for(vec![layer_of(vec![(
            Button::Left,
            smooth_scroll(ScrollDirection::Up, 30.0, 90.0, 60.0, 0, 240),
        )])]);
        let start = ts(0);
        let out = engine.handle(InputEvent::ButtonDown(Button::Left), start);
        assert_eq!(out.disposition, Disposition::Consume);
        let mut total = wheel_sum(&out.events, WheelAxis::Vertical);
        let mut deadlines = Vec::new();
        let end = ts(2 * S);
        let mut prev = start;
        let mut max_step = 0i64;

        while let Some(deadline) = engine.next_deadline() {
            if deadline >= end {
                break;
            }
            let delta_us = deadline.as_micros() - prev.as_micros();
            assert!(
                (4166..=4167).contains(&delta_us),
                "deadline advanced by {delta_us} us"
            );
            assert!(deadline > prev);
            deadlines.push(deadline);
            // Check exact configured cadence over full seconds.
            let expected = ts((deadlines.len() as u64 * S) / 240);
            assert_eq!(deadline, expected);
            let out = engine.tick(deadline);
            let step = wheel_sum(&out, WheelAxis::Vertical);
            assert!(step >= 0);
            max_step = max_step.max(step);
            total += step;
            prev = deadline;
        }
        assert_eq!(deadlines.len(), 479);
        // The integral over 0..2s with cap at 90 from t=1s is 150 notches.
        let expected = 150 * 120;
        assert!(
            (total - expected).abs() <= 1,
            "total {total} vs expected {expected}"
        );
        // Without the cap the integral would be 180 notches (21600 units).
        assert!(total < 21600);
        // At 90 notches/s and 240 Hz, one interval is 45 units (fraction
        // accumulation can carry at most one extra unit).
        assert!(max_step <= 46, "max interval delta {max_step}");
        // Release stops immediately when inertia_ms == 0.
        let out = engine.handle(InputEvent::ButtonUp(Button::Left), end);
        assert!(out.events.is_empty());
        assert!(engine.next_deadline().is_none());
    }

    #[test]
    fn smooth_scroll_direction_sign() {
        let mut engine = engine_for(vec![layer_of(vec![(
            Button::Left,
            smooth_scroll(ScrollDirection::Down, 30.0, 90.0, 60.0, 0, 240),
        )])]);
        let out = engine.handle(InputEvent::ButtonDown(Button::Left), ts(0));
        let delta = wheel_sum(&out.events, WheelAxis::Vertical);
        assert!(delta < 0);
        let out = engine.tick(ts(1_000_000 / 240));
        assert!(wheel_sum(&out, WheelAxis::Vertical) < 0);
    }

    #[test]
    fn smooth_scroll_inertia_decays_and_stops() {
        let mut engine = engine_for(vec![layer_of(vec![(
            Button::Left,
            smooth_scroll(ScrollDirection::Up, 30.0, 90.0, 60.0, 1000, 240),
        )])]);
        let start = ts(0);
        let first = engine.handle(InputEvent::ButtonDown(Button::Left), start);
        assert!(wheel_sum(&first.events, WheelAxis::Vertical) > 0);
        while let Some(deadline) = engine.next_deadline() {
            if deadline >= ts(S) {
                break;
            }
            engine.tick(deadline);
        }
        let release = engine.handle(InputEvent::ButtonUp(Button::Left), ts(S));
        assert!(release.events.is_empty());
        assert!(engine.next_deadline().is_some());

        let mut deltas = Vec::new();
        let mut total_units: i64 = 0;
        let mut now = ts(S);
        while let Some(deadline) = engine.next_deadline() {
            assert!(deadline > now, "inertia deadline must move forward");
            now = deadline;
            let out = engine.tick(deadline);
            let step = wheel_sum(&out, WheelAxis::Vertical);
            assert!(step >= 0);
            if step > 0 {
                deltas.push(step);
            }
            total_units += step;
        }
        assert!(engine.next_deadline().is_none());
        // Integral of 90*e^(-t) until speed drops to 0.5 is ~89.5 notches.
        assert!(
            (10600..=10800).contains(&total_units),
            "inertia total {total_units}"
        );
        assert!(deltas.len() > 10);
        assert!(deltas.first().copied().unwrap_or(0) > deltas.last().copied().unwrap_or(0));
        // Calls after stopping are harmless.
        assert!(engine.tick(ts(60 * S)).is_empty());
    }

    #[test]
    fn smooth_scroll_press_during_inertia_restarts_from_speed() {
        let mut engine = engine_for(vec![layer_of(vec![(
            Button::Left,
            smooth_scroll(ScrollDirection::Up, 80.0, 90.0, 0.0, 500, 240),
        )])]);
        engine.handle(InputEvent::ButtonDown(Button::Left), ts(0));
        engine.handle(InputEvent::ButtonUp(Button::Left), ts(100 * MS));
        // Advance a little into inertia so the current speed has decayed.
        let deadline = engine.next_deadline().unwrap();
        engine.tick(deadline);
        assert!(engine.next_deadline().is_some());
        // Pressing again replaces inertia and outputs one fresh interval at 80.
        let out = engine.handle(InputEvent::ButtonDown(Button::Left), deadline);
        let fresh = wheel_sum(&out.events, WheelAxis::Vertical);
        assert!((35..=45).contains(&fresh), "fresh delta {fresh}");
        // A fresh held scroll has a deadline at the configured rate.
        let next = engine.next_deadline().unwrap();
        assert!(next > deadline);
        let delta_us = next.as_micros() - deadline.as_micros();
        assert!((4166..=4167).contains(&delta_us));
    }

    #[test]
    fn scroll_steps_repeat_timing_and_wheel_axis() {
        let mut engine = engine_for(vec![layer_of(vec![(
            Button::Left,
            wheel_steps(ScrollDirection::Left, 2, 100),
        )])]);
        let start = ts(0);
        let out = engine.handle(InputEvent::ButtonDown(Button::Left), start);
        assert_eq!(
            out.events,
            vec![OutputEvent::Wheel {
                axis: WheelAxis::Horizontal,
                delta: -240,
            }]
        );
        assert_eq!(engine.next_deadline(), Some(ts(200 * MS)));
        // Calling tick early is harmless.
        let out = engine.tick(ts(199 * MS));
        assert!(out.is_empty());
        assert_eq!(engine.next_deadline(), Some(ts(200 * MS)));
        let out = engine.tick(ts(200 * MS));
        assert_eq!(
            out,
            vec![OutputEvent::Wheel {
                axis: WheelAxis::Horizontal,
                delta: -240,
            }]
        );
        assert_eq!(engine.next_deadline(), Some(ts(300 * MS)));
        let out = engine.tick(ts(299 * MS));
        assert!(out.is_empty());
        assert_eq!(engine.next_deadline(), Some(ts(300 * MS)));
        let out = engine.tick(ts(300 * MS));
        assert_eq!(
            out,
            vec![OutputEvent::Wheel {
                axis: WheelAxis::Horizontal,
                delta: -240,
            }]
        );
        assert_eq!(engine.next_deadline(), Some(ts(400 * MS)));
        let out = engine.handle(InputEvent::ButtonUp(Button::Left), ts(350 * MS));
        assert!(out.events.is_empty());
        assert!(engine.next_deadline().is_none());

        // repeat_ms == 0: one event, no deadline.
        let mut engine = engine_for(vec![layer_of(vec![(
            Button::Left,
            wheel_steps(ScrollDirection::Right, 5, 0),
        )])]);
        let out = engine.handle(InputEvent::ButtonDown(Button::Left), start);
        assert_eq!(
            out.events,
            vec![OutputEvent::Wheel {
                axis: WheelAxis::Horizontal,
                delta: 600,
            }]
        );
        assert!(engine.next_deadline().is_none());
    }

    #[test]
    fn layer_hold_stacks_most_recent_wins() {
        let mut engine = engine_for(vec![
            layer_of(vec![
                (Button::Left, key_tap(Key::A)),
                (Button::Back, Action::LayerHold { layer: 2 }),
                (Button::Middle, Action::LayerHold { layer: 3 }),
            ]),
            layer_of(vec![(Button::Left, key_tap(Key::B))]),
            layer_of(vec![(Button::Left, key_tap(Key::C))]),
        ]);
        let out = engine.handle(InputEvent::ButtonDown(Button::Back), ts(0));
        assert!(out.events.is_empty());
        assert_eq!(out.disposition, Disposition::Consume);
        assert_eq!(engine.active_layer(), 2);
        let out = engine.handle(InputEvent::ButtonDown(Button::Left), ts(1));
        assert_eq!(pressed_keys(&out.events), vec![Key::B]);
        engine.handle(InputEvent::ButtonUp(Button::Left), ts(2));

        let out = engine.handle(InputEvent::ButtonDown(Button::Middle), ts(3));
        assert!(out.events.is_empty());
        assert_eq!(engine.active_layer(), 3);
        let out = engine.handle(InputEvent::ButtonDown(Button::Left), ts(4));
        assert_eq!(pressed_keys(&out.events), vec![Key::C]);
        engine.handle(InputEvent::ButtonUp(Button::Left), ts(5));

        let out = engine.handle(InputEvent::ButtonUp(Button::Middle), ts(6));
        assert!(out.events.is_empty());
        assert_eq!(engine.active_layer(), 2);
        let out = engine.handle(InputEvent::ButtonDown(Button::Left), ts(7));
        assert_eq!(pressed_keys(&out.events), vec![Key::B]);
        engine.handle(InputEvent::ButtonUp(Button::Left), ts(8));

        let out = engine.handle(InputEvent::ButtonUp(Button::Back), ts(9));
        assert!(out.events.is_empty());
        assert_eq!(engine.active_layer(), 1);
        let out = engine.handle(InputEvent::ButtonDown(Button::Left), ts(10));
        assert_eq!(pressed_keys(&out.events), vec![Key::A]);
    }

    #[test]
    fn layer_toggle_and_layer_next() {
        let mut engine = engine_for(vec![
            layer_of(vec![
                (Button::Left, key_tap(Key::A)),
                (Button::Back, Action::LayerToggle { layer: 2 }),
                (Button::Extra1, Action::LayerToggle { layer: 3 }),
                (Button::Middle, Action::LayerNext),
            ]),
            layer_of(vec![(Button::Left, key_tap(Key::B))]),
            layer_of(vec![(Button::Left, key_tap(Key::C))]),
        ]);
        let active_key = |engine: &mut Engine, now: u64| {
            let down = engine.handle(InputEvent::ButtonDown(Button::Left), ts(now));
            engine.handle(InputEvent::ButtonUp(Button::Left), ts(now + 1));
            pressed_keys(&down.events)
        };

        assert_eq!(active_key(&mut engine, 0), vec![Key::A]);
        engine.handle(InputEvent::ButtonDown(Button::Back), ts(10));
        let up = engine.handle(InputEvent::ButtonUp(Button::Back), ts(11));
        assert!(up.events.is_empty());
        assert_eq!(engine.active_layer(), 2);
        assert_eq!(active_key(&mut engine, 20), vec![Key::B]);
        engine.handle(InputEvent::ButtonDown(Button::Back), ts(30));
        engine.handle(InputEvent::ButtonUp(Button::Back), ts(31));
        assert_eq!(engine.active_layer(), 1);
        assert_eq!(active_key(&mut engine, 40), vec![Key::A]);

        // Toggle a specific other layer, press again to return to 1.
        engine.handle(InputEvent::ButtonDown(Button::Extra1), ts(50));
        engine.handle(InputEvent::ButtonUp(Button::Extra1), ts(51));
        assert_eq!(engine.active_layer(), 3);
        assert_eq!(active_key(&mut engine, 60), vec![Key::C]);
        engine.handle(InputEvent::ButtonDown(Button::Extra1), ts(70));
        engine.handle(InputEvent::ButtonUp(Button::Extra1), ts(71));
        assert_eq!(engine.active_layer(), 1);

        // LayerNext cycles 1 -> 2 -> 3 -> 1.
        for expected in [2, 3, 1] {
            let down = engine.handle(InputEvent::ButtonDown(Button::Middle), ts(80));
            assert!(down.events.is_empty());
            engine.handle(InputEvent::ButtonUp(Button::Middle), ts(81));
            assert_eq!(engine.active_layer(), expected);
            let key = match expected {
                1 => Key::A,
                2 => Key::B,
                _ => Key::C,
            };
            assert_eq!(active_key(&mut engine, 82), vec![key]);
        }
    }

    #[test]
    fn sequence_runs_steps_delays_and_restarts() {
        let steps = vec![
            SequenceStep::Keys {
                keys: vec![Key::Ctrl, Key::A],
            },
            SequenceStep::KeyDown { key: Key::B },
            SequenceStep::Delay { ms: 100 },
            SequenceStep::KeyUp { key: Key::B },
            SequenceStep::Click {
                button: Button::Right,
            },
            SequenceStep::Delay { ms: 50 },
            SequenceStep::Keys { keys: vec![Key::C] },
        ];
        let mut engine = engine_for(vec![layer_of(vec![(
            Button::Left,
            Action::Sequence { steps },
        )])]);
        let down = engine.handle(InputEvent::ButtonDown(Button::Left), ts(0));
        assert_eq!(down.disposition, Disposition::Consume);
        assert_eq!(
            down.events,
            vec![
                OutputEvent::Key {
                    key: Key::Ctrl,
                    pressed: true
                },
                OutputEvent::Key {
                    key: Key::A,
                    pressed: true
                },
                OutputEvent::Key {
                    key: Key::A,
                    pressed: false
                },
                OutputEvent::Key {
                    key: Key::Ctrl,
                    pressed: false
                },
                OutputEvent::Key {
                    key: Key::B,
                    pressed: true
                },
            ]
        );
        let up = engine.handle(InputEvent::ButtonUp(Button::Left), ts(1));
        assert_eq!(up.disposition, Disposition::Consume);
        assert!(up.events.is_empty());
        assert_eq!(engine.next_deadline(), Some(ts(100 * MS)));
        let early = engine.tick(ts(99 * MS));
        assert!(early.is_empty());
        assert_eq!(engine.next_deadline(), Some(ts(100 * MS)));
        let mid = engine.tick(ts(100 * MS));
        assert_eq!(
            mid,
            vec![
                OutputEvent::Key {
                    key: Key::B,
                    pressed: false
                },
                OutputEvent::Button {
                    button: Button::Right,
                    pressed: true
                },
                OutputEvent::Button {
                    button: Button::Right,
                    pressed: false
                },
            ]
        );
        assert_eq!(engine.next_deadline(), Some(ts(150 * MS)));
        let end = engine.tick(ts(150 * MS));
        assert_eq!(
            end,
            vec![
                OutputEvent::Key {
                    key: Key::C,
                    pressed: true
                },
                OutputEvent::Key {
                    key: Key::C,
                    pressed: false
                },
            ]
        );
        assert!(engine.next_deadline().is_none());

        // Restarting: a new press while the sequence is waiting releases held keys
        // and starts over from step 0.
        engine.handle(InputEvent::ButtonDown(Button::Left), ts(1_000 * MS));
        engine.handle(InputEvent::ButtonUp(Button::Left), ts(1_001 * MS));
        assert_eq!(engine.next_deadline(), Some(ts(1_100 * MS)));
        let restart = engine.handle(InputEvent::ButtonDown(Button::Left), ts(1_020 * MS));
        // First releases the old sequence's B, then runs the new steps.
        assert_eq!(
            restart.events.first(),
            Some(&OutputEvent::Key {
                key: Key::B,
                pressed: false
            })
        );
        assert_eq!(
            &restart.events[1..],
            &[
                OutputEvent::Key {
                    key: Key::Ctrl,
                    pressed: true
                },
                OutputEvent::Key {
                    key: Key::A,
                    pressed: true
                },
                OutputEvent::Key {
                    key: Key::A,
                    pressed: false
                },
                OutputEvent::Key {
                    key: Key::Ctrl,
                    pressed: false
                },
                OutputEvent::Key {
                    key: Key::B,
                    pressed: true
                },
            ]
        );
        assert_eq!(engine.next_deadline(), Some(ts(1_120 * MS)));
        // The old deadline no longer fires.
        assert!(engine.tick(ts(1_100 * MS)).is_empty());
        assert_eq!(engine.next_deadline(), Some(ts(1_120 * MS)));
    }

    #[test]
    fn sequence_auto_releases_unmatched_key_down_at_end() {
        let mut engine = engine_for(vec![layer_of(vec![(
            Button::Left,
            Action::Sequence {
                steps: vec![SequenceStep::KeyDown { key: Key::A }],
            },
        )])]);
        let out = engine.handle(InputEvent::ButtonDown(Button::Left), ts(0));
        assert_eq!(
            key_events(&out.events),
            vec![(Key::A, true), (Key::A, false)]
        );
        assert!(engine.next_deadline().is_none());
    }

    #[test]
    fn pause_releases_everything_and_passes_all_events() {
        let mut engine = engine_for(vec![layer_of(vec![
            (Button::Left, keys_hold(&[Key::Ctrl, Key::A])),
            (
                Button::Right,
                Action::Button {
                    button: Button::Back,
                },
            ),
            (
                Button::Middle,
                Action::Sequence {
                    steps: vec![
                        SequenceStep::KeyDown { key: Key::B },
                        SequenceStep::Delay { ms: 1_000 },
                        SequenceStep::KeyUp { key: Key::B },
                    ],
                },
            ),
            (
                Button::Back,
                smooth_scroll(ScrollDirection::Up, 30.0, 90.0, 60.0, 500, 240),
            ),
        ])]);
        engine.handle(InputEvent::ButtonDown(Button::Left), ts(0));
        engine.handle(InputEvent::ButtonDown(Button::Right), ts(1));
        engine.handle(InputEvent::ButtonDown(Button::Middle), ts(2));
        engine.handle(InputEvent::ButtonDown(Button::Back), ts(3));
        assert!(engine.next_deadline().is_some());

        let releases = engine.set_paused(true, ts(10));
        assert!(engine.is_paused());
        assert!(engine.next_deadline().is_none());
        // Pausing twice is harmless.
        assert!(engine.set_paused(true, ts(11)).is_empty());
        let keys = key_events(&releases);
        assert!(keys.contains(&(Key::A, false)));
        assert!(keys.contains(&(Key::Ctrl, false)));
        assert!(keys.contains(&(Key::B, false)));
        assert!(keys.iter().all(|(_, pressed)| !pressed));
        assert!(button_events(&releases).contains(&(Button::Back, false)));
        assert!(
            releases
                .iter()
                .all(|event| !matches!(event, OutputEvent::Wheel { .. }))
        );

        // While paused normal events are passed through untouched.
        for event in [
            InputEvent::ButtonDown(Button::Left),
            InputEvent::ButtonUp(Button::Forward),
            InputEvent::Wheel {
                axis: WheelAxis::Vertical,
                delta: 120,
            },
        ] {
            let out = engine.handle(event, ts(20));
            assert_eq!(out.disposition, Disposition::Pass);
            assert!(out.events.is_empty());
        }
        // The up of a consumed press released by pause is swallowed even while
        // paused.
        let swallowed = engine.handle(InputEvent::ButtonUp(Button::Left), ts(21));
        assert_eq!(swallowed.disposition, Disposition::Consume);
        assert!(swallowed.events.is_empty());
        assert!(engine.tick(ts(10_000 * MS)).is_empty());

        assert!(engine.set_paused(false, ts(30)).is_empty());
        assert!(!engine.is_paused());
        // State was released on pause, so the old physical release is unpaired.
        let up = engine.handle(InputEvent::ButtonUp(Button::Left), ts(31));
        assert_eq!(up.disposition, Disposition::Pass);
        // New input works again.
        let down = engine.handle(InputEvent::ButtonDown(Button::Left), ts(32));
        assert_eq!(pressed_keys(&down.events), vec![Key::Ctrl, Key::A]);
        let up = engine.handle(InputEvent::ButtonUp(Button::Left), ts(33));
        assert_eq!(
            key_events(&up.events),
            vec![(Key::A, false), (Key::Ctrl, false)]
        );
    }

    #[test]
    fn set_config_releases_held_outputs_and_stops_scroll_without_inertia() {
        let mut engine = engine_for(vec![layer_of(vec![
            (Button::Left, keys_hold(&[Key::Ctrl])),
            (
                Button::Right,
                Action::Button {
                    button: Button::Back,
                },
            ),
            (
                Button::Middle,
                smooth_scroll(ScrollDirection::Up, 30.0, 90.0, 60.0, 1_000, 240),
            ),
            (
                Button::Extra1,
                Action::Sequence {
                    steps: vec![
                        SequenceStep::KeyDown { key: Key::Z },
                        SequenceStep::Delay { ms: 500 },
                        SequenceStep::KeyUp { key: Key::Z },
                    ],
                },
            ),
        ])]);
        engine.handle(InputEvent::ButtonDown(Button::Left), ts(0));
        engine.handle(InputEvent::ButtonDown(Button::Right), ts(0));
        engine.handle(InputEvent::ButtonDown(Button::Middle), ts(0));
        engine.handle(InputEvent::ButtonDown(Button::Extra1), ts(0));
        assert!(engine.next_deadline().is_some());

        let new_config = config_with(vec![profile_of(
            "Default",
            true,
            vec![],
            true,
            vec![layer_of(vec![(Button::Left, key_tap(Key::A))])],
        )]);
        new_config.validate().unwrap();
        let releases = engine.set_config(new_config, ts(1_000_000));
        assert!(engine.next_deadline().is_none());
        assert!(key_events(&releases).contains(&(Key::Ctrl, false)));
        assert!(key_events(&releases).contains(&(Key::Z, false)));
        assert!(button_events(&releases).contains(&(Button::Back, false)));
        // Smooth scroll stops without inertia (no wheel decay output).
        assert!(
            releases
                .iter()
                .all(|event| !matches!(event, OutputEvent::Wheel { .. }))
        );
        // No further outputs after the config change.
        assert!(engine.tick(ts(10_000 * MS)).is_empty());
        assert!(engine.next_deadline().is_none());
    }

    #[test]
    fn bound_buttons_ignores_default_actions_and_disabled_profiles() {
        let config = config_with(vec![
            profile_of(
                "Default",
                true,
                vec![],
                true,
                vec![layer_of(vec![
                    (Button::Back, key_tap(Key::A)),
                    (Button::Middle, Action::Default),
                    (Button::Forward, Action::Disabled),
                ])],
            ),
            profile_of(
                "Disabled",
                false,
                vec![AppMatch {
                    process: Some("x".into()),
                    ..Default::default()
                }],
                true,
                vec![layer_of(vec![(Button::Extra1, key_tap(Key::B))])],
            ),
        ]);
        let engine = Engine::new(config);
        let bound = engine.bound_buttons();
        assert!(bound.contains(&Button::Back));
        assert!(bound.contains(&Button::Forward));
        assert!(!bound.contains(&Button::Middle));
        assert!(!bound.contains(&Button::Extra1));
    }

    #[test]
    fn wheel_fires_are_clamped_to_16() {
        let mut engine = engine_for(vec![layer_of(vec![
            (Button::WheelUp, key_tap(Key::Equal)),
            (Button::WheelDown, key_tap(Key::Minus)),
        ])]);
        let out = engine.handle(
            InputEvent::Wheel {
                axis: WheelAxis::Vertical,
                delta: i32::MAX,
            },
            ts(0),
        );
        assert_eq!(out.disposition, Disposition::Consume);
        assert_eq!(out.events.len(), 32);
        assert_eq!(
            key_events(&out.events).iter().filter(|(_, p)| *p).count(),
            16
        );
        assert!(out.events.iter().all(|event| matches!(
            event,
            OutputEvent::Key {
                key: Key::Equal,
                ..
            }
        )));
        // i32::MAX retains remainder 7 after the 16 capped fires.
        let remainder = engine.handle(
            InputEvent::Wheel {
                axis: WheelAxis::Vertical,
                delta: 1,
            },
            ts(1),
        );
        assert_eq!(remainder.disposition, Disposition::Consume);
        assert!(remainder.events.is_empty());

        let out = engine.handle(
            InputEvent::Wheel {
                axis: WheelAxis::Vertical,
                delta: i32::MIN,
            },
            ts(2),
        );
        assert_eq!(out.disposition, Disposition::Consume);
        assert_eq!(out.events.len(), 32);
        assert_eq!(
            key_events(&out.events).iter().filter(|(_, p)| *p).count(),
            16
        );
        assert!(out.events.iter().all(|event| matches!(
            event,
            OutputEvent::Key {
                key: Key::Minus,
                ..
            }
        )));
        // i32::MIN retains remainder 8 after the 16 capped fires.
        let remainder = engine.handle(
            InputEvent::Wheel {
                axis: WheelAxis::Vertical,
                delta: -1,
            },
            ts(3),
        );
        assert_eq!(remainder.disposition, Disposition::Consume);
        assert!(remainder.events.is_empty());
    }

    #[test]
    fn wheel_reversal_clears_opposite_accumulator_on_same_axis() {
        let mut engine = engine_for(vec![layer_of(vec![
            (Button::WheelDown, key_tap(Key::A)),
            (Button::WheelUp, key_tap(Key::B)),
            (Button::WheelRight, key_tap(Key::C)),
        ])]);
        // Back-and-forth jitter with zero net delta must not fire anything.
        for (i, delta) in [-60, 60, -60, 60, -60].into_iter().enumerate() {
            let out = engine.handle(
                InputEvent::Wheel {
                    axis: WheelAxis::Vertical,
                    delta,
                },
                ts(i as u64),
            );
            assert_eq!(out.disposition, Disposition::Consume);
            assert!(out.events.is_empty(), "unexpected output at step {i}");
        }
        let out = engine.handle(
            InputEvent::Wheel {
                axis: WheelAxis::Vertical,
                delta: -60,
            },
            ts(10),
        );
        assert_eq!(
            key_events(&out.events),
            vec![(Key::A, true), (Key::A, false)]
        );

        // Resetting the opposite direction only happens on the same axis.
        let mut engine = engine_for(vec![layer_of(vec![
            (Button::WheelDown, key_tap(Key::A)),
            (Button::WheelRight, key_tap(Key::C)),
        ])]);
        let out = engine.handle(
            InputEvent::Wheel {
                axis: WheelAxis::Vertical,
                delta: -60,
            },
            ts(0),
        );
        assert!(out.events.is_empty());
        let out = engine.handle(
            InputEvent::Wheel {
                axis: WheelAxis::Horizontal,
                delta: 60,
            },
            ts(1),
        );
        assert!(out.events.is_empty());
        let out = engine.handle(
            InputEvent::Wheel {
                axis: WheelAxis::Horizontal,
                delta: 60,
            },
            ts(2),
        );
        assert_eq!(
            key_events(&out.events),
            vec![(Key::C, true), (Key::C, false)]
        );
        let out = engine.handle(
            InputEvent::Wheel {
                axis: WheelAxis::Vertical,
                delta: -60,
            },
            ts(3),
        );
        assert_eq!(
            key_events(&out.events),
            vec![(Key::A, true), (Key::A, false)]
        );
    }

    #[test]
    fn reference_counts_shared_key_and_button_outputs() {
        // A tap sharing a held key must not release that key early.
        let mut engine = engine_for(vec![layer_of(vec![
            (Button::Back, keys_hold(&[Key::Ctrl])),
            (
                Button::WheelUp,
                Action::Keys {
                    keys: vec![Key::Ctrl, Key::Equal],
                    mode: KeyMode::Tap,
                },
            ),
        ])]);
        let out = engine.handle(InputEvent::ButtonDown(Button::Back), ts(0));
        assert_eq!(key_events(&out.events), vec![(Key::Ctrl, true)]);
        let out = engine.handle(
            InputEvent::Wheel {
                axis: WheelAxis::Vertical,
                delta: 120,
            },
            ts(1),
        );
        assert_eq!(
            key_events(&out.events),
            vec![(Key::Equal, true), (Key::Equal, false)]
        );
        let out = engine.handle(InputEvent::ButtonUp(Button::Back), ts(2));
        assert_eq!(key_events(&out.events), vec![(Key::Ctrl, false)]);

        // Sequence steps share keys the same way.
        let mut engine = engine_for(vec![layer_of(vec![
            (Button::Back, keys_hold(&[Key::Ctrl])),
            (
                Button::WheelLeft,
                Action::Sequence {
                    steps: vec![SequenceStep::Keys {
                        keys: vec![Key::Ctrl, Key::Equal],
                    }],
                },
            ),
        ])]);
        let out = engine.handle(InputEvent::ButtonDown(Button::Back), ts(0));
        assert_eq!(key_events(&out.events), vec![(Key::Ctrl, true)]);
        let out = engine.handle(
            InputEvent::Wheel {
                axis: WheelAxis::Horizontal,
                delta: -120,
            },
            ts(1),
        );
        assert_eq!(
            key_events(&out.events),
            vec![(Key::Equal, true), (Key::Equal, false)]
        );
        let out = engine.handle(InputEvent::ButtonUp(Button::Back), ts(2));
        assert_eq!(key_events(&out.events), vec![(Key::Ctrl, false)]);

        // Two bindings holding the same mouse button emit one down and one up.
        let mut engine = engine_for(vec![layer_of(vec![
            (
                Button::Left,
                Action::Button {
                    button: Button::Right,
                },
            ),
            (
                Button::Middle,
                Action::Button {
                    button: Button::Right,
                },
            ),
        ])]);
        let out = engine.handle(InputEvent::ButtonDown(Button::Left), ts(0));
        assert_eq!(button_events(&out.events), vec![(Button::Right, true)]);
        let out = engine.handle(InputEvent::ButtonDown(Button::Middle), ts(1));
        assert!(out.events.is_empty());
        let out = engine.handle(InputEvent::ButtonUp(Button::Left), ts(2));
        assert!(out.events.is_empty());
        let out = engine.handle(InputEvent::ButtonUp(Button::Middle), ts(3));
        assert_eq!(button_events(&out.events), vec![(Button::Right, false)]);
    }

    #[test]
    fn release_all_swallows_next_physical_button_up() {
        let make_engine = || {
            engine_for(vec![layer_of(vec![
                (Button::Back, keys_hold(&[Key::Ctrl])),
                (Button::Left, key_tap(Key::A)),
            ])])
        };

        // Pausing and resuming: the next physical up of a consumed press is eaten.
        let mut engine = make_engine();
        engine.handle(InputEvent::ButtonDown(Button::Back), ts(0));
        let releases = engine.set_paused(true, ts(1));
        assert_eq!(key_events(&releases), vec![(Key::Ctrl, false)]);
        assert!(engine.set_paused(false, ts(2)).is_empty());
        let out = engine.handle(InputEvent::ButtonUp(Button::Back), ts(3));
        assert_eq!(out.disposition, Disposition::Consume);
        assert!(out.events.is_empty());
        let out = engine.handle(InputEvent::ButtonUp(Button::Back), ts(4));
        assert_eq!(out.disposition, Disposition::Pass);

        // Config replacement has the same one-shot marker.
        let mut engine = make_engine();
        engine.handle(InputEvent::ButtonDown(Button::Back), ts(0));
        let new_config = Config::default();
        let releases = engine.set_config(new_config, ts(1));
        assert_eq!(key_events(&releases), vec![(Key::Ctrl, false)]);
        let out = engine.handle(InputEvent::ButtonUp(Button::Back), ts(2));
        assert_eq!(out.disposition, Disposition::Consume);
        assert!(out.events.is_empty());
        let out = engine.handle(InputEvent::ButtonUp(Button::Back), ts(3));
        assert_eq!(out.disposition, Disposition::Pass);

        // A press that was Passed is not swallowed after release_all.
        let mut engine = make_engine();
        let down = engine.handle(InputEvent::ButtonDown(Button::Forward), ts(0));
        assert_eq!(down.disposition, Disposition::Pass);
        let releases = engine.set_config(Config::default(), ts(1));
        assert!(releases.is_empty());
        let up = engine.handle(InputEvent::ButtonUp(Button::Forward), ts(2));
        assert_eq!(up.disposition, Disposition::Pass);

        // The marker is honoured before the paused short-circuit, so the up
        // of a consumed press released while paused is still Consumed.
        let mut engine = make_engine();
        engine.handle(InputEvent::ButtonDown(Button::Back), ts(0));
        engine.set_paused(true, ts(1));
        let up = engine.handle(InputEvent::ButtonUp(Button::Back), ts(2));
        assert_eq!(up.disposition, Disposition::Consume);
        assert!(up.events.is_empty());
        engine.set_paused(false, ts(3));
        let up = engine.handle(InputEvent::ButtonUp(Button::Back), ts(4));
        assert_eq!(up.disposition, Disposition::Pass);

        // A new press clears a stale marker, so its own release is handled.
        let mut engine = make_engine();
        engine.handle(InputEvent::ButtonDown(Button::Back), ts(0));
        engine.set_paused(true, ts(1));
        engine.set_paused(false, ts(2));
        let down = engine.handle(InputEvent::ButtonDown(Button::Back), ts(3));
        assert_eq!(down.disposition, Disposition::Consume);
        assert_eq!(key_events(&down.events), vec![(Key::Ctrl, true)]);
        let up = engine.handle(InputEvent::ButtonUp(Button::Back), ts(4));
        assert_eq!(up.disposition, Disposition::Consume);
        assert_eq!(key_events(&up.events), vec![(Key::Ctrl, false)]);
        let stray = engine.handle(InputEvent::ButtonUp(Button::Back), ts(5));
        assert_eq!(stray.disposition, Disposition::Pass);
    }

    #[test]
    fn set_active_app_resets_layer_and_wheel_accumulator_only_on_profile_change() {
        let default = profile_of(
            "Default",
            true,
            vec![],
            true,
            vec![
                layer_of(vec![
                    (Button::Middle, Action::LayerNext),
                    (
                        Button::WheelUp,
                        Action::Button {
                            button: Button::Back,
                        },
                    ),
                ]),
                layer_of(vec![(Button::Left, key_tap(Key::A))]),
            ],
        );
        let firefox = profile_of(
            "Firefox",
            true,
            vec![AppMatch {
                process: Some("firefox".into()),
                ..Default::default()
            }],
            true,
            vec![
                layer_of(vec![(Button::Left, key_tap(Key::F1))]),
                layer_of(vec![(Button::Left, key_tap(Key::F2))]),
            ],
        );
        let mut engine = engine_with(vec![default, firefox]);

        engine.handle(InputEvent::ButtonDown(Button::Middle), ts(0));
        engine.handle(InputEvent::ButtonUp(Button::Middle), ts(1));
        assert_eq!(engine.active_layer(), 2);
        let out = engine.handle(
            InputEvent::Wheel {
                axis: WheelAxis::Vertical,
                delta: 60,
            },
            ts(2),
        );
        assert_eq!(out.disposition, Disposition::Consume);
        assert!(out.events.is_empty());

        // Same profile index: keep the toggled layer and partial wheel accumulator.
        engine.set_active_app(&app("unknown"), ts(3));
        assert_eq!(engine.active_profile(), "Default");
        assert_eq!(engine.active_layer(), 2);
        let out = engine.handle(
            InputEvent::Wheel {
                axis: WheelAxis::Vertical,
                delta: 60,
            },
            ts(4),
        );
        assert_eq!(
            button_events(&out.events),
            vec![(Button::Back, true), (Button::Back, false)]
        );

        // Different profile index: reset toggled layer and wheel accumulators.
        engine.set_active_app(&app("firefox"), ts(5));
        assert_eq!(engine.active_profile(), "Firefox");
        assert_eq!(engine.active_layer(), 1);
        let out = engine.handle(
            InputEvent::Wheel {
                axis: WheelAxis::Vertical,
                delta: 60,
            },
            ts(6),
        );
        assert_eq!(out.disposition, Disposition::Consume);
        assert!(out.events.is_empty());

        // Inherited LayerNext cycles within Firefox's two layers, not Default's.
        engine.handle(InputEvent::ButtonDown(Button::Middle), ts(7));
        engine.handle(InputEvent::ButtonUp(Button::Middle), ts(8));
        assert_eq!(engine.active_layer(), 2);
        engine.set_active_app(&app("firefox"), ts(9));
        assert_eq!(engine.active_layer(), 2);

        engine.set_active_app(&app("unknown"), ts(10));
        assert_eq!(engine.active_profile(), "Default");
        assert_eq!(engine.active_layer(), 1);
    }

    #[test]
    fn late_tick_catches_up_smooth_and_steps_scrolling() {
        let action = smooth_scroll(ScrollDirection::Up, 30.0, 90.0, 60.0, 0, 240);
        let mut on_time = engine_for(vec![layer_of(vec![(Button::Left, action.clone())])]);
        let mut late = engine_for(vec![layer_of(vec![(Button::Left, action)])]);
        let cutoff = ts(12_500);
        let first_on = on_time.handle(InputEvent::ButtonDown(Button::Left), ts(0));
        let first_late = late.handle(InputEvent::ButtonDown(Button::Left), ts(0));
        assert_eq!(first_on, first_late);
        let mut combined = Vec::new();
        while let Some(deadline) = on_time.next_deadline() {
            if deadline > cutoff {
                break;
            }
            combined.extend(on_time.tick(deadline));
        }
        assert!(!combined.is_empty());
        let burst = late.tick(cutoff);
        assert_eq!(burst, combined);
        assert_eq!(late.next_deadline(), on_time.next_deadline());

        let action = wheel_steps(ScrollDirection::Down, 2, 100);
        let mut engine = engine_for(vec![layer_of(vec![(Button::Left, action)])]);
        let out = engine.handle(InputEvent::ButtonDown(Button::Left), ts(0));
        assert_eq!(
            out.events,
            vec![OutputEvent::Wheel {
                axis: WheelAxis::Vertical,
                delta: -240,
            }]
        );
        assert_eq!(engine.next_deadline(), Some(ts(200 * MS)));
        let burst = engine.tick(ts(550 * MS));
        assert_eq!(burst.len(), 4);
        assert!(burst.iter().all(|event| matches!(
            event,
            OutputEvent::Wheel {
                axis: WheelAxis::Vertical,
                delta: -240
            }
        )));
        assert_eq!(engine.next_deadline(), Some(ts(600 * MS)));
    }

    #[test]
    fn inherited_layer_next_uses_active_profile_layer_count() {
        let default = profile_of(
            "Default",
            true,
            vec![],
            true,
            vec![
                layer_of(vec![
                    (Button::Middle, Action::LayerNext),
                    (Button::Left, key_tap(Key::A)),
                ]),
                layer_of(vec![(Button::Left, key_tap(Key::B))]),
                layer_of(vec![(Button::Left, key_tap(Key::C))]),
            ],
        );
        let firefox = profile_of(
            "Firefox",
            true,
            vec![AppMatch {
                process: Some("firefox".into()),
                ..Default::default()
            }],
            true,
            vec![
                layer_of(vec![(Button::Left, key_tap(Key::F1))]),
                layer_of(vec![(Button::Left, key_tap(Key::F2))]),
            ],
        );
        let single = profile_of(
            "Single",
            true,
            vec![AppMatch {
                process: Some("single".into()),
                ..Default::default()
            }],
            true,
            vec![layer_of(vec![(Button::Left, key_tap(Key::F3))])],
        );
        let mut engine = engine_with(vec![default, firefox, single]);

        engine.set_active_app(&app("firefox"), ts(0));
        engine.handle(InputEvent::ButtonDown(Button::Middle), ts(1));
        engine.handle(InputEvent::ButtonUp(Button::Middle), ts(2));
        assert_eq!(engine.active_layer(), 2);
        let out = engine.handle(InputEvent::ButtonDown(Button::Left), ts(3));
        assert_eq!(pressed_keys(&out.events), vec![Key::F2]);
        engine.handle(InputEvent::ButtonUp(Button::Left), ts(4));
        engine.handle(InputEvent::ButtonDown(Button::Middle), ts(5));
        engine.handle(InputEvent::ButtonUp(Button::Middle), ts(6));
        assert_eq!(engine.active_layer(), 1);

        engine.set_active_app(&app("single"), ts(7));
        assert_eq!(engine.active_layer(), 1);
        engine.handle(InputEvent::ButtonDown(Button::Middle), ts(8));
        engine.handle(InputEvent::ButtonUp(Button::Middle), ts(9));
        assert_eq!(engine.active_layer(), 1);
        let out = engine.handle(InputEvent::ButtonDown(Button::Left), ts(10));
        assert_eq!(pressed_keys(&out.events), vec![Key::F3]);
    }

    #[test]
    fn sequence_restart_from_wheel_binding_releases_held_keys() {
        let mut engine = engine_for(vec![layer_of(vec![(
            Button::WheelLeft,
            Action::Sequence {
                steps: vec![
                    SequenceStep::KeyDown { key: Key::A },
                    SequenceStep::Delay { ms: 100 },
                    SequenceStep::KeyUp { key: Key::A },
                ],
            },
        )])]);
        let out = engine.handle(
            InputEvent::Wheel {
                axis: WheelAxis::Horizontal,
                delta: -120,
            },
            ts(0),
        );
        assert_eq!(key_events(&out.events), vec![(Key::A, true)]);
        assert_eq!(engine.next_deadline(), Some(ts(100 * MS)));

        let out = engine.handle(
            InputEvent::Wheel {
                axis: WheelAxis::Horizontal,
                delta: -120,
            },
            ts(10 * MS),
        );
        assert_eq!(out.disposition, Disposition::Consume);
        assert_eq!(
            key_events(&out.events),
            vec![(Key::A, false), (Key::A, true)]
        );
        assert_eq!(engine.next_deadline(), Some(ts(110 * MS)));
        assert!(engine.tick(ts(100 * MS)).is_empty());
        let out = engine.tick(ts(110 * MS));
        assert_eq!(key_events(&out), vec![(Key::A, false)]);
        assert!(engine.next_deadline().is_none());
    }

    #[test]
    fn set_config_while_paused_keeps_pause_and_applies_new_config() {
        let mut engine = engine_for(vec![layer_of(vec![
            (Button::Back, keys_hold(&[Key::Ctrl])),
            (Button::Left, key_tap(Key::A)),
        ])]);
        engine.handle(InputEvent::ButtonDown(Button::Back), ts(0));
        let releases = engine.set_paused(true, ts(1));
        assert_eq!(key_events(&releases), vec![(Key::Ctrl, false)]);
        assert!(engine.is_paused());

        let new_config = config_with(vec![profile_of(
            "Default",
            true,
            vec![],
            true,
            vec![layer_of(vec![(Button::Back, key_tap(Key::B))])],
        )]);
        new_config.validate().unwrap();
        let releases = engine.set_config(new_config, ts(2));
        assert!(releases.is_empty());
        assert!(engine.is_paused());
        let out = engine.handle(InputEvent::ButtonDown(Button::Back), ts(3));
        assert_eq!(out.disposition, Disposition::Pass);
        assert!(out.events.is_empty());

        assert!(engine.set_paused(false, ts(4)).is_empty());
        let out = engine.handle(InputEvent::ButtonDown(Button::Back), ts(5));
        assert_eq!(
            key_events(&out.events),
            vec![(Key::B, true), (Key::B, false)]
        );
        let out = engine.handle(InputEvent::ButtonUp(Button::Back), ts(6));
        assert_eq!(out.disposition, Disposition::Consume);
    }

    #[test]
    fn sequence_key_up_only_releases_keys_it_owns() {
        // Scenario 1: a sequence KeyUp for a key held by another binding is ignored.
        let mut engine = engine_for(vec![layer_of(vec![
            (Button::Back, keys_hold(&[Key::Ctrl])),
            (
                Button::Forward,
                Action::Sequence {
                    steps: vec![SequenceStep::KeyUp { key: Key::Ctrl }],
                },
            ),
        ])]);
        let out = engine.handle(InputEvent::ButtonDown(Button::Back), ts(0));
        assert_eq!(key_events(&out.events), vec![(Key::Ctrl, true)]);
        let out = engine.handle(InputEvent::ButtonDown(Button::Forward), ts(1));
        assert_eq!(out.disposition, Disposition::Consume);
        assert!(out.events.is_empty());
        let out = engine.handle(InputEvent::ButtonUp(Button::Forward), ts(2));
        assert_eq!(out.disposition, Disposition::Consume);
        let out = engine.handle(InputEvent::ButtonUp(Button::Back), ts(3));
        assert_eq!(key_events(&out.events), vec![(Key::Ctrl, false)]);

        // Scenario 2: an extra KeyUp in the same sequence cannot steal the count.
        let mut engine = engine_for(vec![layer_of(vec![
            (Button::Back, keys_hold(&[Key::A])),
            (
                Button::Forward,
                Action::Sequence {
                    steps: vec![
                        SequenceStep::KeyDown { key: Key::A },
                        SequenceStep::KeyUp { key: Key::A },
                        SequenceStep::KeyUp { key: Key::A },
                    ],
                },
            ),
        ])]);
        let out = engine.handle(InputEvent::ButtonDown(Button::Back), ts(0));
        assert_eq!(key_events(&out.events), vec![(Key::A, true)]);
        let out = engine.handle(InputEvent::ButtonDown(Button::Forward), ts(1));
        assert_eq!(out.disposition, Disposition::Consume);
        assert!(out.events.is_empty());
        let out = engine.handle(InputEvent::ButtonUp(Button::Forward), ts(2));
        assert_eq!(out.disposition, Disposition::Consume);
        let out = engine.handle(InputEvent::ButtonUp(Button::Back), ts(3));
        assert_eq!(key_events(&out.events), vec![(Key::A, false)]);
    }

    #[test]
    fn disabled_default_profile_is_ignored_by_engine_lookup() {
        let config = config_with(vec![
            profile_of(
                "Default",
                false,
                vec![],
                true,
                vec![layer_of(vec![
                    (Button::Back, key_tap(Key::A)),
                    (Button::Middle, key_tap(Key::B)),
                ])],
            ),
            profile_of(
                "Firefox",
                true,
                vec![AppMatch {
                    process: Some("firefox".into()),
                    ..Default::default()
                }],
                true,
                vec![layer_of(vec![(Button::Forward, key_tap(Key::F))])],
            ),
        ]);
        // Config::validate rejects this config, but Engine::new says the config
        // must already be validated; keep the lookup guard defensive anyway.
        let mut engine = Engine::new(config);
        let bound = engine.bound_buttons();
        assert_eq!(bound.into_iter().collect::<Vec<_>>(), vec![Button::Forward]);
        for button in [Button::Back, Button::Middle] {
            let down = engine.handle(InputEvent::ButtonDown(button), ts(0));
            assert_eq!(down.disposition, Disposition::Pass);
            assert!(down.events.is_empty());
            engine.handle(InputEvent::ButtonUp(button), ts(1));
        }
        engine.set_active_app(&app("firefox"), ts(2));
        let inherited = engine.handle(InputEvent::ButtonDown(Button::Back), ts(3));
        assert_eq!(inherited.disposition, Disposition::Pass);
        assert!(inherited.events.is_empty());
        engine.handle(InputEvent::ButtonUp(Button::Back), ts(4));
        let own = engine.handle(InputEvent::ButtonDown(Button::Forward), ts(5));
        assert_eq!(own.disposition, Disposition::Consume);
        assert_eq!(pressed_keys(&own.events), vec![Key::F]);
    }

    #[test]
    fn release_all_flushes_remaining_reference_counts() {
        // The flush is defensive: public actions balance their counts, so seed
        // non-zero counts directly to ensure release_all emits final ups.
        let mut engine = engine_for(vec![layer_of(vec![])]);
        engine.key_counts[key_index(Key::A)] = 2;
        engine.button_counts[button_index(Button::Left)] = 2;
        let releases = engine.set_paused(true, ts(0));
        assert_eq!(key_events(&releases), vec![(Key::A, false)]);
        assert_eq!(button_events(&releases), vec![(Button::Left, false)]);
        assert!(engine.key_counts.iter().all(|&count| count == 0));
        assert!(engine.button_counts.iter().all(|&count| count == 0));

        let mut engine = engine_for(vec![layer_of(vec![])]);
        engine.key_counts[key_index(Key::B)] = 1;
        engine.button_counts[button_index(Button::Right)] = 3;
        let releases = engine.set_config(Config::default(), ts(1));
        assert_eq!(key_events(&releases), vec![(Key::B, false)]);
        assert_eq!(button_events(&releases), vec![(Button::Right, false)]);
        assert!(engine.key_counts.iter().all(|&count| count == 0));
        assert!(engine.button_counts.iter().all(|&count| count == 0));
    }

    #[test]
    fn tap_style_actions_on_held_outputs_emit_nothing() {
        let mut engine = engine_for(vec![layer_of(vec![
            (
                Button::Back,
                Action::Button {
                    button: Button::Left,
                },
            ),
            (
                Button::Forward,
                Action::DoubleClick {
                    button: Button::Left,
                },
            ),
            (
                Button::Extra1,
                Action::Sequence {
                    steps: vec![SequenceStep::Click {
                        button: Button::Left,
                    }],
                },
            ),
            (Button::Extra2, keys_hold(&[Key::Ctrl])),
            (Button::Extra3, key_tap(Key::Ctrl)),
        ])]);
        let out = engine.handle(InputEvent::ButtonDown(Button::Back), ts(0));
        assert_eq!(button_events(&out.events), vec![(Button::Left, true)]);

        // DoubleClick on a held button is a net-zero no-op.
        let out = engine.handle(InputEvent::ButtonDown(Button::Forward), ts(1));
        assert_eq!(out.disposition, Disposition::Consume);
        assert!(out.events.is_empty());
        let out = engine.handle(InputEvent::ButtonUp(Button::Forward), ts(2));
        assert_eq!(out.disposition, Disposition::Consume);
        assert!(out.events.is_empty());

        // Sequence Click on a held button is also a net-zero no-op.
        let out = engine.handle(InputEvent::ButtonDown(Button::Extra1), ts(3));
        assert_eq!(out.disposition, Disposition::Consume);
        assert!(out.events.is_empty());
        assert!(engine.next_deadline().is_none());
        let out = engine.handle(InputEvent::ButtonUp(Button::Extra1), ts(4));
        assert_eq!(out.disposition, Disposition::Consume);

        // Keys Tap on an already-held key emits nothing.
        let out = engine.handle(InputEvent::ButtonDown(Button::Extra2), ts(5));
        assert_eq!(key_events(&out.events), vec![(Key::Ctrl, true)]);
        let out = engine.handle(InputEvent::ButtonDown(Button::Extra3), ts(6));
        assert_eq!(out.disposition, Disposition::Consume);
        assert!(out.events.is_empty());
        let out = engine.handle(InputEvent::ButtonUp(Button::Extra3), ts(7));
        assert_eq!(out.disposition, Disposition::Consume);
        assert!(out.events.is_empty());

        let out = engine.handle(InputEvent::ButtonUp(Button::Extra2), ts(8));
        assert_eq!(key_events(&out.events), vec![(Key::Ctrl, false)]);
        let out = engine.handle(InputEvent::ButtonUp(Button::Back), ts(9));
        assert_eq!(button_events(&out.events), vec![(Button::Left, false)]);
    }

    #[test]
    fn wheel_run_spawns_at_most_once_per_event() {
        let argv = vec!["echo".to_string(), "hi".to_string()];
        let mut engine = engine_for(vec![layer_of(vec![(
            Button::WheelUp,
            Action::Run { argv: argv.clone() },
        )])]);
        let out = engine.handle(
            InputEvent::Wheel {
                axis: WheelAxis::Vertical,
                delta: 1920,
            },
            ts(0),
        );
        assert_eq!(out.disposition, Disposition::Consume);
        assert_eq!(out.events, vec![OutputEvent::Spawn { argv: argv.clone() }]);
        // A single notch accumulates a new fire and spawns once again.
        let out = engine.handle(
            InputEvent::Wheel {
                axis: WheelAxis::Vertical,
                delta: 120,
            },
            ts(1),
        );
        assert_eq!(out.disposition, Disposition::Consume);
        assert_eq!(out.events, vec![OutputEvent::Spawn { argv }]);
    }

    #[test]
    fn key_index_matches_key_all_order() {
        assert_eq!(Key::ALL.len(), KEY_COUNT);
        for (index, key) in Key::ALL.iter().enumerate() {
            assert_eq!(key_index(*key), index);
        }
    }

    // --- no-stuck-outputs randomized regression test -------------------------

    struct Lcg(u64);

    impl Lcg {
        fn next_u32(&mut self) -> u32 {
            self.0 = self
                .0
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (self.0 >> 33) as u32
        }

        fn below(&mut self, n: u32) -> u32 {
            self.next_u32() % n
        }
    }

    #[derive(Default)]
    struct Seen {
        key_press: bool,
        button_press: bool,
        wheel: bool,
        spawn: bool,
    }

    fn record_outputs(
        events: &[OutputEvent],
        keys: &mut BTreeMap<Key, i32>,
        buttons: &mut BTreeMap<Button, i32>,
        seen: &mut Seen,
    ) {
        for event in events {
            match event {
                OutputEvent::Key { key, pressed } => {
                    let down = keys.entry(*key).or_insert(0);
                    if *pressed {
                        assert_eq!(*down, 0, "key {key:?} pressed while already down");
                        *down = 1;
                        seen.key_press = true;
                    } else {
                        assert_eq!(*down, 1, "key {key:?} released while not down");
                        *down = 0;
                    }
                }
                OutputEvent::Button { button, pressed } => {
                    assert!(
                        !button.is_wheel(),
                        "wheel button cannot be output as Button"
                    );
                    let down = buttons.entry(*button).or_insert(0);
                    if *pressed {
                        assert_eq!(*down, 0, "button {button:?} pressed while already down");
                        *down = 1;
                        seen.button_press = true;
                    } else {
                        assert_eq!(*down, 1, "button {button:?} released while not down");
                        *down = 0;
                    }
                }
                OutputEvent::Wheel { .. } => seen.wheel = true,
                OutputEvent::Spawn { .. } => seen.spawn = true,
            }
        }
    }

    #[test]
    fn no_stuck_outputs_under_randomized_events() {
        let default = profile_of(
            "Default",
            true,
            vec![],
            true,
            vec![
                layer_of(vec![
                    (
                        Button::Left,
                        Action::Button {
                            button: Button::Right,
                        },
                    ),
                    (
                        Button::Right,
                        Action::DoubleClick {
                            button: Button::Forward,
                        },
                    ),
                    (
                        Button::Middle,
                        Action::Keys {
                            keys: vec![Key::Ctrl, Key::A],
                            mode: KeyMode::Tap,
                        },
                    ),
                    (Button::Back, keys_hold(&[Key::Shift, Key::B])),
                    (
                        Button::Forward,
                        smooth_scroll(ScrollDirection::Up, 10.0, 30.0, 20.0, 100, 120),
                    ),
                    (Button::Extra1, wheel_steps(ScrollDirection::Down, 2, 20)),
                    (Button::Extra2, Action::LayerHold { layer: 2 }),
                    (Button::Extra3, Action::LayerToggle { layer: 3 }),
                    (Button::WheelUp, Action::LayerNext),
                    (
                        Button::WheelDown,
                        Action::Run {
                            argv: vec!["echo".into(), "hi".into()],
                        },
                    ),
                    (
                        Button::WheelLeft,
                        Action::Sequence {
                            steps: vec![
                                SequenceStep::Keys {
                                    keys: vec![Key::C, Key::D],
                                },
                                SequenceStep::KeyDown { key: Key::E },
                                SequenceStep::Delay { ms: 50 },
                                SequenceStep::KeyUp { key: Key::E },
                                SequenceStep::Click {
                                    button: Button::Left,
                                },
                            ],
                        },
                    ),
                    (Button::WheelRight, Action::Disabled),
                ]),
                layer_of(vec![
                    (
                        Button::Left,
                        Action::Button {
                            button: Button::Right,
                        },
                    ),
                    (
                        Button::Middle,
                        Action::Button {
                            button: Button::Right,
                        },
                    ),
                    (Button::Back, keys_hold(&[Key::Ctrl])),
                    (
                        Button::Extra1,
                        Action::Keys {
                            keys: vec![Key::Ctrl, Key::Equal],
                            mode: KeyMode::Tap,
                        },
                    ),
                ]),
                layer_of(vec![(Button::Left, Action::Default)]),
            ],
        );
        let firefox = profile_of(
            "Firefox",
            true,
            vec![AppMatch {
                process: Some("firefox".into()),
                ..Default::default()
            }],
            true,
            vec![layer_of(vec![])],
        );
        let config = config_with(vec![default, firefox]);
        config
            .validate()
            .expect("randomized test config must validate");
        let original = config.clone();
        // Structurally different config swapped in by set_config during the run:
        // fewer profiles, fewer layers and a changed binding.
        let mut alternate = config.clone();
        alternate.profiles.pop();
        alternate.profiles[0].layers.pop();
        alternate.profiles[0].layers[0]
            .bindings
            .insert(Button::Forward, key_tap(Key::F));
        alternate.profiles[0].layers[0]
            .bindings
            .insert(Button::Extra3, Action::LayerToggle { layer: 2 });
        alternate
            .validate()
            .expect("alternate randomized config must validate");
        let mut engine = Engine::new(config);

        let physical_buttons = [
            Button::Left,
            Button::Right,
            Button::Middle,
            Button::Back,
            Button::Forward,
            Button::Extra1,
            Button::Extra2,
            Button::Extra3,
        ];
        let mut rng = Lcg(0x1234_5678_9abc_def0);
        let mut now = ts(0);
        let mut down = [false; 8];
        let mut held_press: [Option<bool>; 8] = [None; 8];
        let mut swallow = [false; 8];
        let mut keys: BTreeMap<Key, i32> = BTreeMap::new();
        let mut buttons: BTreeMap<Button, i32> = BTreeMap::new();
        let mut seen = Seen::default();
        let mut paused = false;

        for _ in 0..2_500 {
            now = ts(now.as_micros() + rng.below(5_000) as u64);
            match rng.below(100) {
                0..=27 => {
                    let i = rng.below(8) as usize;
                    let out = engine.handle(InputEvent::ButtonDown(physical_buttons[i]), now);
                    if paused {
                        // Pausing passes events through and leaves stale markers alone.
                        assert_eq!(out.disposition, Disposition::Pass);
                    } else {
                        // A new physical press clears any stale swallow marker.
                        swallow[i] = false;
                        if held_press[i].is_none() {
                            held_press[i] = Some(out.disposition == Disposition::Consume);
                        } else {
                            let expected = if held_press[i] == Some(true) {
                                Disposition::Consume
                            } else {
                                Disposition::Pass
                            };
                            assert_eq!(out.disposition, expected);
                        }
                    }
                    if !down[i] {
                        down[i] = true;
                    }
                    record_outputs(&out.events, &mut keys, &mut buttons, &mut seen);
                }
                28..=55 => {
                    let i = rng.below(8) as usize;
                    let out = engine.handle(InputEvent::ButtonUp(physical_buttons[i]), now);
                    if swallow[i] {
                        // One-shot marker wins over the paused short-circuit.
                        assert_eq!(out.disposition, Disposition::Consume);
                        swallow[i] = false;
                    } else if paused {
                        assert_eq!(out.disposition, Disposition::Pass);
                    } else {
                        let expected = if held_press[i] == Some(true) {
                            Disposition::Consume
                        } else {
                            Disposition::Pass
                        };
                        assert_eq!(out.disposition, expected);
                    }
                    held_press[i] = None;
                    if down[i] {
                        down[i] = false;
                    }
                    record_outputs(&out.events, &mut keys, &mut buttons, &mut seen);
                }
                56..=73 => {
                    let axis = if rng.below(2) == 0 {
                        WheelAxis::Vertical
                    } else {
                        WheelAxis::Horizontal
                    };
                    let choices = [15, 60, 120, 240, -15, -60, -120, -240, 1, -1];
                    let delta = choices[rng.below(choices.len() as u32) as usize];
                    let out = engine.handle(InputEvent::Wheel { axis, delta }, now);
                    if paused {
                        assert_eq!(out.disposition, Disposition::Pass);
                    }
                    record_outputs(&out.events, &mut keys, &mut buttons, &mut seen);
                }
                74..=80 => {
                    let app_info = match rng.below(3) {
                        0 => app("firefox"),
                        1 => app("unknown"),
                        _ => AppInfo::default(),
                    };
                    engine.set_active_app(&app_info, now);
                }
                81..=87 => {
                    let out = engine.tick(now);
                    record_outputs(&out, &mut keys, &mut buttons, &mut seen);
                }
                88..=91 => {
                    let out = engine.set_paused(true, now);
                    if !paused {
                        for i in 0..8 {
                            if held_press[i] == Some(true) {
                                swallow[i] = true;
                            }
                            held_press[i] = None;
                        }
                        paused = true;
                    }
                    record_outputs(&out, &mut keys, &mut buttons, &mut seen);
                }
                92..=93 => {
                    let out = engine.set_paused(false, now);
                    record_outputs(&out, &mut keys, &mut buttons, &mut seen);
                    paused = false;
                }
                _ => {
                    let next = if rng.below(2) == 0 {
                        original.clone()
                    } else {
                        alternate.clone()
                    };
                    let out = engine.set_config(next, now);
                    for i in 0..8 {
                        if held_press[i] == Some(true) {
                            swallow[i] = true;
                        }
                        held_press[i] = None;
                    }
                    record_outputs(&out, &mut keys, &mut buttons, &mut seen);
                }
            }
        }
        if paused {
            let out = engine.set_paused(false, now);
            record_outputs(&out, &mut keys, &mut buttons, &mut seen);
        }
        // Make sure the wheel bindings also fire at least once regardless of
        // where the random sequence left the active layer.
        for (axis, delta) in [
            (WheelAxis::Vertical, 120),
            (WheelAxis::Horizontal, 120),
            (WheelAxis::Horizontal, -120),
        ] {
            let out = engine.handle(InputEvent::Wheel { axis, delta }, now);
            record_outputs(&out.events, &mut keys, &mut buttons, &mut seen);
        }

        // Release every physical button that is still held.
        for (i, &button) in physical_buttons.iter().enumerate() {
            if down[i] {
                let out = engine.handle(InputEvent::ButtonUp(button), now);
                record_outputs(&out.events, &mut keys, &mut buttons, &mut seen);
            }
        }

        // Tick through everything scheduled within the next 60 seconds.
        let deadline_limit = ts(now.as_micros() + 60 * S);
        let mut guard = 0;
        while let Some(deadline) = engine.next_deadline() {
            assert!(
                deadline <= deadline_limit,
                "timer scheduled beyond 60 s: {deadline:?}"
            );
            if deadline > now {
                now = deadline;
            }
            let out = engine.tick(now);
            record_outputs(&out, &mut keys, &mut buttons, &mut seen);
            guard += 1;
            assert!(guard < 1_000_000, "timer loop did not settle");
        }
        let final_tick = engine.tick(deadline_limit);
        record_outputs(&final_tick, &mut keys, &mut buttons, &mut seen);
        assert!(final_tick.is_empty());
        assert!(engine.next_deadline().is_none());

        assert!(
            keys.values().all(|&count| count == 0),
            "keys left pressed: {keys:?}"
        );
        assert!(
            buttons.values().all(|&count| count == 0),
            "buttons left pressed: {buttons:?}"
        );
        assert!(seen.key_press, "randomized test never produced a key event");
        assert!(
            seen.button_press,
            "randomized test never produced a button event"
        );
        assert!(seen.wheel, "randomized test never produced a wheel event");
        assert!(seen.spawn, "randomized test never produced a Spawn event");
    }
}
