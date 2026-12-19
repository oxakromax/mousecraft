//! Ready-made actions, offered next to the action menu. Each one fills the
//! normal action, which can then be edited like any other.

use mousecraft_core::config::{Action, KeyMode, Playback, SequenceStep};
use mousecraft_core::{Button, Key};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Preset {
    Copy,
    Paste,
    Cut,
    Undo,
    Redo,
    NewTab,
    CloseTab,
    ReopenTab,
    NextTab,
    PreviousTab,
    BrowserBack,
    BrowserForward,
    Refresh,
    Screenshot,
    PlayPause,
    NextTrack,
    PreviousTrack,
    VolumeUp,
    VolumeDown,
    Mute,
    Autoclicker,
}

impl Preset {
    pub const ALL: [Preset; 21] = [
        Preset::Copy,
        Preset::Paste,
        Preset::Cut,
        Preset::Undo,
        Preset::Redo,
        Preset::NewTab,
        Preset::CloseTab,
        Preset::ReopenTab,
        Preset::NextTab,
        Preset::PreviousTab,
        Preset::BrowserBack,
        Preset::BrowserForward,
        Preset::Refresh,
        Preset::Screenshot,
        Preset::PlayPause,
        Preset::NextTrack,
        Preset::PreviousTrack,
        Preset::VolumeUp,
        Preset::VolumeDown,
        Preset::Mute,
        Preset::Autoclicker,
    ];

    pub fn action(self) -> Action {
        use Key::*;
        let keys: &[Key] = match self {
            Self::Copy => &[Ctrl, C],
            Self::Paste => &[Ctrl, V],
            Self::Cut => &[Ctrl, X],
            Self::Undo => &[Ctrl, Z],
            Self::Redo => &[Ctrl, Shift, Z],
            Self::NewTab => &[Ctrl, T],
            Self::CloseTab => &[Ctrl, W],
            Self::ReopenTab => &[Ctrl, Shift, T],
            Self::NextTab => &[Ctrl, Tab],
            Self::PreviousTab => &[Ctrl, Shift, Tab],
            Self::BrowserBack => &[Key::BrowserBack],
            Self::BrowserForward => &[Key::BrowserForward],
            Self::Refresh => &[F5],
            Self::Screenshot => &[PrintScreen],
            Self::PlayPause => &[MediaPlayPause],
            Self::NextTrack => &[MediaNext],
            Self::PreviousTrack => &[MediaPrevious],
            Self::VolumeUp => &[Key::VolumeUp],
            Self::VolumeDown => &[Key::VolumeDown],
            Self::Mute => &[VolumeMute],
            Self::Autoclicker => {
                return Action::Sequence {
                    steps: vec![SequenceStep::Click {
                        button: Button::Left,
                    }],
                    playback: Playback::Toggle,
                    times: 1,
                    gap_ms: 50,
                };
            }
        };
        Action::Keys {
            keys: keys.to_vec(),
            mode: KeyMode::Tap,
        }
    }
}

#[cfg(test)]
mod tests {
    use mousecraft_core::Config;

    use super::*;

    #[test]
    fn every_preset_is_a_valid_action() {
        for preset in Preset::ALL {
            let mut config = Config::default();
            config.profiles[0].layers[0]
                .bindings
                .insert(Button::Back, preset.action());
            config
                .validate()
                .unwrap_or_else(|e| panic!("{preset:?}: {e}"));
        }
    }
}
