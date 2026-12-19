//! In-memory backend for `--demo`: a sample config with several app profiles,
//! layers and every action type, plus a fake daemon.

use mousecraft_core::config::{
    Action, AppMatch, KeyMode, Playback, ScrollDirection, ScrollMode, SequenceStep,
};
use mousecraft_core::{AppInfo, Button, Config, Key, Layer, Profile};
use mousecraft_ipc::Status;

use super::{Backend, BackendKind, Result};
use crate::model::default_scroll;

pub struct DemoBackend {
    config: Config,
    paused: bool,
}

impl DemoBackend {
    pub fn new() -> Self {
        Self {
            config: sample_config(),
            paused: false,
        }
    }
}

impl Backend for DemoBackend {
    fn kind(&self) -> BackendKind {
        BackendKind::Demo
    }

    fn load(&mut self) -> Result<Config> {
        Ok(self.config.clone())
    }

    fn save(&mut self, config: &Config) -> Result<()> {
        self.config = config.clone();
        Ok(())
    }

    fn status(&mut self) -> Result<Option<Status>> {
        Ok(Some(Status {
            config_error: None,
            daemon_version: env!("CARGO_PKG_VERSION").into(),
            paused: self.paused,
            active_profile: "Firefox".into(),
            active_layer: 1,
            active_app: recent().into_iter().next(),
            grabbed_devices: vec!["Demo Mouse".into()],
            app_detection: true,
            warnings: vec![],
        }))
    }

    fn set_paused(&mut self, paused: bool) -> Result<()> {
        self.paused = paused;
        Ok(())
    }

    fn recent_apps(&mut self) -> Result<Vec<AppInfo>> {
        Ok(recent())
    }

    fn capture_button(&mut self, timeout_ms: u32) -> Result<Option<Button>> {
        std::thread::sleep(std::time::Duration::from_millis(u64::from(
            timeout_ms.min(1200),
        )));
        Ok(Some(Button::Back))
    }
}

fn recent() -> Vec<AppInfo> {
    [
        ("firefox", "firefox", "Mozilla Firefox"),
        ("krita", "org.kde.krita", "Untitled – Krita"),
        ("konsole", "org.kde.konsole", "~ : bash"),
        ("blender", "Blender", "Blender"),
    ]
    .into_iter()
    .map(|(process, class, title)| AppInfo {
        process_name: process.into(),
        window_class: Some(class.into()),
        title: Some(title.into()),
    })
    .collect()
}

fn layer(name: &str, bindings: impl IntoIterator<Item = (Button, Action)>) -> Layer {
    Layer {
        name: name.into(),
        bindings: bindings.into_iter().collect(),
    }
}

fn keys(keys: &[Key], mode: KeyMode) -> Action {
    Action::Keys {
        keys: keys.to_vec(),
        mode,
    }
}

fn app(name: &str, process: &str, layers: Vec<Layer>) -> Profile {
    Profile {
        name: name.into(),
        enabled: true,
        matches: vec![AppMatch {
            process: Some(process.into()),
            ..Default::default()
        }],
        inherit_default: true,
        layers,
    }
}

/// Copy, switch windows and paste, repeated while the button is held.
fn sample_macro() -> Action {
    let keys = |keys: &[Key]| SequenceStep::Keys {
        keys: keys.to_vec(),
    };
    let delay = |ms| SequenceStep::Delay { ms };
    Action::Sequence {
        steps: vec![
            keys(&[Key::Ctrl, Key::C]),
            delay(120),
            SequenceStep::KeyDown { key: Key::Alt },
            keys(&[Key::Tab]),
            SequenceStep::KeyUp { key: Key::Alt },
            delay(250),
            SequenceStep::Click {
                button: Button::Left,
            },
            keys(&[Key::Ctrl, Key::V]),
            SequenceStep::Wheel {
                direction: ScrollDirection::Down,
                notches: 3,
            },
            SequenceStep::ButtonDown {
                button: Button::Left,
            },
            delay(50),
            SequenceStep::ButtonUp {
                button: Button::Left,
            },
        ],
        playback: Playback::WhileHeld,
        times: 1,
        gap_ms: 200,
    }
}

