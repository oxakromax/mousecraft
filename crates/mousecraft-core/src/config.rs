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
//!
//! [[profiles.layers]]
//! name = "Layer 2"
//! ```
//!
//! Every field except `type` has a default, so hand-written files stay short.
//!
//! A button name is one of [`Button::ALL`] (`back`, `extra4`, `wheel_up`...) or a key
//! trigger, `key_` plus a key name (`key_f13`), for mice whose side buttons send keys.
//!
//! A macro (`type = "sequence"`) is a list of steps (`keys`, `key_down`, `key_up`,
//! `click`, `button_down`, `button_up`, `wheel`, `delay`), at most 512 of them with at
//! most 60000 ms of delay per run. A `keys` chord has at most 16 distinct keys.
//! `playback` is `once` (default; `times` runs it 1 to 1000 times), `while_held` or
//! `toggle`, and `gap_ms` (at most 60000) is the pause between two runs.

use std::collections::{BTreeMap, HashSet};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde::de::value::{Error as ValueError, StrDeserializer};
use serde::{Deserialize, Serialize};

use crate::input::{AppInfo, Button, Key};

pub const CONFIG_VERSION: u32 = 1;
/// Layers are numbered 1..=MAX_LAYERS in the file and the UI.
pub const MAX_LAYERS: usize = 10;

const MAX_SEQUENCE_STEPS: usize = 512;
const MAX_KEYS_PER_CHORD: usize = 16;
const MAX_SEQUENCE_DELAY_MS: u64 = 60_000;
const MAX_SEQUENCE_TIMES: u32 = 1000;
const MAX_GAP_MS: u32 = 60_000;
const MAX_WHEEL_NOTCHES: u32 = 100;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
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
#[serde(deny_unknown_fields)]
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
#[serde(deny_unknown_fields)]
pub struct AppMatch {
    /// Exact executable name, e.g. `"firefox"`, compared case-insensitively
    /// (Unicode). A trailing `.exe` is ignored on both sides on every platform
    /// (also useful for Wine).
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
#[serde(deny_unknown_fields)]
pub struct Layer {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub bindings: BTreeMap<Button, Action>,
}

/// What a bound button does. Serialized with a `type` tag.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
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
    /// A macro: run steps in order, once or in a loop.
    Sequence {
        steps: Vec<SequenceStep>,
        #[serde(default, skip_serializing_if = "Playback::is_once")]
        playback: Playback,
        /// `Once` only: how many times the steps run per press.
        #[serde(default = "d_times", skip_serializing_if = "is_one")]
        times: u32,
        /// Pause between two runs.
        #[serde(default, skip_serializing_if = "is_zero")]
        gap_ms: u32,
    },
}

/// How a macro ([`Action::Sequence`]) repeats.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Playback {
    /// A press runs the steps `times` times.
    #[default]
    Once,
    /// The steps repeat while the button is down; releasing it stops at once.
    WhileHeld,
    /// A press starts the loop, the next press of the same button stops it.
    Toggle,
}

impl Playback {
    fn is_once(&self) -> bool {
        *self == Playback::Once
    }
}

fn d_times() -> u32 {
    1
}
fn is_one(value: &u32) -> bool {
    *value == 1
}
fn is_zero(value: &u32) -> bool {
    *value == 0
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
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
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
    /// Press a mouse button. Released at the end of the run if still down.
    ButtonDown {
        button: Button,
    },
    /// Release a button this run pressed with `ButtonDown`; otherwise ignored.
    ButtonUp {
        button: Button,
    },
    /// Scroll `notches` (1..=100) at once.
    Wheel {
        direction: ScrollDirection,
        notches: u32,
    },
    Delay {
        ms: u32,
    },
}

/// Rewrite recorded steps in their shortest form, for the macro recorder:
///
/// - `KeyDown`s immediately followed by the `KeyUp`s of exactly those keys, in any
///   order, become one `Keys` chord (a single down/up pair is a chord of one);
/// - `ButtonDown b` immediately followed by `ButtonUp b` becomes `Click b`;
/// - adjacent `Delay`s are added up.
///
/// A press whose release is separated from it by a delay or another event is left
/// as it is. The only observable change is the release order inside a chord.
pub fn simplify_steps(steps: Vec<SequenceStep>) -> Vec<SequenceStep> {
    let mut out: Vec<SequenceStep> = Vec::with_capacity(steps.len());
    let mut i = 0;
    while i < steps.len() {
        if let Some((keys, used)) = leading_chord(&steps[i..]) {
            out.push(SequenceStep::Keys { keys });
            i += used;
            continue;
        }
        match (&steps[i], steps.get(i + 1)) {
            (SequenceStep::ButtonDown { button }, Some(SequenceStep::ButtonUp { button: up }))
                if button == up =>
            {
                out.push(SequenceStep::Click { button: *button });
                i += 2;
                continue;
            }
            (SequenceStep::Delay { ms }, _) => match out.last_mut() {
                Some(SequenceStep::Delay { ms: total }) => *total = total.saturating_add(*ms),
                _ => out.push(steps[i].clone()),
            },
            _ => out.push(steps[i].clone()),
        }
        i += 1;
    }
    out
}

/// The chord `steps` starts with: its keys in press order and the steps it spans.
fn leading_chord(steps: &[SequenceStep]) -> Option<(Vec<Key>, usize)> {
    let mut keys = Vec::new();
    for step in steps {
        match step {
            SequenceStep::KeyDown { key } if !keys.contains(key) => keys.push(*key),
            SequenceStep::KeyDown { .. } => return None,
            _ => break,
        }
    }
    if keys.is_empty() {
        return None;
    }
    let ups = steps.get(keys.len()..2 * keys.len())?;
    let all_released = keys.iter().all(|key| {
        ups.iter()
            .any(|step| matches!(step, SequenceStep::KeyUp { key: up } if up == key))
    });
    all_released.then(|| {
        let used = 2 * keys.len();
        (keys, used)
    })
}

/// Which physical devices the backend takes over. Ignored on Windows, where the
/// low-level hook sees every mouse.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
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

fn parse_config(text: &str, path: &Path) -> Result<Config, ConfigError> {
    let value: toml::Value = toml::from_str(text).map_err(|source| ConfigError::Parse {
        path: path.to_path_buf(),
        source: Box::new(source),
    })?;
    check_unknown_fields(&value)?;
    let config: Config = toml::from_str(text).map_err(|source| ConfigError::Parse {
        path: path.to_path_buf(),
        source: Box::new(source),
    })?;
    config.validate()?;
    Ok(config)
}

fn resolve_save_target(path: &Path) -> Result<PathBuf, ConfigError> {
    let original = path.to_path_buf();
    let mut current = path.to_path_buf();
    for _ in 0..40 {
        match std::fs::symlink_metadata(&current) {
            Ok(meta) if meta.file_type().is_symlink() => {
                let target = std::fs::read_link(&current).map_err(|source| ConfigError::Io {
                    path: original.clone(),
                    source,
                })?;
                current = if target.is_absolute() {
                    target
                } else {
                    let parent = current
                        .parent()
                        .filter(|p| !p.as_os_str().is_empty())
                        .unwrap_or_else(|| Path::new("."));
                    parent.join(target)
                };
            }
            Ok(_) => return Ok(current),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(current),
            Err(source) => {
                return Err(ConfigError::Io {
                    path: original,
                    source,
                });
            }
        }
    }
    Err(ConfigError::Io {
        path: original,
        source: std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "too many levels of symbolic links",
        ),
    })
}

fn unknown_field(path: &str, field: &str) -> ConfigError {
    let at = if path.is_empty() {
        field.to_string()
    } else {
        format!("{path}.{field}")
    };
    invalid(at, format!("unknown field `{field}`"))
}

fn check_allowed(table: &toml::Table, path: &str, allowed: &[&str]) -> Result<(), ConfigError> {
    for key in table.keys() {
        if !allowed.contains(&key.as_str()) {
            return Err(unknown_field(path, key));
        }
    }
    Ok(())
}

