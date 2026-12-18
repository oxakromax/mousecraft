//! Which physical buttons the applications did not see go down.

use std::collections::BTreeSet;

use mousecraft_core::{Button, Disposition, InputEvent};

/// What to do with a physical event before asking `Hooks`.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Route {
    /// Ask `Hooks`.
    Feed,
    /// Let it through without telling `Hooks`.
    Pass,
    /// Consume it without telling `Hooks`.
    Swallow,
    /// `Hooks` is busy: consume it and feed it later.
    Defer,
}

#[derive(Default)]
pub(super) struct Buttons {
    /// Down was consumed and Up has not been seen.
    consumed: BTreeSet<Button>,
    /// Down passed without `Hooks` knowing.
    unfed: BTreeSet<Button>,
    /// Released on the engine's behalf; the physical Up is still to come.
    released: BTreeSet<Button>,
}

impl Buttons {
    /// Route a physical event. `busy` means the `Hooks` lock could not be taken.
    pub fn route(&mut self, event: InputEvent, busy: bool) -> Route {
        match event {
            InputEvent::ButtonDown(button) => {
                self.released.remove(&button);
                self.unfed.remove(&button);
                if busy {
                    self.unfed.insert(button);
                    Route::Pass
                } else {
                    Route::Feed
                }
            }
            InputEvent::ButtonUp(button) => {
                if self.unfed.remove(&button) {
                    Route::Pass
                } else if self.released.remove(&button) {
                    Route::Swallow
                } else if !busy {
                    Route::Feed
                } else if self.consumed.remove(&button) {
                    Route::Defer
                } else {
                    Route::Pass
                }
            }
            InputEvent::Wheel { .. } if busy => Route::Pass,
            InputEvent::Wheel { .. } => Route::Feed,
        }
    }

    /// Record what `Hooks` decided about an event it was fed.
    pub fn record(&mut self, event: InputEvent, disposition: Disposition) {
        match event {
            InputEvent::ButtonDown(button) if disposition == Disposition::Consume => {
                self.consumed.insert(button);
            }
            InputEvent::ButtonDown(button) | InputEvent::ButtonUp(button) => {
                self.consumed.remove(&button);
            }
            InputEvent::Wheel { .. } => {}
        }
    }

    /// The Up to feed before `event`, if it presses a button that is still held:
    /// the real Up got lost.
    pub fn missed_release(&mut self, event: InputEvent) -> Option<InputEvent> {
        match event {
            InputEvent::ButtonDown(button) => self
                .consumed
                .remove(&button)
                .then_some(InputEvent::ButtonUp(button)),
            _ => None,
        }
    }

    /// The Ups to feed when the physical ones may never reach us.
    pub fn release_all(&mut self) -> Vec<InputEvent> {
        let buttons = std::mem::take(&mut self.consumed);
        self.released.extend(&buttons);
        buttons.into_iter().map(InputEvent::ButtonUp).collect()
    }
}

#[cfg(test)]
mod tests {
    use InputEvent::{ButtonDown, ButtonUp};

    use super::*;

    const BACK: Button = Button::Back;

    #[test]
    fn busy_hooks_defer_only_consumed_releases() {
        let mut buttons = Buttons::default();
        buttons.record(ButtonDown(BACK), Disposition::Consume);
        assert_eq!(buttons.route(ButtonUp(BACK), true), Route::Defer);
        assert_eq!(buttons.route(ButtonUp(Button::Left), true), Route::Pass);
        // A press that passed unseen keeps its release unseen.
        assert_eq!(buttons.route(ButtonDown(BACK), true), Route::Pass);
        assert_eq!(buttons.route(ButtonUp(BACK), false), Route::Pass);
    }

    #[test]
    fn forced_release_swallows_the_late_up() {
        let mut buttons = Buttons::default();
        buttons.record(ButtonDown(BACK), Disposition::Consume);
        assert_eq!(buttons.release_all(), [ButtonUp(BACK)]);
        assert_eq!(buttons.release_all(), []);
        assert_eq!(buttons.route(ButtonUp(BACK), false), Route::Swallow);
        assert_eq!(buttons.route(ButtonUp(BACK), false), Route::Feed);
    }

    #[test]
    fn second_press_releases_the_first() {
        let mut buttons = Buttons::default();
        assert_eq!(buttons.missed_release(ButtonDown(BACK)), None);
        buttons.record(ButtonDown(BACK), Disposition::Consume);
        assert_eq!(
            buttons.missed_release(ButtonDown(BACK)),
            Some(ButtonUp(BACK))
        );
        assert_eq!(buttons.missed_release(ButtonDown(BACK)), None);
    }
}
