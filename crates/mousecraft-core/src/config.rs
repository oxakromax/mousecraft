//! User configuration, stored as TOML at [`default_path`].
//!
//! ```toml
//! version = 1
//!
//! [[profiles]]                 # profiles[0] is the Default profile: no `matches`
//! name = "Default"
//!
//! [[profiles.layers]]
//! name = "Layer 1"
//! [profiles.layers.bindings]
//! back = { type = "scroll", direction = "down" }
//! forward = { type = "scroll", direction = "up", speed = 20.0, max_speed = 80.0 }
//!
//! [[profiles]]
//! name = "Firefox"
//! matches = [{ process = "firefox" }]
//!
//! [[profiles.layers]]
//! name = "Layer 1"
//! [profiles.layers.bindings]
//! middle = { type = "keys", keys = ["ctrl", "w"] }
//! extra1 = { type = "layer_hold", layer = 2 }
//! ```
//!
//! Every field except `type` has a default, so hand-written files stay short.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::input::{AppInfo, Button, Key};

pub const CONFIG_VERSION: u32 = 1;
/// Layers are numbered 1..=MAX_LAYERS in the file and the UI.
pub const MAX_LAYERS: usize = 10;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Config {
    #[serde(default = "default_version")]
    pub version: u32,
    /// `profiles[0]` is the Default profile; it must have no `matches`.
    /// The others are tried in order against the focused app; the first match wins.
    pub profiles: Vec<Profile>,
    #[serde(default)]
    pub devices: DeviceFilter,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Profile {
    pub name: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// The profile applies when ANY entry matches the focused app.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub matches: Vec<AppMatch>,
    /// When a button has no binding in this profile (in the active layer nor in
    /// layer 1), fall back to the Default profile's binding for that layer.
    #[serde(default = "default_true")]
    pub inherit_default: bool,
    /// At least one layer. Layer 1 is `layers[0]`.
    pub layers: Vec<Layer>,
}

/// All `Some` fields must match (case-insensitive). An entry with every field `None`
/// matches nothing.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct AppMatch {
    /// Exact executable name, e.g. `"firefox"`. On Windows a trailing `.exe` is
    /// ignored on both sides.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub process: Option<String>,
    /// Exact window class / app id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub class: Option<String>,
    /// Substring of the window title.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title_contains: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct Layer {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub bindings: BTreeMap<Button, Action>,
}