fn check_unknown_fields(value: &toml::Value) -> Result<(), ConfigError> {
    let Some(root) = value.as_table() else {
        return Ok(());
    };
    check_allowed(root, "", &["version", "profiles", "devices"])?;
    if let Some(profiles) = root.get("profiles").and_then(|v| v.as_array()) {
        for (i, profile) in profiles.iter().enumerate() {
            walk_profile(profile, &format!("profiles[{i}]"))?;
        }
    }
    if let Some(devices) = root.get("devices").and_then(|v| v.as_table()) {
        check_allowed(devices, "devices", &["include", "exclude"])?;
    }
    Ok(())
}

fn walk_profile(value: &toml::Value, path: &str) -> Result<(), ConfigError> {
    let Some(table) = value.as_table() else {
        return Ok(());
    };
    check_allowed(
        table,
        path,
        &["name", "enabled", "matches", "inherit_default", "layers"],
    )?;
    if let Some(matches) = table.get("matches").and_then(|v| v.as_array()) {
        for (i, entry) in matches.iter().enumerate() {
            let entry_path = format!("{path}.matches[{i}]");
            if let Some(entry_table) = entry.as_table() {
                check_allowed(
                    entry_table,
                    &entry_path,
                    &["process", "class", "title_contains"],
                )?;
            }
        }
    }
    if let Some(layers) = table.get("layers").and_then(|v| v.as_array()) {
        for (i, layer) in layers.iter().enumerate() {
            walk_layer(layer, &format!("{path}.layers[{i}]"))?;
        }
    }
    Ok(())
}

fn walk_layer(value: &toml::Value, path: &str) -> Result<(), ConfigError> {
    let Some(table) = value.as_table() else {
        return Ok(());
    };
    check_allowed(table, path, &["name", "bindings"])?;
    if let Some(bindings) = table.get("bindings").and_then(|v| v.as_table()) {
        let bindings_path = format!("{path}.bindings");
        for (button, action) in bindings {
            if let Err(error) =
                Button::deserialize(StrDeserializer::<ValueError>::new(button.as_str()))
            {
                return Err(invalid(
                    format!("{bindings_path}.{button}"),
                    format!("unknown field `{button}`: {error}"),
                ));
            }
            walk_action(action, &format!("{bindings_path}.{button}"))?;
        }
    }
    Ok(())
}

fn walk_action(value: &toml::Value, path: &str) -> Result<(), ConfigError> {
    let Some(table) = value.as_table() else {
        return Ok(());
    };
    let Some(kind) = table.get("type").and_then(|v| v.as_str()) else {
        return Ok(());
    };
    let allowed: &[&str] = match kind {
        "default" | "disabled" | "layer_next" => &["type"],
        "button" | "double_click" => &["type", "button"],
        "keys" => &["type", "keys", "mode"],
        "scroll" => &[
            "type",
            "direction",
            "mode",
            "speed",
            "max_speed",
            "acceleration",
            "inertia_ms",
            "rate_hz",
            "steps",
            "repeat_ms",
        ],
        "layer_hold" | "layer_toggle" => &["type", "layer"],
        "run" => &["type", "argv"],
        "sequence" => &["type", "steps", "playback", "times", "gap_ms"],
        _ => return Ok(()),
    };
    check_allowed(table, path, allowed)?;
    if kind == "sequence"
        && let Some(steps) = table.get("steps").and_then(|v| v.as_array())
    {
        for (i, step) in steps.iter().enumerate() {
            walk_sequence_step(step, &format!("{path}.steps[{i}]"))?;
        }
    }
    Ok(())
}

fn walk_sequence_step(value: &toml::Value, path: &str) -> Result<(), ConfigError> {
    let Some(table) = value.as_table() else {
        return Ok(());
    };
    let Some(kind) = table.get("type").and_then(|v| v.as_str()) else {
        return Ok(());
    };
    let allowed: &[&str] = match kind {
        "keys" => &["type", "keys"],
        "key_down" | "key_up" => &["type", "key"],
        "click" | "button_down" | "button_up" => &["type", "button"],
        "wheel" => &["type", "direction", "notches"],
        "delay" => &["type", "ms"],
        _ => return Ok(()),
    };
    check_allowed(table, path, allowed)
}

impl Config {
    /// Parse and validate a TOML string.
    pub fn from_toml(text: &str) -> Result<Self, ConfigError> {
        parse_config(text, Path::new("<string>"))
    }

    pub fn to_toml(&self) -> Result<String, ConfigError> {
        Ok(toml::to_string_pretty(self)?)
    }

    /// Read, parse and validate. A missing file is an `Io` error with
    /// `ErrorKind::NotFound`; callers decide whether to fall back to `Config::default()`.
    pub fn load(path: &Path) -> Result<Self, ConfigError> {
        let text = std::fs::read_to_string(path).map_err(|source| ConfigError::Io {
            path: path.to_path_buf(),
            source,
        })?;
        parse_config(&text, path)
    }

    /// Validate, then write atomically (temp file in the same directory + rename),
    /// creating parent directories. A symlinked path is resolved and the link's
    /// target is replaced, keeping the symlink intact. Existing permissions are
    /// preserved on Unix.
    pub fn save(&self, path: &Path) -> Result<(), ConfigError> {
        self.validate()?;
        let text = self.to_toml()?;
        let target = resolve_save_target(path)?;
        let parent = target
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        std::fs::create_dir_all(parent).map_err(|source| ConfigError::Io {
            path: path.to_path_buf(),
            source,
        })?;

        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let file_name = target
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "config.toml".to_string());
        let tmp_path = parent.join(format!(".{file_name}.{}.{}.tmp", std::process::id(), n));

        let write_result = (|| -> std::io::Result<()> {
            let mut file = std::fs::File::create(&tmp_path)?;
            #[cfg(unix)]
            {
                match std::fs::metadata(&target) {
                    Ok(meta) => file.set_permissions(meta.permissions())?,
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                    Err(error) => return Err(error),
                }
            }
            file.write_all(text.as_bytes())?;
            file.sync_all()?;
            Ok(())
        })();
        if let Err(source) = write_result {
            let _ = std::fs::remove_file(&tmp_path);
            return Err(ConfigError::Io {
                path: path.to_path_buf(),
                source,
            });
        }

