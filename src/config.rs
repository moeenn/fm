use std::{env, fs, io, path::PathBuf};

use serde::Deserialize;

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    /// Show dotfiles on startup.
    pub show_hidden: bool,
}

impl Config {
    /// Load `fm/config.toml` from the config directory. A missing file yields the defaults;
    /// an unreadable or invalid one yields the defaults plus an error message.
    pub fn load() -> (Self, Option<String>) {
        let Some(path) = path() else {
            return (Self::default(), None);
        };
        let text = match fs::read_to_string(&path) {
            Ok(text) => text,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return (Self::default(), None),
            Err(err) => return (Self::default(), Some(format!("{}: {err}", path.display()))),
        };
        match toml::from_str(&text) {
            Ok(config) => (config, None),
            Err(err) => (
                Self::default(),
                Some(format!("{}: {}", path.display(), err.message())),
            ),
        }
    }
}

fn path() -> Option<PathBuf> {
    xdg_dir("XDG_CONFIG_HOME", ".config").map(|dir| dir.join("fm/config.toml"))
}

/// The directory named by the XDG variable `var`, falling back to
/// `~/<fallback>` when it is unset, empty or relative (as the spec requires).
pub fn xdg_dir(var: &str, fallback: &str) -> Option<PathBuf> {
    env::var_os(var)
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| env::home_dir().map(|home| home.join(fallback)))
}
