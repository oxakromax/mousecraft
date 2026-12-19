//! The language picked in the window. It is the settings app's own preference,
//! so it lives beside the daemon's config file and not in it: a file named
//! `language` with the code of the language. Without it the system decides.

use std::io;
use std::path::{Path, PathBuf};

use mousecraft_core::config::default_path;

use crate::strings::Lang;

pub fn path() -> PathBuf {
    default_path().with_file_name("language")
}

/// `None` when the user has not picked a language this version knows.
pub fn load(path: &Path) -> Option<Lang> {
    let text = std::fs::read_to_string(path).ok()?;
    Lang::ALL
        .into_iter()
        .find(|lang| lang.code() == text.trim())
}

/// `None` goes back to the system's language.
pub fn save(path: &Path, language: Option<Lang>) -> io::Result<()> {
    let Some(language) = language else {
        return match std::fs::remove_file(path) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
            _ => Ok(()),
        };
    };
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(path, format!("{}\n", language.code()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remembers_the_language_until_the_system_one_is_picked() {
        let dir = std::env::temp_dir().join(format!("mousecraft-language-{}", std::process::id()));
        std::fs::remove_dir_all(&dir).ok();
        let path = dir.join("mousecraft").join("language");
        assert_eq!(load(&path), None);
        for lang in Lang::ALL {
            save(&path, Some(lang)).unwrap();
            assert_eq!(load(&path), Some(lang));
        }
        std::fs::write(&path, "tlh").unwrap();
        assert_eq!(load(&path), None);
        save(&path, None).unwrap();
        assert!(!path.exists());
        save(&path, None).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
