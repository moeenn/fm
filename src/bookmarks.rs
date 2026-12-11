use std::{
    fs, io,
    path::{Path, PathBuf},
};

use crate::config::xdg_dir;

/// Bookmarked folders, persisted one path per line in
/// `$XDG_DATA_HOME/fm/bookmarks`.
#[derive(Debug, Default)]
pub struct Bookmarks {
    paths: Vec<PathBuf>,
}

impl Bookmarks {
    /// Load saved bookmarks. A missing file yields an empty list; an
    /// unreadable one yields an empty list plus an error message.
    pub fn load() -> (Self, Option<String>) {
        let Some(file) = file() else {
            return (Self::default(), None);
        };
        match fs::read_to_string(&file) {
            Ok(text) => {
                let paths = text
                    .lines()
                    .filter(|l| !l.is_empty())
                    .map(PathBuf::from)
                    .collect();
                let mut bookmarks = Self { paths };
                bookmarks.sort();
                (bookmarks, None)
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => (Self::default(), None),
            Err(err) => (Self::default(), Some(format!("{}: {err}", file.display()))),
        }
    }

    pub fn paths(&self) -> &[PathBuf] {
        &self.paths
    }

    pub fn contains(&self, path: &Path) -> bool {
        self.paths.iter().any(|p| p == path)
    }

    pub fn add(&mut self, path: PathBuf) -> io::Result<()> {
        if !self.contains(&path) {
            self.paths.push(path);
            self.sort();
        }
        self.save()
    }

    /// Order by folder name, case-insensitively, then by full path.
    fn sort(&mut self) {
        self.paths.sort_by_cached_key(|p| {
            let name = p.file_name().unwrap_or(p.as_os_str());
            (name.to_string_lossy().to_lowercase(), p.clone())
        });
    }

    pub fn remove(&mut self, path: &Path) -> io::Result<()> {
        self.paths.retain(|p| p != path);
        self.save()
    }

    fn save(&self) -> io::Result<()> {
        let file = file().ok_or_else(|| io::Error::other("no home directory"))?;
        if let Some(dir) = file.parent() {
            fs::create_dir_all(dir)?;
        }
        let text: String = self
            .paths
            .iter()
            .map(|p| format!("{}\n", p.to_string_lossy()))
            .collect();
        fs::write(file, text)
    }
}

fn file() -> Option<PathBuf> {
    xdg_dir("XDG_DATA_HOME", ".local/share").map(|dir| dir.join("fm/bookmarks"))
}
