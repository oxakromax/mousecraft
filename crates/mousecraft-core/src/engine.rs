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
//! Consumed without effect when the first press was consumed.
//!
//! **Wheel input.** `InputEvent::Wheel` maps to `WheelUp/Down/Left/Right` by sign.
//! If that wheel button has a binding, the event is Consumed and the binding runs as
//! a press immediately followed by a release (hold-style actions such as `Button`
//! or `Keys{mode: Hold}` therefore tap). Hi-res wheels send fractions of a notch: the
//! engine accumulates per direction and fires once per full 120 units; partial
//! accumulations are still Consumed. `Scroll` bound to a wheel button sends `steps`
//! notches per fire regardless of `mode`.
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
//!   anything the sequence holds down.
//!
//! **Switching.** `set_active_app` changes the active profile (and resets the toggled
//! layer to 1) but does not touch held buttons, which finish with their original
//! actions. `set_config` and `set_paused(true)` first release everything currently held
//! (keys, buttons, sequences; smooth scroll stops without inertia) and return those
//! release events. While paused every event is Passed.

use std::collections::BTreeSet;

use crate::config::Config;
use crate::input::{AppInfo, Button, InputEvent, OutputEvent, Timestamp};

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

/// See the module docs for the full behaviour. The config must already be validated.
pub struct Engine {
    config: Config,
    // Implementation state goes here (private).
}

impl Engine {
    pub fn new(config: Config) -> Self {
        let _ = &config;
        todo!()
    }

    pub fn config(&self) -> &Config {
        &self.config
    }

    /// Replace the config. Returns release events for everything held.
    pub fn set_config(&mut self, config: Config, now: Timestamp) -> Vec<OutputEvent> {
        let _ = (config, now);
        todo!()
    }

    /// Returns release events when pausing with things held.
    pub fn set_paused(&mut self, paused: bool, now: Timestamp) -> Vec<OutputEvent> {
        let _ = (paused, now);
        todo!()
    }

    pub fn is_paused(&self) -> bool {
        todo!()
    }

    pub fn set_active_app(&mut self, app: &AppInfo, now: Timestamp) {
        let _ = (app, now);
        todo!()
    }

    pub fn handle(&mut self, event: InputEvent, now: Timestamp) -> EngineOutput {
        let _ = (event, now);
        todo!()
    }

    /// Advance timers. Call when `now >= next_deadline()`; calling earlier is harmless.
    pub fn tick(&mut self, now: Timestamp) -> Vec<OutputEvent> {
        let _ = now;
        todo!()
    }

    /// When `tick` next needs to run, or `None` if nothing is scheduled.
    pub fn next_deadline(&self) -> Option<Timestamp> {
        todo!()
    }

    /// Name of the active profile.
    pub fn active_profile(&self) -> &str {
        todo!()
    }

    /// Active layer, 1-based.
    pub fn active_layer(&self) -> usize {
        todo!()
    }

    /// Every button bound to something other than `Action::Default` in any enabled
    /// profile and layer. Backends use it to decide what to intercept.
    pub fn bound_buttons(&self) -> BTreeSet<Button> {
        todo!()
    }
}
