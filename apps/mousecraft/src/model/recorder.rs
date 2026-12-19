//! The macro recorder: a list of timed presses and releases, turned into steps.
//! Times are milliseconds since the recording started, so tests can fake them.

use mousecraft_core::config::{SequenceStep, simplify_steps};
use mousecraft_core::{Button, Key};

use super::{MAX_CHORD_KEYS, MAX_STEPS};

/// A recording stops by itself after this long.
pub const RECORD_LIMIT_MS: u64 = 60_000;
/// Pauses are rounded to this, and shorter ones are dropped.
const DELAY_UNIT_MS: u64 = 10;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Held {
    Key(Key),
    Button(Button),
}

#[derive(Debug, Default)]
pub struct Recorder {
    events: Vec<(u64, SequenceStep)>,
    /// What is down, with the name the toolkit gave it on the way down.
    held: Vec<(String, Held)>,
    /// Keys that could not be turned into a [`Key`], as typed.
    unmapped: Vec<String>,
    /// Unmapped keys that are down, so their release is not mistaken for a
    /// release of a mapped key that is still held.
    unmapped_down: Vec<String>,
}

/// What a finished recording amounts to.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct Recording {
    pub steps: Vec<SequenceStep>,
    pub unmapped: Vec<String>,
    /// Some events did not fit in a macro.
    pub truncated: bool,
}

impl Recorder {
    /// Number of presses and releases so far.
    pub fn len(&self) -> usize {
        self.events.len()
    }

    fn is_held(&self, held: Held) -> bool {
        self.held.iter().any(|(_, h)| *h == held)
    }

    fn press(&mut self, name: &str, held: Held, at: u64) {
        // Autorepeat sends more presses of a key that is already down.
        if self.is_held(held) || at > RECORD_LIMIT_MS {
            return;
        }
        if matches!(held, Held::Key(_))
            && self
                .held
                .iter()
                .filter(|(_, h)| matches!(h, Held::Key(_)))
                .count()
                >= MAX_CHORD_KEYS
        {
            return;
        }
        self.held.push((name.to_string(), held));
        self.events.push((at, step(held, true)));
    }

    fn release_at(&mut self, index: usize, at: u64) {
        let (_, held) = self.held.remove(index);
        self.events
            .push((at.min(RECORD_LIMIT_MS), step(held, false)));
    }

    pub fn key_down(&mut self, name: &str, key: Key, at: u64) {
        self.press(name, Held::Key(key), at);
    }

    /// Release the key pressed as `name`. The toolkit may name a symbol
    /// differently once Shift is up, so `key` and then the only key that is not
    /// a modifier are tried too.
    pub fn key_up(&mut self, name: &str, key: Option<Key>, at: u64) {
        let by_name = self
            .held
            .iter()
            .position(|(n, h)| matches!(h, Held::Key(_)) && n == name);
        let by_key = key.and_then(|key| self.held.iter().position(|(_, h)| *h == Held::Key(key)));
        if let Some(index) = by_name.or(by_key) {
            self.release_at(index, at);
            return;
        }
        // The release of a key we could not map may arrive under a different
        // name than anything we hold; it must not close the only held key.
        if self.unmapped_down.pop().is_some() {
            return;
        }
        let only = {
            let mut plain = self
                .held
                .iter()
                .enumerate()
                .filter(|(_, (_, h))| matches!(h, Held::Key(k) if !is_modifier(*k)));
            let first = plain.next().map(|(index, _)| index);
            match first {
                Some(index) if plain.next().is_none() => Some(index),
                _ => None,
            }
        };
        if let Some(index) = only {
            self.release_at(index, at);
        }
    }

    /// Bring the modifiers to the given state, as `(Ctrl, Alt, Shift, Super)`.
    pub fn modifiers(&mut self, down: [bool; 4], at: u64) {
        const MODIFIERS: [Key; 4] = [Key::Ctrl, Key::Alt, Key::Shift, Key::Super];
        for (key, down) in MODIFIERS.into_iter().zip(down) {
            if down {
                self.press("", Held::Key(key), at);
            } else if let Some(index) = self.held.iter().position(|(_, h)| *h == Held::Key(key)) {
                self.release_at(index, at);
            }
        }
    }

    pub fn button_down(&mut self, button: Button, at: u64) {
        self.press("", Held::Button(button), at);
    }

    pub fn button_up(&mut self, button: Button, at: u64) {
        if let Some(index) = self
            .held
            .iter()
            .position(|(_, h)| *h == Held::Button(button))
        {
            self.release_at(index, at);
        }
    }

    pub fn unmapped(&mut self, typed: &str) {
        if !self.unmapped.iter().any(|t| t == typed) {
            self.unmapped.push(typed.to_string());
        }
        if !self.unmapped_down.iter().any(|t| t == typed) {
            self.unmapped_down.push(typed.to_string());
        }
    }

    pub fn unmapped_keys(&self) -> &[String] {
        &self.unmapped
    }