/// What `--demo` starts with.
pub fn sample_config() -> Config {
    let mut config = Config::default();
    config.profiles[0].layers = vec![
        layer(
            "",
            [
                (Button::Back, default_scroll(ScrollDirection::Down)),
                (Button::Forward, default_scroll(ScrollDirection::Up)),
                (Button::Extra1, Action::LayerHold { layer: 2 }),
                (Button::Extra2, Action::LayerToggle { layer: 3 }),
                (Button::Extra3, Action::LayerNext),
                (Button::Middle, sample_macro()),
                (
                    Button::Key(Key::F13),
                    keys(&[Key::Super, Key::D], KeyMode::Tap),
                ),
            ],
        ),
        layer(
            "Media",
            [
                (Button::WheelUp, keys(&[Key::VolumeUp], KeyMode::Tap)),
                (Button::WheelDown, keys(&[Key::VolumeDown], KeyMode::Tap)),
                (Button::Middle, keys(&[Key::MediaPlayPause], KeyMode::Tap)),
            ],
        ),
        layer(
            "Tools",
            [
                (
                    Button::Back,
                    Action::Run {
                        argv: vec!["konsole".into(), "--new-tab".into()],
                    },
                ),
                (
                    Button::Forward,
                    Action::Sequence {
                        steps: vec![
                            SequenceStep::Keys {
                                keys: vec![Key::Ctrl, Key::C],
                            },
                            SequenceStep::Delay { ms: 120 },
                            SequenceStep::KeyDown { key: Key::Alt },
                            SequenceStep::Keys {
                                keys: vec![Key::Tab],
                            },
                            SequenceStep::KeyUp { key: Key::Alt },
                            SequenceStep::Click {
                                button: Button::Left,
                            },
                        ],
                        playback: Default::default(),
                        times: 1,
                        gap_ms: 0,
                    },
                ),
            ],
        ),
    ];

    config.profiles.push(app(
        "Firefox",
        "firefox",
        vec![layer(
            "",
            [
                (Button::Middle, keys(&[Key::Ctrl, Key::W], KeyMode::Tap)),
                (
                    Button::Back,
                    Action::DoubleClick {
                        button: Button::Left,
                    },
                ),
                (
                    Button::Forward,
                    Action::Scroll {
                        direction: ScrollDirection::Up,
                        mode: ScrollMode::Steps,
                        speed: 30.0,
                        max_speed: 90.0,
                        acceleration: 60.0,
                        inertia_ms: 0,
                        rate_hz: 240,
                        steps: 5,
                        repeat_ms: 80,
                    },
                ),
                (Button::WheelLeft, Action::Disabled),
                (Button::WheelRight, Action::Default),
            ],
        )],
    ));
    config.profiles.push(app(
        "Krita",
        "krita",
        vec![layer(
            "",
            [
                (Button::Back, keys(&[Key::Space], KeyMode::Hold)),
                (
                    Button::Forward,
                    Action::Button {
                        button: Button::Middle,
                    },
                ),
            ],
        )],
    ));
    let mut blender = app("Blender", "blender", vec![layer("", [])]);
    blender.enabled = false;
    config.profiles.push(blender);
    config
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{ActionKind, Editor};

    #[test]
    fn sample_uses_every_action_type_and_is_complete() {
        let editor = Editor::new(sample_config());
        assert!(editor.invalid().is_none());
        for kind in ActionKind::ALL {
            if kind == ActionKind::Unset {
                continue;
            }
            assert!(
                editor.draft.profiles.iter().any(|p| p
                    .layers
                    .iter()
                    .any(|l| l.bindings.values().any(|a| ActionKind::of(Some(a)) == kind))),
                "{kind:?} missing"
            );
        }
    }

    #[test]
    fn save_and_pause_are_remembered() {
        let mut demo = DemoBackend::new();
        demo.save(&Config::default()).unwrap();
        assert_eq!(demo.load().unwrap(), Config::default());
        demo.set_paused(true).unwrap();
        assert!(demo.status().unwrap().unwrap().paused);
    }
}
