//! Platform-independent core of mousecraft.
//!
//! - [`input`]: the events a platform backend feeds in and the events it must emit.
//! - [`config`]: the user's configuration (profiles, layers, bindings, actions), stored as TOML.
//! - [`engine`]: the deterministic state machine that turns input into output.
//!
//! Nothing in this crate touches the OS, a clock or a thread. Time is passed in as
//! [`input::Timestamp`], so every behaviour is unit-testable.

pub mod config;
pub mod engine;
pub mod input;

pub use config::{Action, AppMatch, Config, Layer, Profile};
pub use engine::{Disposition, Engine, EngineOutput};
pub use input::{AppInfo, Button, InputEvent, Key, OutputEvent, Timestamp, WheelAxis};