        if let Err(source) = std::fs::rename(&tmp_path, &target) {
            let _ = std::fs::remove_file(&tmp_path);
            return Err(ConfigError::Io {
                path: path.to_path_buf(),
                source,
            });
        }
        #[cfg(unix)]
        {
            // The rename has already committed the new file. A directory fsync
            // failure (e.g. a read-only/unreadable parent or a FUSE mount that
            // rejects fsync on directories) must not turn a successful save into
            // an error, so report it only as a warning.
            if let Err(error) = std::fs::File::open(parent).and_then(|dir| dir.sync_all()) {
                log::warn!(
                    "mousecraft: could not fsync config directory {}: {error}",
                    parent.display()
                );
            }
        }
        Ok(())
    }

    /// Semantic checks. Rules:
    /// - `version == CONFIG_VERSION`; at least one profile; `profiles[0].matches` empty;
    ///   `profiles[0].enabled` true; every other profile has at least one match entry
    ///   with a non-empty, non-whitespace `Some` field.
    /// - Profile names non-empty and unique (case-insensitive).
    /// - Each profile has 1..=MAX_LAYERS layers.
    /// - Layer numbers in `LayerHold`/`LayerToggle` are 1..=that profile's layer count.
    /// - `Button`/`DoubleClick` targets and `Click`/`ButtonDown`/`ButtonUp` steps are
    ///   neither wheel directions nor key triggers.
    /// - `Keys` and `Sequence::Keys` non-empty, at most 16 keys and no duplicates;
    ///   `Run.argv` non-empty with non-empty argv[0].
    /// - Scroll: 0 < speed <= max_speed <= 1000, 0 <= acceleration <= 10_000, all
    ///   finite; inertia_ms <= 5000; rate_hz in 30..=1000; steps in 1..=100;
    ///   repeat_ms 0 or >= 10.
    /// - Sequence: at most 512 steps, total delay of one run <= 60_000 ms, `times` in
    ///   1..=1000, `gap_ms` <= 60_000, `Wheel` notches in 1..=100.
    pub fn validate(&self) -> Result<(), ConfigError> {
        if self.version != CONFIG_VERSION {
            return Err(invalid(
                "version".to_string(),
                format!(
                    "unsupported config version {} (expected {CONFIG_VERSION})",
                    self.version
                ),
            ));
        }
        if self.profiles.is_empty() {
            return Err(invalid(
                "profiles".to_string(),
                "at least one profile is required",
            ));
        }

        let mut seen_names = HashSet::new();
        for (pi, profile) in self.profiles.iter().enumerate() {
            let profile_at = format!("profiles[{pi}]");

            if pi == 0 && !profile.enabled {
                return Err(invalid(
                    format!("{profile_at}.enabled"),
                    "the Default profile must be enabled",
                ));
            }
            if profile.name.is_empty() {
                return Err(invalid(
                    format!("{profile_at}.name"),
                    "profile name must not be empty",
                ));
            }
            if !seen_names.insert(profile.name.to_lowercase()) {
                return Err(invalid(
                    format!("{profile_at}.name"),
                    format!("duplicate profile name {:?}", profile.name),
                ));
            }

            if pi == 0 {
                if !profile.matches.is_empty() {
                    return Err(invalid(
                        format!("{profile_at}.matches"),
                        "the Default profile must not have matches",
                    ));
                }
            } else {
                for (mi, m) in profile.matches.iter().enumerate() {
                    for (field, value) in [
                        ("process", &m.process),
                        ("class", &m.class),
                        ("title_contains", &m.title_contains),
                    ] {
                        if let Some(text) = value
                            && text.trim().is_empty()
                        {
                            return Err(invalid(
                                format!("{profile_at}.matches[{mi}].{field}"),
                                format!(
                                    "match field `{field}` must not be empty or whitespace-only"
                                ),
                            ));
                        }
                    }
                }
                let any_match = profile.matches.iter().any(|m| {
                    m.process.is_some() || m.class.is_some() || m.title_contains.is_some()
                });
                if !any_match {
                    return Err(invalid(
                        format!("{profile_at}.matches"),
                        "a non-default profile needs at least one match entry with a field",
                    ));
                }
            }

            if profile.layers.is_empty() || profile.layers.len() > MAX_LAYERS {
                return Err(invalid(
                    format!("{profile_at}.layers"),
                    format!(
                        "a profile must have between 1 and {MAX_LAYERS} layers, found {}",
                        profile.layers.len()
                    ),
                ));
            }

            let layer_count = profile.layers.len();
            for (li, layer) in profile.layers.iter().enumerate() {
                for (button, action) in &layer.bindings {
                    let at = format!("{profile_at}.layers[{li}].bindings.{}", button.name());
                    validate_action(action, &at, layer_count)?;
                }
            }
        }
        Ok(())
    }

    /// Index into `profiles` of the profile for `app`: the first enabled profile
    /// (index >= 1) with a matching entry, else 0.
    pub fn profile_for(&self, app: &AppInfo) -> usize {
        self.profiles
            .iter()
            .enumerate()
            .skip(1)
            .find(|(_, profile)| profile.enabled && profile.matches.iter().any(|m| m.matches(app)))
            .map(|(i, _)| i)
            .unwrap_or(0)
    }
}

fn invalid(at: impl Into<String>, message: impl Into<String>) -> ConfigError {
    ConfigError::Invalid {
        at: at.into(),
        message: message.into(),
    }
}

fn validate_action(action: &Action, at: &str, layer_count: usize) -> Result<(), ConfigError> {
    match action {
        Action::Default | Action::Disabled => {}
        Action::Button { button } | Action::DoubleClick { button } => {
            if !is_output_button(*button) {
                return Err(invalid(
                    at,
                    "Button/DoubleClick targets must be mouse buttons, not wheel directions or key triggers",
                ));
            }
        }
        Action::Keys { keys, .. } => validate_keys(keys, at, "Keys")?,
        Action::Scroll {
            mode: _,
            speed,
            max_speed,
            acceleration,
            inertia_ms,
            rate_hz,
            steps,
            repeat_ms,
            ..
        } => {
            if !speed.is_finite() || *speed <= 0.0 {
                return Err(invalid(
                    at,
                    "Scroll speed must be finite and greater than 0",
                ));
            }
            if !max_speed.is_finite() || *max_speed < *speed || *max_speed > 1000.0 {
                return Err(invalid(
                    at,
                    "Scroll max_speed must be finite, >= speed and <= 1000",
                ));
            }
            if !acceleration.is_finite() || *acceleration < 0.0 || *acceleration > 10_000.0 {
                return Err(invalid(
                    at,
                    "Scroll acceleration must be finite and in 0..=10000",
                ));
            }
            if *inertia_ms > 5000 {
                return Err(invalid(at, "Scroll inertia_ms must be <= 5000"));
            }
            if !(30..=1000).contains(rate_hz) {
                return Err(invalid(at, "Scroll rate_hz must be in 30..=1000"));
            }
            if !(1..=100).contains(steps) {
                return Err(invalid(at, "Scroll steps must be in 1..=100"));
            }
            if *repeat_ms != 0 && *repeat_ms < 10 {
                return Err(invalid(at, "Scroll repeat_ms must be 0 or at least 10"));
            }
        }
        Action::LayerHold { layer } | Action::LayerToggle { layer } => {
            if *layer == 0 || *layer > layer_count {
                return Err(invalid(
                    at,
                    format!("layer {layer} does not exist (profile has {layer_count} layers)"),
                ));
            }
        }
        Action::LayerNext => {}
        Action::Run { argv } => {
            if argv.is_empty() || argv[0].is_empty() {
                return Err(invalid(
                    at,
                    "Run.argv must not be empty and argv[0] must not be empty",
                ));
            }
        }
        Action::Sequence {
            steps,
            playback: _,
            times,
            gap_ms,
        } => {
            if steps.len() > MAX_SEQUENCE_STEPS {
                return Err(invalid(at, "a Sequence may have at most 512 steps"));
            }
            if !(1..=MAX_SEQUENCE_TIMES).contains(times) {
                return Err(invalid(at, "sequence times must be in 1..=1000"));
            }
            if *gap_ms > MAX_GAP_MS {
                return Err(invalid(at, "sequence gap_ms must be <= 60000"));
            }
            let mut total_delay: u64 = 0;
            for (si, step) in steps.iter().enumerate() {
                let step_at = format!("{at}.steps[{si}]");
                match step {
                    SequenceStep::Keys { keys } => {
                        validate_keys(keys, &step_at, "Sequence::Keys")?;
                    }
                    SequenceStep::Click { button }
                    | SequenceStep::ButtonDown { button }
                    | SequenceStep::ButtonUp { button } => {
                        if !is_output_button(*button) {
                            return Err(invalid(
                                step_at,
                                "Sequence button steps must name mouse buttons, not wheel directions or key triggers",
                            ));
                        }
                    }
                    SequenceStep::Wheel { notches, .. } => {
                        if !(1..=MAX_WHEEL_NOTCHES).contains(notches) {
                            return Err(invalid(
                                step_at,
                                "Sequence::Wheel notches must be in 1..=100",
                            ));
                        }
                    }
                    SequenceStep::Delay { ms } => {
                        total_delay = total_delay.saturating_add(*ms as u64);
                    }
                    SequenceStep::KeyDown { .. } | SequenceStep::KeyUp { .. } => {}
                }
            }
            if total_delay > MAX_SEQUENCE_DELAY_MS {
                return Err(invalid(at, "sequence total delay must not exceed 60000 ms"));
            }
        }
    }
    Ok(())
}

fn validate_keys(keys: &[Key], at: &str, name: &str) -> Result<(), ConfigError> {
    if keys.is_empty() {
        return Err(invalid(at, format!("{name} must not be empty")));
    }
    if keys.len() > MAX_KEYS_PER_CHORD {
        return Err(invalid(
            at,
            format!("{name} must have at most {MAX_KEYS_PER_CHORD} keys"),
        ));
    }
    let mut seen = HashSet::new();
    if let Some(key) = keys.iter().find(|key| !seen.insert(**key)) {
        return Err(invalid(
            at,
            format!("{name} must not contain duplicate key {key:?}"),
        ));
    }
    Ok(())
}

/// Whether an action can press `button`.
fn is_output_button(button: Button) -> bool {
    !button.is_wheel() && !button.is_key()
}

