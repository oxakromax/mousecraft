//! Ordering and framing of injected output events across the keyboard and mouse clones.

use std::collections::HashMap;

use evdev::{EventType, InputEvent};
use mousecraft_core::{Button, Key, OutputEvent};

use crate::linux::translate::{
    WheelOutputAcc, button_to_evdev, hi_res_rel, key_to_evdev, low_res_rel, wheel_axis_from_rel,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OutputTarget {
    Keyboard,
    Mouse(u64),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoutedEvent {
    pub target: OutputTarget,
    pub event: InputEvent,
}

/// Decides which clone an [`OutputEvent`] belongs to, remembering the device on
/// which each output button/key was pressed.
#[derive(Debug, Default)]
pub struct OutputRouter {
    primary: Option<u64>,
    last_action_device: Option<u64>,
    pressed_buttons: HashMap<Button, u64>,
    pressed_keys: HashMap<Key, u64>,
    wheel_out: HashMap<u64, WheelOutputAcc>,
}

impl OutputRouter {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn set_primary(&mut self, primary: Option<u64>) {
        self.primary = primary;
    }

    pub fn note_action(&mut self, device: u64) {
        self.last_action_device = Some(device);
    }

    pub fn forget_device(&mut self, device: u64) {
        self.pressed_buttons.retain(|_, value| *value != device);
        self.pressed_keys.retain(|_, value| *value != device);
        self.wheel_out.remove(&device);
        if self.last_action_device == Some(device) {
            self.last_action_device = None;
        }
        if self.primary == Some(device) {
            self.primary = None;
        }
    }

    fn default_device(&self, explicit: Option<u64>) -> Option<u64> {
        explicit.or(self.last_action_device).or(self.primary)
    }

    /// Route one engine output. `Spawn` is handled by the backend and yields no
    /// event here. `explicit` is the source device for `on_input` outputs.
    pub fn route(&mut self, output: OutputEvent, explicit: Option<u64>) -> Vec<RoutedEvent> {
        match output {
            OutputEvent::Button { button, pressed } => {
                let Some(code) = button_to_evdev(button) else {
                    return Vec::new();
                };
                let device = if pressed {
                    let Some(device) = self.default_device(explicit) else {
                        return Vec::new();
                    };
                    self.pressed_buttons.insert(button, device);
                    Some(device)
                } else {
                    self.pressed_buttons
                        .remove(&button)
                        .or_else(|| self.default_device(explicit))
                };
                let Some(device) = device else {
                    return Vec::new();
                };
                vec![RoutedEvent {
                    target: OutputTarget::Mouse(device),
                    event: InputEvent::new(EventType::KEY.0, code.0, i32::from(pressed)),
                }]
            }
            OutputEvent::Key { key, pressed } => {
                let origin = self.default_device(explicit);
                if pressed {
                    if let Some(device) = origin {
                        self.pressed_keys.insert(key, device);
                    }
                } else {
                    self.pressed_keys.remove(&key);
                }
                vec![RoutedEvent {
                    target: OutputTarget::Keyboard,
                    event: InputEvent::new(
                        EventType::KEY.0,
                        key_to_evdev(key).0,
                        i32::from(pressed),
                    ),
                }]
            }
            OutputEvent::Wheel { axis, delta } => {
                if delta == 0 {
                    return Vec::new();
                }
                let Some(device) = self.default_device(explicit) else {
                    return Vec::new();
                };
                let acc = self.wheel_out.entry(device).or_default();
                let notches = acc.push(axis, delta);
                let mut routed = vec![RoutedEvent {
                    target: OutputTarget::Mouse(device),
                    event: InputEvent::new(EventType::RELATIVE.0, hi_res_rel(axis).0, delta),
                }];
                if notches != 0 {
                    routed.push(RoutedEvent {
                        target: OutputTarget::Mouse(device),
                        event: InputEvent::new(EventType::RELATIVE.0, low_res_rel(axis).0, notches),
                    });
                }
                routed
            }
            OutputEvent::Spawn { .. } => Vec::new(),
        }
    }
}

fn is_transition_sensitive(event: &InputEvent) -> bool {
    event.event_type() == EventType::KEY
        || (event.event_type() == EventType::RELATIVE
            && wheel_axis_from_rel(event.code()).is_some())
}

fn same_transition(a: &InputEvent, b: &InputEvent) -> bool {
    a.event_type() == b.event_type() && a.code() == b.code()
}

/// Collects events into ordered SYN frames. Switching output target flushes the
/// current frame; a second transition of the same code in one frame also flushes
/// first so the other side sees both transitions.
#[derive(Debug, Default)]
pub struct OutputFramer {
    target: Option<OutputTarget>,
    frame: Vec<InputEvent>,
}

impl OutputFramer {
    pub fn new() -> Self {
        Self::default()
    }

    /// Add an event; returns any frames that had to be closed first.
    pub fn push(
        &mut self,
        target: OutputTarget,
        event: InputEvent,
    ) -> Vec<(OutputTarget, Vec<InputEvent>)> {
        let mut flushed = Vec::new();
        if let Some(current) = self.target {
            let conflict = is_transition_sensitive(&event)
                && self
                    .frame
                    .iter()
                    .any(|existing| same_transition(existing, &event));
            if (current != target || conflict)
                && let Some(closed) = self.take_frame()
            {
                flushed.push(closed);
            }
        }
        if self.target.is_none() {
            self.target = Some(target);
        }
        self.frame.push(event);
        flushed
    }

    /// Close the currently open frame, if any.
    pub fn flush(&mut self) -> Vec<(OutputTarget, Vec<InputEvent>)> {
        self.take_frame().into_iter().collect()
    }

    fn take_frame(&mut self) -> Option<(OutputTarget, Vec<InputEvent>)> {
        if self.frame.is_empty() {
            self.target = None;
            return None;
        }
        let target = self.target.take()?;
        Some((target, std::mem::take(&mut self.frame)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mousecraft_core::WheelAxis;

    #[test]
    fn key_click_key_preserves_order_across_devices() {
        let mut router = OutputRouter::new();
        router.set_primary(Some(1));

        let events = [
            OutputEvent::Key {
                key: Key::Ctrl,
                pressed: true,
            },
            OutputEvent::Button {
                button: Button::Left,
                pressed: true,
            },
            OutputEvent::Button {
                button: Button::Left,
                pressed: false,
            },
            OutputEvent::Key {
                key: Key::Ctrl,
                pressed: false,
            },
        ];

        let mut framer = OutputFramer::new();
        let mut frames = Vec::new();
        for output in events {
            for routed in router.route(output, None) {
                frames.extend(framer.push(routed.target, routed.event));
            }
        }
        frames.extend(framer.flush());

        assert_eq!(frames.len(), 4);
        assert_eq!(frames[0].0, OutputTarget::Keyboard);
        assert_eq!(frames[1].0, OutputTarget::Mouse(1));
        assert_eq!(frames[2].0, OutputTarget::Mouse(1));
        assert_eq!(frames[3].0, OutputTarget::Keyboard);
        assert_eq!(frames[0].1.len(), 1);
        assert_eq!(frames[1].1[0].value(), 1);
        assert_eq!(frames[2].1[0].value(), 0);
    }

    #[test]
    fn double_click_produces_four_frames() {
        let mut router = OutputRouter::new();
        router.set_primary(Some(1));
        let mut framer = OutputFramer::new();
        let mut frames = Vec::new();
        for pressed in [true, false, true, false] {
            for routed in router.route(
                OutputEvent::Button {
                    button: Button::Left,
                    pressed,
                },
                None,
            ) {
                frames.extend(framer.push(routed.target, routed.event));
            }
        }
        frames.extend(framer.flush());

        assert_eq!(frames.len(), 4);
        for (index, (target, events)) in frames.iter().enumerate() {
            assert_eq!(*target, OutputTarget::Mouse(1));
            assert_eq!(events.len(), 1);
            assert_eq!(events[0].value(), if index % 2 == 0 { 1 } else { 0 });
        }
    }

    #[test]
    fn button_release_returns_to_device_that_pressed_it() {
        let mut router = OutputRouter::new();
        router.set_primary(Some(1));

        let press = router.route(
            OutputEvent::Button {
                button: Button::Middle,
                pressed: true,
            },
            Some(2),
        );
        assert_eq!(press[0].target, OutputTarget::Mouse(2));

        let release = router.route(
            OutputEvent::Button {
                button: Button::Middle,
                pressed: false,
            },
            None,
        );
        assert_eq!(release[0].target, OutputTarget::Mouse(2));
        assert_eq!(release[0].event.value(), 0);
    }

    #[test]
    fn background_output_uses_action_origin_then_primary() {
        let mut router = OutputRouter::new();
        router.set_primary(Some(1));
        let no_origin = router.route(
            OutputEvent::Button {
                button: Button::Left,
                pressed: true,
            },
            None,
        );
        assert_eq!(no_origin[0].target, OutputTarget::Mouse(1));
        let release = router.route(
            OutputEvent::Button {
                button: Button::Left,
                pressed: false,
            },
            None,
        );
        assert_eq!(release[0].target, OutputTarget::Mouse(1));

        router.note_action(2);
        let wheel = router.route(
            OutputEvent::Wheel {
                axis: WheelAxis::Vertical,
                delta: 120,
            },
            None,
        );
        assert_eq!(wheel.len(), 2);
        assert!(wheel.iter().all(|r| r.target == OutputTarget::Mouse(2)));
        assert_eq!(
            wheel[0].event.code(),
            evdev::RelativeAxisCode::REL_WHEEL_HI_RES.0
        );
        assert_eq!(wheel[0].event.value(), 120);
        assert_eq!(wheel[1].event.code(), evdev::RelativeAxisCode::REL_WHEEL.0);
        assert_eq!(wheel[1].event.value(), 1);

        let big = router.route(
            OutputEvent::Wheel {
                axis: WheelAxis::Vertical,
                delta: 120,
            },
            None,
        );
        assert_eq!(big.len(), 2);
    }

    #[test]
    fn wheel_output_clamps_large_delta_to_one_event() {
        let mut router = OutputRouter::new();
        router.set_primary(Some(1));
        let routed = router.route(
            OutputEvent::Wheel {
                axis: WheelAxis::Horizontal,
                delta: 120 * 100,
            },
            None,
        );
        assert_eq!(routed.len(), 2);
        assert_eq!(
            routed[1].event.code(),
            evdev::RelativeAxisCode::REL_HWHEEL.0
        );
        assert_eq!(routed[1].event.value(), 32);
    }
}