    /// Stop at `at`: release what is still down and build the steps, with the
    /// pauses between them if `timing`.
    pub fn finish(mut self, at: u64, timing: bool) -> Recording {
        while !self.held.is_empty() {
            // Last pressed, first released.
            self.release_at(self.held.len() - 1, at);
        }
        let mut steps = Vec::new();
        let mut last = None;
        for (at, step) in self.events {
            if let Some(last) = last
                && timing
            {
                let pause: u64 = at.saturating_sub(last);
                if pause >= DELAY_UNIT_MS {
                    let ms = (pause + DELAY_UNIT_MS / 2) / DELAY_UNIT_MS * DELAY_UNIT_MS;
                    steps.push(SequenceStep::Delay { ms: ms as u32 });
                }
            }
            last = Some(at);
            steps.push(step);
        }
        let mut steps = simplify_steps(collapse_nested_taps(steps));
        let truncated = steps.len() > MAX_STEPS;
        steps.truncate(MAX_STEPS);
        // Rounding up may not take a run past what a macro may wait.
        let mut waited = 0;
        for step in &mut steps {
            if let SequenceStep::Delay { ms } = step {
                *ms = (*ms).min(RECORD_LIMIT_MS as u32 - waited);
                waited += *ms;
            }
        }
        Recording {
            steps,
            unmapped: self.unmapped,
            truncated,
        }
    }
}

fn is_modifier(key: Key) -> bool {
    matches!(key, Key::Ctrl | Key::Alt | Key::Shift | Key::Super)
}

/// A key tapped while another non-modifier stays down is a tap, not a chord
/// with the held key, when a lone key with the same timing would simplify to
/// one. A delay or another event between its press and release keeps them apart.
fn collapse_nested_taps(steps: Vec<SequenceStep>) -> Vec<SequenceStep> {
    let mut out = Vec::with_capacity(steps.len());
    let mut open_non_modifiers: Vec<Key> = Vec::new();
    let mut steps = steps.into_iter().peekable();
    while let Some(step) = steps.next() {
        match step {
            SequenceStep::KeyDown { key } => {
                if !is_modifier(key)
                    && !open_non_modifiers.is_empty()
                    && matches!(steps.peek(), Some(SequenceStep::KeyUp { key: up }) if *up == key)
                {
                    steps.next();
                    out.push(SequenceStep::Keys { keys: vec![key] });
                } else {
                    if !is_modifier(key) {
                        open_non_modifiers.push(key);
                    }
                    out.push(SequenceStep::KeyDown { key });
                }
            }
            SequenceStep::KeyUp { key } => {
                if !is_modifier(key)
                    && let Some(index) = open_non_modifiers.iter().rposition(|k| *k == key)
                {
                    open_non_modifiers.remove(index);
                }
                out.push(SequenceStep::KeyUp { key });
            }
            other => out.push(other),
        }
    }
    out
}