/// What a bound button does. Serialized with a `type` tag.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Action {
    /// Behave as if unbound: the original event passes through. Lets an app profile
    /// or a layer undo a binding inherited from the Default profile / layer 1.
    Default,
    /// Swallow the event.
    Disabled,
    /// Act as another mouse button (pressed while the source is held).
    Button { button: Button },
    /// A full double click of `button` on press.
    DoubleClick { button: Button },
    /// Press the keys in order and release them in reverse order.
    Keys {
        keys: Vec<Key>,
        #[serde(default)]
        mode: KeyMode,
    },
    /// Scroll while held (smooth or in steps).
    Scroll {
        direction: ScrollDirection,
        #[serde(default)]
        mode: ScrollMode,
        /// Smooth: starting speed in notches per second.
        #[serde(default = "d_speed")]
        speed: f64,
        /// Smooth: top speed in notches per second.
        #[serde(default = "d_max_speed")]
        max_speed: f64,
        /// Smooth: speed gained per second held, in notches/s². 0 = constant speed.
        #[serde(default = "d_acceleration")]
        acceleration: f64,
        /// Smooth: after release, speed decays exponentially with this time constant.
        /// 0 = stop immediately.
        #[serde(default)]
        inertia_ms: u32,
        /// Smooth: events per second. Match or exceed the monitor refresh rate.
        #[serde(default = "d_rate_hz")]
        rate_hz: u32,
        /// Steps: notches sent on press.
        #[serde(default = "d_steps")]
        steps: u32,
        /// Steps: while held, send `steps` again every `repeat_ms` after an initial
        /// delay of `repeat_ms * 2`. 0 = no repeat.
        #[serde(default)]
        repeat_ms: u32,
    },
    /// While held, layer `layer` (1-based) is active.
    LayerHold { layer: usize },
    /// Switch to `layer` on press; press again to go back to layer 1.
    LayerToggle { layer: usize },
    /// Cycle to the next layer of the active profile on press (wraps to 1).
    LayerNext,
    /// Start a program on press.
    Run { argv: Vec<String> },
    /// Run steps in order on press.
    Sequence { steps: Vec<SequenceStep> },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KeyMode {
    /// Press and release on button press.
    #[default]
    Tap,
    /// Keys stay down while the button is held.
    Hold,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScrollDirection {
    Up,
    Down,
    Left,
    Right,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScrollMode {
    #[default]
    Smooth,
    Steps,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SequenceStep {
    /// Tap a chord (press in order, release in reverse).
    Keys {
        keys: Vec<Key>,
    },
    KeyDown {
        key: Key,
    },
    KeyUp {
        key: Key,
    },
    Click {
        button: Button,
    },
    Delay {
        ms: u32,
    },
}

/// Which physical devices the backend takes over. Ignored on Windows, where the
/// low-level hook sees every mouse.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct DeviceFilter {
    /// Case-insensitive substrings of the device name. Empty = every pointer device
    /// that has at least one button bound somewhere in the config.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub include: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub exclude: Vec<String>,
}

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("cannot read or write {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("invalid TOML in {path}: {source}")]
    Parse {
        path: PathBuf,
        #[source]
        source: Box<toml::de::Error>,
    },
    #[error("cannot serialize config: {0}")]
    Serialize(#[from] toml::ser::Error),
    /// A semantic problem. `at` points to the place, e.g. `profiles[1].layers[0].bindings.back`.
    #[error("{at}: {message}")]
    Invalid { at: String, message: String },
}

fn default_version() -> u32 {
    CONFIG_VERSION
}
fn default_true() -> bool {
    true
}
fn d_speed() -> f64 {
    30.0
}
fn d_max_speed() -> f64 {
    90.0
}
fn d_acceleration() -> f64 {
    60.0
}
fn d_rate_hz() -> u32 {
    240
}
fn d_steps() -> u32 {
    3
}

impl Default for Config {
    /// One Default profile with one empty layer.
    fn default() -> Self {
        Config {
            version: CONFIG_VERSION,
            profiles: vec![Profile {
                name: "Default".into(),
                enabled: true,
                matches: vec![],
                inherit_default: true,
                layers: vec![Layer {
                    name: "Layer 1".into(),
                    bindings: BTreeMap::new(),
                }],
            }],
            devices: DeviceFilter::default(),
        }
    }
}

impl Config {
    /// Parse and validate a TOML string.
    pub fn from_toml(text: &str) -> Result<Self, ConfigError> {
        let _ = text;
        todo!(
            "parse with toml::from_str, map errors to ConfigError::Parse with path \"<string>\", then validate()"
        )
    }

    pub fn to_toml(&self) -> Result<String, ConfigError> {
        todo!("toml::to_string_pretty")
    }

    /// Read, parse and validate. A missing file is an `Io` error with
    /// `ErrorKind::NotFound`; callers decide whether to fall back to `Config::default()`.
    pub fn load(path: &Path) -> Result<Self, ConfigError> {
        let _ = path;
        todo!()
    }

    /// Validate, then write atomically (temp file in the same directory + rename),
    /// creating parent directories.
    pub fn save(&self, path: &Path) -> Result<(), ConfigError> {
        let _ = path;
        todo!()
    }

    /// Semantic checks. Rules:
    /// - `version == CONFIG_VERSION`; at least one profile; `profiles[0].matches` empty;
    ///   every other profile has at least one match entry with a `Some` field.
    /// - Profile names non-empty and unique (case-insensitive).
    /// - Each profile has 1..=MAX_LAYERS layers.
    /// - Layer numbers in `LayerHold`/`LayerToggle` are 1..=that profile's layer count.
    /// - `Button`/`DoubleClick` targets are not wheel buttons.
    /// - `Keys` and `Sequence::Keys` non-empty; `Run.argv` non-empty with non-empty argv[0].
    /// - Scroll: speed > 0, max_speed >= speed, acceleration >= 0, all finite;
    ///   rate_hz in 30..=1000; steps in 1..=100; repeat_ms 0 or >= 10.
    /// - Sequence: at most 64 steps, total delay <= 10_000 ms.
    pub fn validate(&self) -> Result<(), ConfigError> {
        todo!()
    }

    /// Index into `profiles` of the profile for `app`: the first enabled profile
    /// (index >= 1) with a matching entry, else 0.
    pub fn profile_for(&self, app: &AppInfo) -> usize {
        let _ = app;
        todo!()
    }
}

impl AppMatch {
    pub fn matches(&self, app: &AppInfo) -> bool {
        let _ = app;
        todo!(
            "see type docs: all Some fields must match, case-insensitive; all None matches nothing"
        )
    }
}

/// `$XDG_CONFIG_HOME/mousecraft/config.toml` on Linux,
/// `%APPDATA%\mousecraft\config.toml` on Windows.
pub fn default_path() -> PathBuf {
    dirs::config_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("mousecraft")
        .join("config.toml")
}
