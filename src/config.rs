use std::{env, path::PathBuf};

use ratatui::style::Color;

#[derive(Debug)]
pub struct Config {
    /// Show dotfiles on startup.
    pub show_hidden: bool,
    /// Colour of entries marked with space.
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

/// The directory named by the XDG variable `var`, falling back to
/// `~/<fallback>` when it is unset, empty or relative (as the spec requires).
pub fn xdg_dir(var: &str, fallback: &str) -> Option<PathBuf> {
    env::var_os(var)
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| env::home_dir().map(|home| home.join(fallback)))
}