fn step(held: Held, down: bool) -> SequenceStep {
    match (held, down) {
        (Held::Key(key), true) => SequenceStep::KeyDown { key },
        (Held::Key(key), false) => SequenceStep::KeyUp { key },
        (Held::Button(button), true) => SequenceStep::ButtonDown { button },
        (Held::Button(button), false) => SequenceStep::ButtonUp { button },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NONE: [bool; 4] = [false; 4];

    fn keys(keys: &[Key]) -> SequenceStep {
        SequenceStep::Keys {
            keys: keys.to_vec(),
        }
    }

    fn delay(ms: u32) -> SequenceStep {
        SequenceStep::Delay { ms }
    }

    #[test]
    fn chords_clicks_and_rounded_delays() {
        let mut rec = Recorder::default();
        rec.modifiers([true, false, false, false], 0);
        rec.key_down("c", Key::C, 4);
        rec.key_up("c", Some(Key::C), 6);
        rec.modifiers(NONE, 8);
        rec.button_down(Button::Left, 134);
        rec.button_up(Button::Left, 137);
        rec.key_down("a", Key::A, 500);
        rec.key_up("a", Some(Key::A), 900);
        let steps = rec.finish(5000, true).steps;
        assert_eq!(
            steps,
            [
                keys(&[Key::Ctrl, Key::C]),
                delay(130),
                SequenceStep::Click {
                    button: Button::Left
                },
                delay(360),
                SequenceStep::KeyDown { key: Key::A },
                delay(400),
                SequenceStep::KeyUp { key: Key::A },
            ]
        );
    }

    #[test]
    fn without_timing_there_are_no_delays() {
        let mut rec = Recorder::default();
        rec.key_down("a", Key::A, 0);
        rec.key_up("a", None, 700);
        rec.key_down("escape", Key::Escape, 3000);
        rec.key_up("escape", None, 3400);
        assert_eq!(
            rec.finish(9000, false).steps,
            [keys(&[Key::A]), keys(&[Key::Escape])]
        );
    }

    #[test]
    fn stopping_closes_what_is_held_and_ignores_autorepeat() {
        let mut rec = Recorder::default();
        rec.modifiers([false, false, true, false], 0);
        rec.key_down("w", Key::W, 100);
        rec.key_down("w", Key::W, 600);
        rec.button_down(Button::Right, 700);
        let done = rec.finish(1000, false);
        assert_eq!(
            done.steps,
            [
                SequenceStep::KeyDown { key: Key::Shift },
                SequenceStep::KeyDown { key: Key::W },
                // A press and release with nothing between is a click.
                SequenceStep::Click {
                    button: Button::Right
                },
                SequenceStep::KeyUp { key: Key::W },
                SequenceStep::KeyUp { key: Key::Shift },
            ]
        );
    }

    #[test]
    fn a_symbol_released_after_shift_still_releases_its_key() {
        let mut rec = Recorder::default();
        rec.modifiers([false, false, true, false], 0);
        rec.key_down("!", Key::Digit1, 1);
        rec.modifiers(NONE, 2);
        rec.key_up("1", Some(Key::Digit1), 3);
        rec.key_down("a", Key::A, 4);
        assert_eq!(rec.len(), 5);
    }

    #[test]
    fn unmapped_keys_are_listed_once() {
        let mut rec = Recorder::default();
        rec.unmapped("ñ");
        rec.unmapped("ñ");
        rec.unmapped("¡");
        assert_eq!(rec.finish(10, true).unmapped, ["ñ", "¡"]);
    }

    #[test]
    fn events_after_the_limit_and_beyond_the_step_limit_are_dropped() {
        let mut rec = Recorder::default();
        rec.key_down("a", Key::A, RECORD_LIMIT_MS + 1);
        assert_eq!(rec.len(), 0);
        for i in 0..600 {
            rec.key_down("a", Key::A, i);
            rec.key_up("a", None, i);
        }
        let done = rec.finish(700, false);
        assert!(done.truncated);
        assert_eq!(done.steps.len(), MAX_STEPS);
    }

    #[test]
    fn chords_never_exceed_sixteen_keys_or_repeat_a_key() {
        let held_keys = |rec: &Recorder| -> Vec<Key> {
            rec.held
                .iter()
                .filter_map(|(_, held)| match held {
                    Held::Key(key) => Some(*key),
                    _ => None,
                })
                .collect()
        };
        let mut rec = Recorder::default();
        for (i, key) in Key::ALL.into_iter().take(17).enumerate() {
            rec.key_down(&format!("k{i}"), key, i as u64);
        }
        assert_eq!(held_keys(&rec), Key::ALL[..16]);

        let mut rec = Recorder::default();
        rec.key_down("a", Key::A, 0);
        rec.key_down("b", Key::B, 1);
        rec.key_down("a", Key::A, 2);
        assert_eq!(held_keys(&rec), [Key::A, Key::B]);
    }

    #[test]
    fn nested_key_keeps_hold_time_and_collapses_only_adjacent_taps() {
        let nested = |a_up: u64, timing: bool| {
            let mut rec = Recorder::default();
            rec.key_down("w", Key::W, 0);
            rec.key_down("a", Key::A, 500);
            rec.key_up("a", Some(Key::A), a_up);
            rec.key_up("w", Some(Key::W), 3000);
            rec.finish(3100, timing).steps
        };
        assert_eq!(
            nested(2500, true),
            [
                SequenceStep::KeyDown { key: Key::W },
                delay(500),
                SequenceStep::KeyDown { key: Key::A },
                delay(2000),
                SequenceStep::KeyUp { key: Key::A },
                delay(500),
                SequenceStep::KeyUp { key: Key::W }
            ]
        );
        let tap = [
            SequenceStep::KeyDown { key: Key::W },
            delay(500),
            SequenceStep::Keys { keys: vec![Key::A] },
            delay(2500),
            SequenceStep::KeyUp { key: Key::W },
        ];
        assert_eq!(nested(505, true), tap);
        let no_delays = [
            SequenceStep::KeyDown { key: Key::W },
            SequenceStep::Keys { keys: vec![Key::A] },
            SequenceStep::KeyUp { key: Key::W },
        ];
        assert_eq!(nested(2500, false), no_delays);
        assert_eq!(nested(505, false), no_delays);
    }

    #[test]
    fn unmapped_release_must_not_release_held_key() {
        // Hold W, tap ñ on a Spanish layout (GPUI names it ";", recorded_key -> None).
        let mut rec = Recorder::default();
        rec.key_down("w", Key::W, 0);
        assert_eq!(
            crate::model::recorded_key(";", Some("ñ"), false, true, true),
            None
        );
        rec.unmapped("ñ");
        rec.key_up(";", None, 100);
        rec.key_up("w", Some(Key::W), 2000);
        assert_eq!(
            rec.finish(2100, true).steps,
            [
                SequenceStep::KeyDown { key: Key::W },
                delay(2000),
                SequenceStep::KeyUp { key: Key::W }
            ]
        );
    }
}
