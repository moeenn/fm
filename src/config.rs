use std::{env, fs, io, path::PathBuf};

use ratatui::style::Color;
use serde::{Deserialize, Deserializer, de};

#[derive(Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    /// Show dotfiles on startup.
    pub show_hidden: bool,
    /// Colour of entries marked with space: `colorN` for terminal palette
    /// entry N, or a name / `#rrggbb` value as understood by ratatui.
    #[serde(deserialize_with = "deserialize_color")]
    pub highlight_color: Color,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            show_hidden: false,
            highlight_color: Color::Indexed(6),
        }
    }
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

fn deserialize_color<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Color, D::Error> {
    let text = String::deserialize(deserializer)?;
    parse_color(&text).ok_or_else(|| de::Error::custom(format!("invalid colour `{text}`")))
}

fn parse_color(text: &str) -> Option<Color> {
    match text.strip_prefix("color") {
        Some(index) => index.parse().ok().map(Color::Indexed),
        None => text.parse().ok(),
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