impl AppMatch {
    pub fn matches(&self, app: &AppInfo) -> bool {
        let blank_field = self
            .process
            .as_deref()
            .is_some_and(|text| text.trim().is_empty())
            || self
                .class
                .as_deref()
                .is_some_and(|text| text.trim().is_empty())
            || self
                .title_contains
                .as_deref()
                .is_some_and(|text| text.trim().is_empty());
        if blank_field {
            return false;
        }
        let has_field =
            self.process.is_some() || self.class.is_some() || self.title_contains.is_some();
        if !has_field {
            return false;
        }
        if let Some(process) = &self.process
            && !process_names_eq(process, &app.process_name)
        {
            return false;
        }
        if let Some(class) = &self.class {
            match &app.window_class {
                Some(app_class) if app_class.to_lowercase() == class.to_lowercase() => {}
                _ => return false,
            }
        }
        if let Some(needle) = &self.title_contains {
            match &app.title {
                Some(title) if title.to_lowercase().contains(&needle.to_lowercase()) => {}
                _ => return false,
            }
        }
        true
    }
}

fn strip_exe(name: &str) -> &str {
    if name.len() >= 4 && name.is_char_boundary(name.len() - 4) {
        let tail = &name[name.len() - 4..];
        if tail.eq_ignore_ascii_case(".exe") {
            return &name[..name.len() - 4];
        }
    }
    name
}

fn process_names_eq(a: &str, b: &str) -> bool {
    strip_exe(a).to_lowercase() == strip_exe(b).to_lowercase()
}

