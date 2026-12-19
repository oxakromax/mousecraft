//! What happens to a physical event: whether the applications see it, and what
//! `Hooks` is told. Pure, so that `tests/windows_logic.rs` runs it everywhere.

use std::collections::{BTreeSet, VecDeque};

use mousecraft_core::{AppInfo, Button, Disposition, InputEvent};

/// `Hooks`, once its lock is held.
pub(super) trait Core {
    fn input(&mut self, event: InputEvent) -> Disposition;
    fn app(&mut self, info: AppInfo);
}

/// Waiting for the `Hooks` lock, in order.
enum Pending {
    Input(InputEvent),
    App(AppInfo),
}

#[derive(Default)]
pub(super) struct Router {
    /// Down was consumed and Up has not been seen.
    consumed: BTreeSet<Button>,
    /// Down passed and was fed to `Hooks`; the engine counts it as physically held.
    passed: BTreeSet<Button>,
    /// Down passed without `Hooks` knowing.
    unfed: BTreeSet<Button>,
    /// Released on the engine's behalf; the physical Up is still to come.
    released: BTreeSet<Button>,
    pending: VecDeque<Pending>,
}

impl Router {
    /// Decide what happens to a physical event. `core` is `None` when the lock
    /// could not be taken. `os_down` says that, for an Up, the system still holds
    /// the button down: it saw the press, so it must see the release.
    pub fn handle(
        &mut self,
        event: InputEvent,
        mut core: Option<&mut dyn Core>,
        os_down: bool,
    ) -> Disposition {
        if let Some(core) = core.as_deref_mut() {
            self.drain(core);
        }
        match event {
            InputEvent::ButtonDown(button) => {
                self.released.remove(&button);
                self.unfed.remove(&button);
                // Still consumed means the previous release got lost.
                let missed = self.consumed.remove(&button);
                let release = InputEvent::ButtonUp(button);
                match core {
                    Some(core) => {
                        if missed {
                            self.feed(core, release);
                        }
                        self.feed(core, event)
                    }
                    None => {
                        if missed {
                            self.pending.push_back(Pending::Input(release));
                        }
                        self.unfed.insert(button);
                        Disposition::Pass
                    }
                }
            }
            InputEvent::ButtonUp(button) => {
                // A passed press the engine counted as physically held. Its Up is
                // consumed only when an action or macro still holds the button;
                // any other Consume while the OS saw the press must not swallow it.
                let mut held_by_action = false;
                let disposition = if self.unfed.remove(&button) {
                    Disposition::Pass
                } else if self.released.remove(&button) {
                    Disposition::Consume
                } else if let Some(core) = core {
                    let was_passed = self.passed.contains(&button);
                    let disposition = self.feed(core, event);
                    held_by_action = was_passed && disposition == Disposition::Consume;
                    disposition
                } else {
                    // `Hooks` saw the press, so it gets the release later, whether
                    // or not the applications see it now.
                    self.pending.push_back(Pending::Input(event));
                    if self.consumed.remove(&button) {
                        Disposition::Consume
                    } else {
                        Disposition::Pass
                    }
                };
                if os_down && !held_by_action {
                    Disposition::Pass
                } else {
                    disposition
                }
            }
            InputEvent::Wheel { .. } => match core {
                Some(core) => self.feed(core, event),
                None => Disposition::Pass,
            },
        }
    }

    /// An autorepeat of a key that is already down. It never goes to `Hooks`:
    /// it is swallowed when the original press was consumed or released on the
    /// engine's behalf, and passed otherwise.
    pub fn repeat(&mut self, button: Button) -> Disposition {
        if self.consumed.contains(&button) || self.released.contains(&button) {
            Disposition::Consume
        } else {
            Disposition::Pass
        }
    }

    /// Whether a consumed key trigger is still waiting for its Up. The keyboard
    /// hook stays installed until then (or until a session loss/desktop switch).
    pub fn has_consumed_key(&self) -> bool {
        self.consumed.iter().any(|button| button.is_key())
    }

    /// The keyboard hook is going away: feed the Up of every held key to the
    /// engine and drop released keys so a late Up is not swallowed by a new hook.
    pub fn remove_keyboard_hook(&mut self) {
        let mut keys = Vec::new();
        self.consumed.retain(|button| {
            if button.is_key() {
                keys.push(*button);
                false
            } else {
                true
            }
        });
        self.passed.retain(|button| {
            if button.is_key() {
                keys.push(*button);
                false
            } else {
                true
            }
        });
        self.released.retain(|button| !button.is_key());
        for button in keys {
            self.pending
                .push_back(Pending::Input(InputEvent::ButtonUp(button)));
        }
    }

    fn feed(&mut self, core: &mut dyn Core, event: InputEvent) -> Disposition {
        let disposition = core.input(event);
        match event {
            InputEvent::ButtonDown(button) if disposition == Disposition::Consume => {
                self.consumed.insert(button);
                self.passed.remove(&button);
            }
            InputEvent::ButtonDown(button) => {
                self.passed.insert(button);
            }
            InputEvent::ButtonUp(button) => {
                self.consumed.remove(&button);
                self.passed.remove(&button);
            }
            InputEvent::Wheel { .. } => {}
        }
        disposition
    }

    /// Give `Hooks` everything that was waiting for the lock.
    pub fn drain(&mut self, core: &mut dyn Core) {
        while let Some(pending) = self.pending.pop_front() {
            match pending {
                Pending::Input(event) => {
                    self.feed(core, event);
                }
                Pending::App(info) => core.app(info),
            }
        }
    }

    pub fn queue_app(&mut self, info: AppInfo) {
        self.pending.push_back(Pending::App(info));
    }

    /// Release every consumed button and every passed press the engine counted as
    /// physically held: the physical releases may never reach us. Consumed buttons
    /// swallow their late Up; passed ones do not, since the OS saw that press.
    pub fn release_all(&mut self) {
        self.release_all_keeping(|_| false);
    }

    /// Like [`Self::release_all`], but a passed button for which `still_down` is
    /// true stays held by the engine (a stall does not mean its physical Up was
    /// lost).
    pub fn release_all_keeping(&mut self, still_down: impl Fn(Button) -> bool) {
        for button in std::mem::take(&mut self.consumed) {
            self.released.insert(button);
            self.pending
                .push_back(Pending::Input(InputEvent::ButtonUp(button)));
        }
        for button in std::mem::take(&mut self.passed) {
            if still_down(button) {
                self.passed.insert(button);
            } else {
                self.pending
                    .push_back(Pending::Input(InputEvent::ButtonUp(button)));
            }
        }
    }
}
