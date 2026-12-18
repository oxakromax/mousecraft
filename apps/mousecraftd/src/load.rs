//! Config loading rules for the daemon and `--check-config`.

use std::path::Path;

use mousecraft_core::config::{Config, ConfigError};

/// Load `path` for the daemon. A missing file means defaults without a warning;
/// any other error logs and falls back to defaults with a warning for `Status`.
pub fn load_config(path: &Path) -> (Config, Option<String>) {
    match Config::load(path) {
        Ok(config) => (config, None),
        Err(ConfigError::Io { source, .. }) if source.kind() == std::io::ErrorKind::NotFound => {
            (Config::default(), None)
        }
        Err(error) => {
            let warning = format!(
                "cannot use config at {}: {error}; using the default config",
                path.display()
            );
            log::error!("{warning}");
            (Config::default(), Some(warning))
        }
    }
}

/// Result for `--check-config`: `Ok(false)` means the file does not exist yet
/// (valid, since the daemon would use defaults).
pub fn check_config(path: &Path) -> Result<bool, ConfigError> {
    match Config::load(path) {
        Ok(_) => Ok(true),
        Err(ConfigError::Io { source, .. }) if source.kind() == std::io::ErrorKind::NotFound => {
            Ok(false)
        }
        Err(error) => Err(error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    static UNIQUE: AtomicU64 = AtomicU64::new(0);

    fn temp_config_path(tag: &str) -> PathBuf {
        let n = UNIQUE.fetch_add(1, Ordering::Relaxed);
        std::env::temp_dir()
            .join(format!(
                "mousecraftd-load-test-{}-{tag}-{n}",
                std::process::id()
            ))
            .join("config.toml")
    }

    #[test]
    fn missing_file_loads_default_without_warning() {
        let path = temp_config_path("missing");
        let (config, warning) = load_config(&path);
        assert_eq!(config, Config::default());
        assert!(warning.is_none());
        assert!(!check_config(&path).unwrap());
        assert!(!path.exists());
    }

    #[test]
    fn invalid_file_loads_default_with_warning() {
        let path = temp_config_path("invalid");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "version = 999\nprofiles = []\n").unwrap();
        let (config, warning) = load_config(&path);
        assert_eq!(config, Config::default());
        let warning = warning.expect("invalid config must produce a warning");
        assert!(warning.contains("version") || warning.contains("profiles"));
        assert!(check_config(&path).is_err());
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn valid_file_is_loaded() {
        let path = temp_config_path("valid");
        let config = Config::default();
        config.save(&path).unwrap();
        let (loaded, warning) = load_config(&path);
        assert_eq!(loaded, config);
        assert!(warning.is_none());
        assert!(check_config(&path).unwrap());
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }
}