/// `$XDG_CONFIG_HOME/mousecraft/config.toml` on Linux,
/// `%APPDATA%\mousecraft\config.toml` on Windows.
pub fn default_path() -> PathBuf {
    dirs::config_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("mousecraft")
        .join("config.toml")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::input::Key;

    const DOC_EXAMPLE: &str = r#"
version = 1

[[profiles]]                 # profiles[0] is the Default profile: no `matches`
name = "Default"

[[profiles.layers]]
name = "Layer 1"
[profiles.layers.bindings]
back = { type = "scroll", direction = "down" }
forward = { type = "scroll", direction = "up", speed = 20.0, max_speed = 80.0 }

[[profiles]]
name = "Firefox"
matches = [{ process = "firefox" }]

[[profiles.layers]]
name = "Layer 1"
[profiles.layers.bindings]
middle = { type = "keys", keys = ["ctrl", "w"] }
extra1 = { type = "layer_hold", layer = 2 }

[[profiles.layers]]
name = "Layer 2"
"#;

    fn app(process: &str, class: Option<&str>, title: Option<&str>) -> AppInfo {
        AppInfo {
            process_name: process.to_string(),
            window_class: class.map(str::to_string),
            title: title.map(str::to_string),
        }
    }

    fn base_config() -> Config {
        Config::default()
    }

    fn set_binding(
        config: &mut Config,
        profile: usize,
        layer: usize,
        button: Button,
        action: Action,
    ) {
        config.profiles[profile].layers[layer]
            .bindings
            .insert(button, action);
    }

    fn assert_invalid_at(config: &Config, expected_at: &str) {
        match config.validate() {
            Err(ConfigError::Invalid { at, .. }) => assert_eq!(at, expected_at),
            other => panic!("expected Invalid at {expected_at}, got {other:?}"),
        }
    }

    fn assert_error_at(error: ConfigError, expected_at: &str) -> String {
        match error {
            ConfigError::Invalid { at, message } => {
                assert_eq!(at, expected_at);
                message
            }
            other => panic!("expected Invalid at {expected_at}, got {other:?}"),
        }
    }

    fn sequence(steps: Vec<SequenceStep>) -> Action {
        Action::Sequence {
            steps,
            playback: Playback::Once,
            times: 1,
            gap_ms: 0,
        }
    }

    /// Written by the release before macros: defaults of the new fields stay out.
    const OLD_CANONICAL: &str = r#"version = 1

[[profiles]]
name = "Default"
enabled = true
inherit_default = true

[[profiles.layers]]
name = "Layer 1"

[profiles.layers.bindings.back]
type = "sequence"

[[profiles.layers.bindings.back.steps]]
type = "keys"
keys = [
    "ctrl",
    "c",
]

[[profiles.layers.bindings.back.steps]]
type = "delay"
ms = 50

[[profiles.layers.bindings.back.steps]]
type = "key_down"
key = "shift"

[[profiles.layers.bindings.back.steps]]
type = "click"
button = "left"

[[profiles.layers.bindings.back.steps]]
type = "key_up"
key = "shift"

[profiles.layers.bindings.forward]
type = "keys"
keys = ["f13"]
mode = "tap"

[profiles.layers.bindings.extra1]
type = "sequence"
steps = []

[devices]
"#;

    #[test]
    fn old_config_roundtrips_byte_for_byte() {
        let config = Config::from_toml(OLD_CANONICAL).unwrap();
        assert_eq!(config.to_toml().unwrap(), OLD_CANONICAL);
    }

    #[test]
    fn macro_fields_parse_roundtrip_and_are_limited() {
        let text = "version = 1\n[[profiles]]\nname = \"Default\"\n[[profiles.layers]]\n\
            [profiles.layers.bindings]\n\
            key_f13 = { type = \"sequence\", playback = \"while_held\", gap_ms = 5, steps = [\
            { type = \"button_down\", button = \"extra4\" }, { type = \"button_up\", button = \"extra4\" },\
            { type = \"wheel\", direction = \"up\", notches = 100 }] }\n\
            key_digit1 = { type = \"sequence\", times = 1000, steps = [] }\n";
        let config = Config::from_toml(text).unwrap();
        let bindings = &config.profiles[0].layers[0].bindings;
        assert!(matches!(
            bindings[&Button::Key(Key::F13)],
            Action::Sequence {
                playback: Playback::WhileHeld,
                times: 1,
                gap_ms: 5,
                ..
            }
        ));
        assert_eq!(
            Config::from_toml(&config.to_toml().unwrap()).unwrap(),
            config
        );
        let json = serde_json::to_string(&config).unwrap();
        assert_eq!(serde_json::from_str::<Config>(&json).unwrap(), config);

        let at = "profiles[0].layers[0].bindings.back";
        for (times, gap_ms) in [(0, 0), (1001, 0), (1, 60_001)] {
            let mut c = base_config();
            let action = Action::Sequence {
                steps: vec![],
                playback: Playback::Once,
                times,
                gap_ms,
            };
            set_binding(&mut c, 0, 0, Button::Back, action);
            assert_invalid_at(&c, at);
        }
        for notches in [0, 101] {
            let mut c = base_config();
            let step = SequenceStep::Wheel {
                direction: ScrollDirection::Up,
                notches,
            };
            set_binding(&mut c, 0, 0, Button::Back, sequence(vec![step]));
            assert_invalid_at(&c, &format!("{at}.steps[0]"));
        }
    }

    #[test]
    fn key_triggers_and_wheels_are_not_outputs() {
        let at = "profiles[0].layers[0].bindings.back";
        for button in [Button::Key(Key::F13), Button::WheelUp] {
            for action in [Action::Button { button }, Action::DoubleClick { button }] {
                let mut c = base_config();
                set_binding(&mut c, 0, 0, Button::Back, action);
                assert_invalid_at(&c, at);
            }
            for step in [
                SequenceStep::Click { button },
                SequenceStep::ButtonDown { button },
                SequenceStep::ButtonUp { button },
            ] {
                let mut c = base_config();
                set_binding(&mut c, 0, 0, Button::Back, sequence(vec![step]));
                assert_invalid_at(&c, &format!("{at}.steps[0]"));
            }
        }
        let mut c = base_config();
        let action = Action::Button {
            button: Button::Extra11,
        };
        set_binding(&mut c, 0, 0, Button::Key(Key::F13), action);
        c.validate().unwrap();
    }

    #[test]
    fn unknown_button_names_and_new_step_fields_are_rejected() {
        let head = "version = 1\n[[profiles]]\nname = \"Default\"\n[[profiles.layers]]\n[profiles.layers.bindings]\n";
        let bindings = "profiles[0].layers[0].bindings";
        let error =
            Config::from_toml(&format!("{head}key_f99 = {{ type = \"disabled\" }}\n")).unwrap_err();
        let message = assert_error_at(error, &format!("{bindings}.key_f99"));
        assert!(message.contains("unknown button name"), "{message}");
        let error = Config::from_toml(&format!(
            "{head}back = {{ type = \"sequence\", steps = [{{ type = \"wheel\", direction = \"up\", notches = 1, x = 1 }}] }}\n"
        ))
        .unwrap_err();
        assert_error_at(error, &format!("{bindings}.back.steps[0].x"));
    }

    #[test]
    fn simplify_steps_merges_taps_chords_clicks_and_delays() {
        use SequenceStep::{ButtonDown, ButtonUp, Click, Delay, KeyDown, KeyUp, Keys};
        let down = |key| KeyDown { key };
        let up = |key| KeyUp { key };
        let chord = |keys: &[Key]| Keys {
            keys: keys.to_vec(),
        };
        let button = Button::Left;
        let delay = |ms| Delay { ms };
        let (a, c, ctrl, v) = (Key::A, Key::C, Key::Ctrl, Key::V);

        let cases = [
            (vec![down(a), up(a)], vec![chord(&[a])]),
            (
                vec![down(ctrl), down(c), up(c), up(ctrl)],
                vec![chord(&[ctrl, c])],
            ),
            // Any release order.
            (
                vec![down(ctrl), down(c), up(ctrl), up(c)],
                vec![chord(&[ctrl, c])],
            ),
            // Two taps under one modifier: only the taps merge.
            (
                vec![down(ctrl), down(c), up(c), down(v), up(v), up(ctrl)],
                vec![down(ctrl), chord(&[c]), chord(&[v]), up(ctrl)],
            ),
            (
                vec![ButtonDown { button }, ButtonUp { button }],
                vec![Click { button }],
            ),
            (
                vec![
                    delay(1),
                    delay(2),
                    delay(3),
                    down(a),
                    up(a),
                    delay(u32::MAX),
                    delay(1),
                ],
                vec![delay(6), chord(&[a]), delay(u32::MAX)],
            ),
            // Separated presses and releases are left alone.
            (
                vec![down(a), delay(5), up(a)],
                vec![down(a), delay(5), up(a)],
            ),
            (
                vec![down(ctrl), down(c), up(c), delay(5), up(ctrl)],
                vec![down(ctrl), chord(&[c]), delay(5), up(ctrl)],
            ),
            (
                vec![ButtonDown { button }, down(a), ButtonUp { button }],
                vec![ButtonDown { button }, down(a), ButtonUp { button }],
            ),
            (
                vec![
                    ButtonDown { button },
                    ButtonUp {
                        button: Button::Right,
                    },
                ],
                vec![
                    ButtonDown { button },
                    ButtonUp {
                        button: Button::Right,
                    },
                ],
            ),
            (vec![down(a), up(c)], vec![down(a), up(c)]),
            (
                vec![down(a), down(a), up(a), up(a)],
                vec![down(a), chord(&[a]), up(a)],
            ),
            (vec![up(a), down(a)], vec![up(a), down(a)]),
        ];
        for (input, expected) in cases {
            assert_eq!(simplify_steps(input.clone()), expected, "{input:?}");
        }
    }

    fn scroll_action() -> Action {
        Action::Scroll {
            direction: ScrollDirection::Down,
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

    #[test]
    fn doc_toml_example_parses_validates_and_roundtrips() {
        let config = Config::from_toml(DOC_EXAMPLE).expect("doc example must validate");
        assert_eq!(config.profiles.len(), 2);
        assert_eq!(config.profiles[0].name, "Default");
        assert_eq!(config.profiles[1].name, "Firefox");
        assert_eq!(config.profiles[1].layers.len(), 2);
        // Omitted fields get their documented defaults.
        let default = &config.profiles[0];
        assert_eq!(config.version, CONFIG_VERSION);
        assert!(default.enabled);
        assert!(default.inherit_default);
        assert!(default.matches.is_empty());
        match &default.layers[0].bindings[&Button::Back] {
            Action::Scroll {
                direction,
                mode,
                speed,
                max_speed,
                acceleration,
                inertia_ms,
                rate_hz,
                steps,
                repeat_ms,
            } => {
                assert_eq!(*direction, ScrollDirection::Down);
                assert_eq!(*mode, ScrollMode::Smooth);
                assert_eq!(*speed, d_speed());
                assert_eq!(*max_speed, d_max_speed());
                assert_eq!(*acceleration, d_acceleration());
                assert_eq!(*inertia_ms, 0);
                assert_eq!(*rate_hz, d_rate_hz());
                assert_eq!(*steps, d_steps());
                assert_eq!(*repeat_ms, 0);
            }
            other => panic!("unexpected action {other:?}"),
        }
        assert_eq!(
            config.profiles[0].layers[0].bindings[&Button::Forward],
            Action::Scroll {
                direction: ScrollDirection::Up,
                mode: ScrollMode::Smooth,
                speed: 20.0,
                max_speed: 80.0,
                acceleration: d_acceleration(),
                inertia_ms: 0,
                rate_hz: d_rate_hz(),
                steps: d_steps(),
                repeat_ms: 0,
            }
        );
        assert_eq!(
            config.profiles[1].layers[0].bindings[&Button::Middle],
            Action::Keys {
                keys: vec![Key::Ctrl, Key::W],
                mode: KeyMode::Tap,
            }
        );
        assert!(config.profiles[1].inherit_default);

        let text = config.to_toml().expect("serialize");
        let parsed = Config::from_toml(&text).expect("re-parse serialized config");
        assert_eq!(parsed, config);
    }

    #[test]
    fn default_config_is_valid_and_roundtrips() {
        let config = Config::default();
        config.validate().unwrap();
        let text = config.to_toml().unwrap();
        assert_eq!(Config::from_toml(&text).unwrap(), config);
    }

    #[test]
    fn save_and_load_roundtrip_and_missing_file() {
        let dir = std::env::temp_dir().join(format!(
            "mousecraft-core-config-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let path = dir.join("nested").join("config.toml");
        match Config::load(&path) {
            Err(ConfigError::Io { source, .. }) => {
                assert_eq!(source.kind(), std::io::ErrorKind::NotFound)
            }
            other => panic!("expected Io NotFound, got {other:?}"),
        }
        let config = Config::from_toml(DOC_EXAMPLE).unwrap();
        config.save(&path).unwrap();
        assert_eq!(Config::load(&path).unwrap(), config);
        // Saving over an existing file replaces it atomically.
        let mut updated = Config::default();
        updated.devices.include.push("gaming mouse".into());
        updated.save(&path).unwrap();
        assert_eq!(Config::load(&path).unwrap(), updated);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn from_toml_reports_parse_errors() {
        match Config::from_toml("this is not toml :::") {
            Err(ConfigError::Parse { path, .. }) => assert_eq!(path, PathBuf::from("<string>")),
            other => panic!("expected Parse error, got {other:?}"),
        }
    }

    #[test]
    fn validate_version() {
        let mut c = base_config();
        c.version = 2;
        assert_invalid_at(&c, "version");
    }

    #[test]
    fn validate_at_least_one_profile() {
        let mut c = base_config();
        c.profiles.clear();
        assert_invalid_at(&c, "profiles");
    }

    #[test]
    fn validate_default_profile_has_no_matches() {
        let mut c = base_config();
        c.profiles[0].matches.push(AppMatch {
            process: Some("x".into()),
            ..Default::default()
        });
        assert_invalid_at(&c, "profiles[0].matches");
    }

    #[test]
    fn validate_other_profile_needs_a_match_entry() {
        let mut c = base_config();
        c.profiles.push(Profile {
            name: "Firefox".into(),
            enabled: true,
            matches: vec![],
            inherit_default: true,
            layers: c.profiles[0].layers.clone(),
        });
        assert_invalid_at(&c, "profiles[1].matches");

        // An entry with every field None does not count either.
        c.profiles[1].matches.push(AppMatch::default());
        assert_invalid_at(&c, "profiles[1].matches");
    }

    #[test]
    fn validate_profile_name_non_empty() {
        let mut c = base_config();
        c.profiles[0].name.clear();
        assert_invalid_at(&c, "profiles[0].name");
    }

    #[test]
    fn validate_profile_names_unique_case_insensitive() {
        let mut c = base_config();
        c.profiles.push(Profile {
            name: "default".into(),
            enabled: true,
            matches: vec![AppMatch {
                process: Some("x".into()),
                ..Default::default()
            }],
            inherit_default: true,
            layers: c.profiles[0].layers.clone(),
        });
        assert_invalid_at(&c, "profiles[1].name");
    }

    #[test]
    fn validate_layers_count() {
        let mut c = base_config();
        c.profiles[0].layers.clear();
        assert_invalid_at(&c, "profiles[0].layers");

        let mut c = base_config();
        while c.profiles[0].layers.len() <= MAX_LAYERS {
            c.profiles[0].layers.push(Layer::default());
        }
        assert_invalid_at(&c, "profiles[0].layers");
    }

    #[test]
    fn validate_layer_hold_layer_range() {
        let mut c = base_config();
        set_binding(&mut c, 0, 0, Button::Back, Action::LayerHold { layer: 0 });
        assert_invalid_at(&c, "profiles[0].layers[0].bindings.back");

        let mut c = base_config();
        set_binding(&mut c, 0, 0, Button::Back, Action::LayerHold { layer: 2 });
        assert_invalid_at(&c, "profiles[0].layers[0].bindings.back");
    }

    #[test]
    fn validate_layer_toggle_layer_range() {
        let mut c = base_config();
        set_binding(
            &mut c,
            0,
            0,
            Button::Forward,
            Action::LayerToggle { layer: 2 },
        );
        assert_invalid_at(&c, "profiles[0].layers[0].bindings.forward");
    }

    #[test]
    fn validate_button_target_not_wheel() {
        let mut c = base_config();
        set_binding(
            &mut c,
            0,
            0,
            Button::Back,
            Action::Button {
                button: Button::WheelUp,
            },
        );
        assert_invalid_at(&c, "profiles[0].layers[0].bindings.back");
    }

    #[test]
    fn validate_double_click_target_not_wheel() {
        let mut c = base_config();
        set_binding(
            &mut c,
            0,
            0,
            Button::Back,
            Action::DoubleClick {
                button: Button::WheelDown,
            },
        );
        assert_invalid_at(&c, "profiles[0].layers[0].bindings.back");
    }

    #[test]
    fn validate_keys_non_empty() {
        let mut c = base_config();
        set_binding(
            &mut c,
            0,
            0,
            Button::Back,
            Action::Keys {
                keys: vec![],
                mode: KeyMode::Tap,
            },
        );
        assert_invalid_at(&c, "profiles[0].layers[0].bindings.back");
    }

    #[test]
    fn validate_sequence_keys_non_empty() {
        let mut c = base_config();
        set_binding(
            &mut c,
            0,
            0,
            Button::Back,
            sequence(vec![SequenceStep::Keys { keys: vec![] }]),
        );
        assert_invalid_at(&c, "profiles[0].layers[0].bindings.back.steps[0]");
    }

    #[test]
    fn validate_keys_max_and_no_duplicates() {
        let keys16 = Key::ALL[..16].to_vec();
        let mut keys17 = keys16.clone();
        keys17.push(Key::ALL[16]);
        let at = "profiles[0].layers[0].bindings.back";
        let step_at = "profiles[0].layers[0].bindings.back.steps[0]";

        let mut c = base_config();
        set_binding(
            &mut c,
            0,
            0,
            Button::Back,
            Action::Keys {
                keys: keys16.clone(),
                mode: KeyMode::Tap,
            },
        );
        c.validate().unwrap();
        set_binding(
            &mut c,
            0,
            0,
            Button::Back,
            sequence(vec![SequenceStep::Keys {
                keys: keys16.clone(),
            }]),
        );
        c.validate().unwrap();

        set_binding(
            &mut c,
            0,
            0,
            Button::Back,
            Action::Keys {
                keys: keys17.clone(),
                mode: KeyMode::Tap,
            },
        );
        let message = assert_error_at(c.validate().unwrap_err(), at);
        assert!(message.contains("at most 16"), "{message}");
        set_binding(
            &mut c,
            0,
            0,
            Button::Back,
            sequence(vec![SequenceStep::Keys { keys: keys17 }]),
        );
        let message = assert_error_at(c.validate().unwrap_err(), step_at);
        assert!(message.contains("at most 16"), "{message}");

        let duplicate = vec![Key::A, Key::B, Key::A];
        set_binding(
            &mut c,
            0,
            0,
            Button::Back,
            Action::Keys {
                keys: duplicate.clone(),
                mode: KeyMode::Tap,
            },
        );
        let message = assert_error_at(c.validate().unwrap_err(), at);
        assert!(message.contains("duplicate"), "{message}");
        set_binding(
            &mut c,
            0,
            0,
            Button::Back,
            sequence(vec![SequenceStep::Keys { keys: duplicate }]),
        );
        let message = assert_error_at(c.validate().unwrap_err(), step_at);
        assert!(message.contains("duplicate"), "{message}");
    }

    #[test]
    fn validate_run_argv() {
        let mut c = base_config();
        set_binding(&mut c, 0, 0, Button::Back, Action::Run { argv: vec![] });
        assert_invalid_at(&c, "profiles[0].layers[0].bindings.back");

        let mut c = base_config();
        set_binding(
            &mut c,
            0,
            0,
            Button::Back,
            Action::Run {
                argv: vec!["".into(), "arg".into()],
            },
        );
        assert_invalid_at(&c, "profiles[0].layers[0].bindings.back");
    }

    #[test]
    fn validate_scroll_rule() {
        let at = "profiles[0].layers[0].bindings.back";
        let cases: Vec<Action> = vec![
            Action::Scroll {
                direction: ScrollDirection::Up,
                mode: ScrollMode::Smooth,
                speed: 0.0,
                max_speed: 90.0,
                acceleration: 60.0,
                inertia_ms: 0,
                rate_hz: 240,
                steps: 3,
                repeat_ms: 0,
            },
            Action::Scroll {
                direction: ScrollDirection::Up,
                mode: ScrollMode::Smooth,
                speed: f64::NAN,
                max_speed: 90.0,
                acceleration: 60.0,
                inertia_ms: 0,
                rate_hz: 240,
                steps: 3,
                repeat_ms: 0,
            },
            Action::Scroll {
                direction: ScrollDirection::Up,
                mode: ScrollMode::Smooth,
                speed: 40.0,
                max_speed: 30.0,
                acceleration: 60.0,
                inertia_ms: 0,
                rate_hz: 240,
                steps: 3,
                repeat_ms: 0,
            },
            Action::Scroll {
                direction: ScrollDirection::Up,
                mode: ScrollMode::Smooth,
                speed: 30.0,
                max_speed: f64::INFINITY,
                acceleration: 60.0,
                inertia_ms: 0,
                rate_hz: 240,
                steps: 3,
                repeat_ms: 0,
            },
            Action::Scroll {
                direction: ScrollDirection::Up,
                mode: ScrollMode::Smooth,
                speed: 30.0,
                max_speed: 90.0,
                acceleration: -1.0,
                inertia_ms: 0,
                rate_hz: 240,
                steps: 3,
                repeat_ms: 0,
            },
            Action::Scroll {
                direction: ScrollDirection::Up,
                mode: ScrollMode::Smooth,
                speed: 30.0,
                max_speed: 90.0,
                acceleration: f64::NAN,
                inertia_ms: 0,
                rate_hz: 240,
                steps: 3,
                repeat_ms: 0,
            },
            Action::Scroll {
                direction: ScrollDirection::Up,
                mode: ScrollMode::Smooth,
                speed: 30.0,
                max_speed: 90.0,
                acceleration: 60.0,
                inertia_ms: 0,
                rate_hz: 29,
                steps: 3,
                repeat_ms: 0,
            },
            Action::Scroll {
                direction: ScrollDirection::Up,
                mode: ScrollMode::Smooth,
                speed: 30.0,
                max_speed: 90.0,
                acceleration: 60.0,
                inertia_ms: 0,
                rate_hz: 1001,
                steps: 3,
                repeat_ms: 0,
            },
            Action::Scroll {
                direction: ScrollDirection::Up,
                mode: ScrollMode::Steps,
                speed: 30.0,
                max_speed: 90.0,
                acceleration: 60.0,
                inertia_ms: 0,
                rate_hz: 240,
                steps: 0,
                repeat_ms: 0,
            },
            Action::Scroll {
                direction: ScrollDirection::Up,
                mode: ScrollMode::Steps,
                speed: 30.0,
                max_speed: 90.0,
                acceleration: 60.0,
                inertia_ms: 0,
                rate_hz: 240,
                steps: 101,
                repeat_ms: 0,
            },
            Action::Scroll {
                direction: ScrollDirection::Up,
                mode: ScrollMode::Steps,
                speed: 30.0,
                max_speed: 90.0,
                acceleration: 60.0,
                inertia_ms: 0,
                rate_hz: 240,
                steps: 3,
                repeat_ms: 9,
            },
        ];
        for action in cases {
            let mut c = base_config();
            set_binding(&mut c, 0, 0, Button::Back, action);
            assert_invalid_at(&c, at);
        }
        // Boundary values are valid.
        let mut c = base_config();
        set_binding(
            &mut c,
            0,
            0,
            Button::Back,
            Action::Scroll {
                direction: ScrollDirection::Up,
                mode: ScrollMode::Steps,
                speed: 30.0,
                max_speed: 90.0,
                acceleration: 0.0,
                inertia_ms: 0,
                rate_hz: 30,
                steps: 1,
                repeat_ms: 10,
            },
        );
        c.validate().unwrap();
        set_binding(
            &mut c,
            0,
            0,
            Button::Back,
            Action::Scroll {
                direction: ScrollDirection::Up,
                mode: ScrollMode::Smooth,
                speed: 30.0,
                max_speed: 30.0,
                acceleration: 60.0,
                inertia_ms: 0,
                rate_hz: 1000,
                steps: 100,
                repeat_ms: 0,
            },
        );
        c.validate().unwrap();
    }

    #[test]
    fn validate_scroll_default_has_valid_values() {
        let mut c = base_config();
        set_binding(&mut c, 0, 0, Button::Back, scroll_action());
        c.validate().unwrap();
    }

    #[test]
    fn validate_sequence_max_steps() {
        let mut c = base_config();
        let steps = vec![SequenceStep::Delay { ms: 0 }; 513];
        set_binding(&mut c, 0, 0, Button::Back, sequence(steps));
        assert_invalid_at(&c, "profiles[0].layers[0].bindings.back");
        let steps = vec![SequenceStep::Delay { ms: 0 }; 512];
        set_binding(&mut c, 0, 0, Button::Back, sequence(steps));
        c.validate().unwrap();
    }

    #[test]
    fn validate_sequence_total_delay() {
        let mut c = base_config();
        let steps = vec![
            SequenceStep::Delay { ms: 30_000 },
            SequenceStep::Delay { ms: 30_001 },
        ];
        set_binding(&mut c, 0, 0, Button::Back, sequence(steps));
        assert_invalid_at(&c, "profiles[0].layers[0].bindings.back");

        let mut c = base_config();
        let steps = vec![
            SequenceStep::Delay { ms: 30_000 },
            SequenceStep::Delay { ms: 30_000 },
        ];
        set_binding(&mut c, 0, 0, Button::Back, sequence(steps));
        c.validate().unwrap();
    }

    #[test]
    fn validate_sequence_click_not_wheel() {
        let mut c = base_config();
        set_binding(
            &mut c,
            0,
            0,
            Button::Back,
            sequence(vec![SequenceStep::Click {
                button: Button::WheelLeft,
            }]),
        );
        assert_invalid_at(&c, "profiles[0].layers[0].bindings.back.steps[0]");
    }

    #[test]
    fn app_match_case_insensitive_and_all_fields_must_match() {
        let info = app("FireFox", Some("Navigator"), Some("Hello World - Firefox"));
        let m = AppMatch {
            process: Some("firefox".into()),
            class: Some("navigator".into()),
            title_contains: Some("hello WORLD".into()),
        };
        assert!(m.matches(&info));
        let m = AppMatch {
            class: Some("navigator".into()),
            ..Default::default()
        };
        assert!(m.matches(&info));
        let m = AppMatch {
            title_contains: Some("world".into()),
            ..Default::default()
        };
        assert!(m.matches(&info));
        assert!(
            !AppMatch {
                process: Some("firefox".into()),
                title_contains: Some("missing".into()),
                ..Default::default()
            }
            .matches(&info)
        );
        assert!(
            !AppMatch {
                class: Some("other".into()),
                ..Default::default()
            }
            .matches(&info)
        );
        assert!(
            !AppMatch {
                title_contains: Some("world".into()),
                ..Default::default()
            }
            .matches(&app("firefox", None, None))
        );
    }

    #[test]
    fn app_match_exe_suffix_and_all_none() {
        let m = AppMatch {
            process: Some("firefox".into()),
            ..Default::default()
        };
        assert!(m.matches(&app("Firefox.EXE", None, None)));
        assert!(m.matches(&app("FIREFOX.exe", None, None)));

        let m = AppMatch {
            process: Some("firefox.exe".into()),
            ..Default::default()
        };
        assert!(m.matches(&app("firefox", None, None)));
        assert!(m.matches(&app("Firefox.EXE", None, None)));
        assert!(!m.matches(&app("firefox-bin", None, None)));
        assert!(!m.matches(&app("myfirefox", None, None)));

        let unicode_process = AppMatch {
            process: Some("ÉDITEUR".into()),
            ..Default::default()
        };
        assert!(unicode_process.matches(&app("éditeur", None, None)));
        assert!(unicode_process.matches(&app("éditeur.exe", None, None)));
        assert!(unicode_process.matches(&app("Éditeur.EXE", None, None)));

        // Empty/whitespace fields never match (and are rejected by validate).
        assert!(
            !AppMatch {
                title_contains: Some("   ".into()),
                ..Default::default()
            }
            .matches(&app("firefox", Some("Navigator"), Some("title")))
        );
        assert!(
            !AppMatch {
                process: Some(String::new()),
                ..Default::default()
            }
            .matches(&app("firefox", None, None))
        );

        // Every field None matches nothing, even against an empty app.
        assert!(!AppMatch::default().matches(&AppInfo::default()));
        assert!(!AppMatch::default().matches(&app("firefox", Some("Navigator"), Some("x"))));
    }

    #[test]
    fn profile_for_first_enabled_match_else_default() {
        let mut c = base_config();
        for (name, process, enabled) in [
            ("Disabled", "firefox", false),
            ("First", "firefox", true),
            ("Second", "firefox", true),
            ("Other", "chromium", true),
        ] {
            c.profiles.push(Profile {
                name: name.into(),
                enabled,
                matches: vec![AppMatch {
                    process: Some(process.into()),
                    ..Default::default()
                }],
                inherit_default: true,
                layers: c.profiles[0].layers.clone(),
            });
        }
        c.validate().unwrap();
        assert_eq!(c.profile_for(&app("firefox", None, None)), 2);
        assert_eq!(c.profile_for(&app("FIREFOX.EXE", None, None)), 2);
        assert_eq!(c.profile_for(&app("chromium", None, None)), 4);
        assert_eq!(c.profile_for(&app("unknown", None, None)), 0);
        assert_eq!(c.profiles[0].name, "Default");
    }

    #[test]
    fn validate_default_profile_must_be_enabled() {
        let mut c = base_config();
        c.profiles[0].enabled = false;
        assert_invalid_at(&c, "profiles[0].enabled");
    }

    #[test]
    fn validate_match_fields_must_not_be_empty_or_whitespace() {
        for (field, value) in [
            ("process", ""),
            ("class", "   "),
            ("title_contains", "\t\n"),
        ] {
            let mut c = base_config();
            let app_match = match field {
                "process" => AppMatch {
                    process: Some(value.into()),
                    ..Default::default()
                },
                "class" => AppMatch {
                    class: Some(value.into()),
                    ..Default::default()
                },
                _ => AppMatch {
                    title_contains: Some(value.into()),
                    ..Default::default()
                },
            };
            c.profiles.push(Profile {
                name: "App".into(),
                enabled: true,
                matches: vec![app_match],
                inherit_default: true,
                layers: c.profiles[0].layers.clone(),
            });
            assert_invalid_at(&c, &format!("profiles[1].matches[0].{field}"));
        }
    }

    #[test]
    fn validate_scroll_upper_bounds() {
        let make =
            |speed: f64, max_speed: f64, acceleration: f64, inertia_ms: u32| Action::Scroll {
                direction: ScrollDirection::Up,
                mode: ScrollMode::Smooth,
                speed,
                max_speed,
                acceleration,
                inertia_ms,
                rate_hz: 240,
                steps: 3,
                repeat_ms: 0,
            };
        for action in [
            make(30.0, 1000.1, 60.0, 0),
            make(30.0, 90.0, 10_000.1, 0),
            make(30.0, 90.0, 60.0, 5001),
        ] {
            let mut c = base_config();
            set_binding(&mut c, 0, 0, Button::Back, action);
            assert_invalid_at(&c, "profiles[0].layers[0].bindings.back");
        }
        let mut c = base_config();
        set_binding(
            &mut c,
            0,
            0,
            Button::Back,
            make(1000.0, 1000.0, 10_000.0, 5000),
        );
        c.validate().unwrap();
    }

    #[test]
    fn from_toml_rejects_unknown_fields_with_path_and_name() {
        let cases = [
            (
                "version = 1\nprofiles = []\nversoin = 2\n",
                "versoin",
                "versoin",
            ),
            (
                "version = 1\n[[profiles]]\nname = \"Default\"\nbogus = 1\n[[profiles.layers]]\nname = \"Layer 1\"\n",
                "profiles[0].bogus",
                "bogus",
            ),
            (
                "version = 1\n[[profiles]]\nname = \"Default\"\n[[profiles.layers]]\nname = \"Layer 1\"\nbogus = 1\n",
                "profiles[0].layers[0].bogus",
                "bogus",
            ),
            (
                "version = 1\n[[profiles]]\nname = \"Default\"\n[[profiles.layers]]\nname = \"Layer 1\"\n[[profiles]]\nname = \"App\"\nmatches = [{ process = \"x\", bogus = 1 }]\n[[profiles.layers]]\nname = \"Layer 1\"\n",
                "profiles[1].matches[0].bogus",
                "bogus",
            ),
            (
                "version = 1\n[devices]\nbogus = true\n[[profiles]]\nname = \"Default\"\n[[profiles.layers]]\nname = \"Layer 1\"\n",
                "devices.bogus",
                "bogus",
            ),
            (
                "version = 1\n[[profiles]]\nname = \"Default\"\n[[profiles.layers]]\nname = \"Layer 1\"\n[profiles.layers.bindings]\nback = { type = \"scroll\", direction = \"down\", sped = 5.0 }\n",
                "profiles[0].layers[0].bindings.back.sped",
                "sped",
            ),
            (
                "version = 1\n[[profiles]]\nname = \"Default\"\n[[profiles.layers]]\nname = \"Layer 1\"\n[profiles.layers.bindings]\nback = { type = \"sequence\", steps = [{ type = \"delay\", ms = 10, leay = 1 }] }\n",
                "profiles[0].layers[0].bindings.back.steps[0].leay",
                "leay",
            ),
            (
                "version = 1\n[[profiles]]\nname = \"Default\"\n[[profiles.layers]]\nname = \"Layer 1\"\n[profiles.layers.bindings]\nbak = { type = \"disabled\" }\n",
                "profiles[0].layers[0].bindings.bak",
                "bak",
            ),
        ];
        for (toml, expected_at, field) in cases {
            let error = Config::from_toml(toml).expect_err("unknown field must be rejected");
            let message = assert_error_at(error, expected_at);
            assert!(
                message.contains(field),
                "message {message:?} should name {field:?}"
            );
        }
    }

    #[test]
    fn internally_tagged_enums_reject_unknown_fields_in_serde() {
        let action: Result<Action, _> =
            toml::from_str("type = \"button\"\nbutton = \"left\"\nsped = 1\n");
        assert!(action.is_err());
        let step: Result<SequenceStep, _> = toml::from_str("type = \"delay\"\nms = 10\nleay = 1\n");
        assert!(step.is_err());
    }

    #[test]
    fn every_action_and_sequence_step_roundtrips_through_toml() {
        let smooth = Action::Scroll {
            direction: ScrollDirection::Up,
            mode: ScrollMode::Smooth,
            speed: 30.0,
            max_speed: 90.0,
            acceleration: 60.0,
            inertia_ms: 100,
            rate_hz: 240,
            steps: 3,
            repeat_ms: 0,
        };
        let steps = Action::Scroll {
            direction: ScrollDirection::Down,
            mode: ScrollMode::Steps,
            speed: 30.0,
            max_speed: 90.0,
            acceleration: 60.0,
            inertia_ms: 0,
            rate_hz: 240,
            steps: 2,
            repeat_ms: 100,
        };
        let bindings1 = vec![
            (Button::Left, Action::Default),
            (Button::Right, Action::Disabled),
            (
                Button::Middle,
                Action::Button {
                    button: Button::Right,
                },
            ),
            (
                Button::Back,
                Action::DoubleClick {
                    button: Button::Left,
                },
            ),
            (
                Button::Forward,
                Action::Keys {
                    keys: vec![Key::Ctrl, Key::A],
                    mode: KeyMode::Tap,
                },
            ),
            (
                Button::Extra1,
                Action::Keys {
                    keys: vec![Key::Shift],
                    mode: KeyMode::Hold,
                },
            ),
            (Button::Extra2, smooth),
            (Button::Extra3, steps),
            (Button::WheelUp, Action::LayerHold { layer: 2 }),
            (Button::WheelDown, Action::LayerToggle { layer: 2 }),
            (Button::WheelLeft, Action::LayerNext),
            (
                Button::WheelRight,
                Action::Run {
                    argv: vec!["echo".into(), "hi".into()],
                },
            ),
        ];
        let sequence = Action::Sequence {
            playback: Playback::Toggle,
            times: 3,
            gap_ms: 20,
            steps: vec![
                SequenceStep::ButtonDown {
                    button: Button::Extra11,
                },
                SequenceStep::ButtonUp {
                    button: Button::Extra11,
                },
                SequenceStep::Wheel {
                    direction: ScrollDirection::Left,
                    notches: 2,
                },
                SequenceStep::Keys {
                    keys: vec![Key::C, Key::D],
                },
                SequenceStep::KeyDown { key: Key::E },
                SequenceStep::KeyUp { key: Key::E },
                SequenceStep::Click {
                    button: Button::Left,
                },
                SequenceStep::Delay { ms: 10 },
            ],
        };
        let config = Config {
            version: CONFIG_VERSION,
            profiles: vec![Profile {
                name: "Default".into(),
                enabled: true,
                matches: vec![],
                inherit_default: true,
                layers: vec![
                    Layer {
                        name: "Layer 1".into(),
                        bindings: bindings1.into_iter().collect(),
                    },
                    Layer {
                        name: "Layer 2".into(),
                        bindings: vec![(Button::Left, sequence)].into_iter().collect(),
                    },
                ],
            }],
            devices: DeviceFilter::default(),
        };
        config.validate().unwrap();
        let text = config.to_toml().unwrap();
        let parsed = Config::from_toml(&text).unwrap();
        assert_eq!(parsed, config);
    }

    #[cfg(unix)]
    #[test]
    fn save_follows_symlink_and_preserves_permissions() {
        use std::os::unix::fs::{PermissionsExt, symlink};

        let dir = std::env::temp_dir().join(format!(
            "mousecraft-core-save-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let target = dir.join("real.toml");
        let link = dir.join("link.toml");

        Config::default().save(&target).unwrap();
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o600)).unwrap();
        symlink("real.toml", &link).unwrap();

        let mut updated = Config::default();
        updated.devices.include.push("gaming mouse".into());
        updated.save(&link).unwrap();

        assert!(
            std::fs::symlink_metadata(&link)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert_eq!(Config::load(&link).unwrap(), updated);
        assert_eq!(Config::load(&target).unwrap(), updated);
        let mode = std::fs::metadata(&target).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        let leftovers: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(Result::ok)
            .filter(|entry| entry.file_name().to_string_lossy().contains(".tmp"))
            .collect();
        assert!(leftovers.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn save_is_best_effort_when_parent_directory_fsync_fails() {
        use std::os::unix::fs::PermissionsExt;

        let dir = std::env::temp_dir().join(format!(
            "mousecraft-core-fsync-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.toml");
        Config::default().save(&path).unwrap();

        // No read permission on the directory makes opening it for fsync fail,
        // but create/rename by name still work (write + execute).
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o300)).unwrap();
        let mut updated = Config::default();
        updated.devices.include.push("gaming mouse".into());
        let result = updated.save(&path);
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();

        assert!(
            result.is_ok(),
            "save must not fail after rename: {result:?}"
        );
        assert_eq!(Config::load(&path).unwrap(), updated);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
