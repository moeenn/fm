use std::{
    env, fs, io,
    path::{Path, PathBuf},
};

use fuzzy_matcher::{FuzzyMatcher, skim::SkimMatcherV2};
use ratatui::{
    crossterm::event::{KeyCode, KeyEvent, KeyModifiers},
    widgets::TableState,
};

#[derive(Debug, Clone)]
pub struct Entry {
    pub name: String,
    pub path: PathBuf,
    /// Size in bytes; `None` for anything that isn't a file (or a link to one).
    pub size: Option<u64>,
}

impl Entry {
    pub fn is_hidden(&self) -> bool {
        self.name.starts_with('.')
    }

    /// Display name, with a trailing `/` for folders (including links to folders).
    pub fn display_name(&self) -> String {
        if self.path.is_dir() {
            format!("{}/", self.name)
        } else {
            self.name.clone()
        }
    }
}

pub struct App {
    pub cwd: PathBuf,
    entries: Vec<Entry>,
    /// Indices into `entries` currently shown, in display order.
    pub visible: Vec<usize>,
    pub state: TableState,
    pub show_hidden: bool,
    /// `Some` while the search bar is open.
    pub search: Option<String>,
    pub status: Option<String>,
    pub should_quit: bool,
    matcher: SkimMatcherV2,
}

impl App {
    pub fn new() -> Self {
        let home = env::home_dir().unwrap_or_else(|| PathBuf::from("/"));
        let mut app = App {
            cwd: home.clone(),
            entries: Vec::new(),
            visible: Vec::new(),
            state: TableState::default(),
            show_hidden: false,
            search: None,
            status: None,
            should_quit: false,
            matcher: SkimMatcherV2::default(),
        };
        app.change_dir(home, None);
        app
    }

    pub fn entry(&self, visible_index: usize) -> &Entry {
        &self.entries[self.visible[visible_index]]
    }

    fn selected(&self) -> Option<&Entry> {
        self.state.selected().map(|i| self.entry(i))
    }

    /// Navigate to `dir`, optionally pre-selecting the entry named `select`.
    fn change_dir(&mut self, dir: PathBuf, select: Option<&str>) {
        match read_entries(&dir) {
            Ok(entries) => {
                self.cwd = dir;
                self.entries = entries;
                self.search = None;
                self.refresh_visible(select);
            }
            Err(err) => self.status = Some(format!("{}: {err}", dir.display())),
        }
    }

    /// Recompute `visible` from hidden-file setting and search query, then
    /// select `select` by name if present, otherwise the first row.
    fn refresh_visible(&mut self, select: Option<&str>) {
        let candidates = self
            .entries
            .iter()
            .enumerate()
            .filter(|(_, e)| self.show_hidden || !e.is_hidden());

        self.visible = match self.search.as_deref() {
            Some(query) if !query.is_empty() => {
                let mut scored: Vec<(i64, usize)> = candidates
                    .filter_map(|(i, e)| {
                        self.matcher.fuzzy_match(&e.name, query).map(|s| (s, i))
                    })
                    .collect();
                scored.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
                scored.into_iter().map(|(_, i)| i).collect()
            }
            _ => candidates.map(|(i, _)| i).collect(),
        };

        let index = select
            .and_then(|name| {
                self.visible
                    .iter()
                    .position(|&i| self.entries[i].name == name)
            })
            .or(if self.visible.is_empty() { None } else { Some(0) });
        self.state.select(index);
    }

    fn move_selection(&mut self, delta: isize) {
        let len = self.visible.len();
        if len == 0 {
            return;
        }
        let current = self.state.selected().unwrap_or(0) as isize;
        let next = (current + delta).clamp(0, len as isize - 1);
        self.state.select(Some(next as usize));
    }

    fn activate_selected(&mut self) {
        let Some(entry) = self.selected().cloned() else {
            return;
        };
        if entry.path.is_dir() {
            self.change_dir(entry.path, None);
        } else if let Err(err) = open::that_detached(&entry.path) {
            self.status = Some(format!("failed to open {}: {err}", entry.name));
        } else {
            self.status = Some(format!("opened {}", entry.name));
        }
    }

    fn go_parent(&mut self) {
        let Some(parent) = self.cwd.parent().map(Path::to_path_buf) else {
            return;
        };
        let from = self
            .cwd
            .file_name()
            .map(|n| n.to_string_lossy().into_owned());
        self.change_dir(parent, from.as_deref());
    }

    pub fn handle_key(&mut self, key: KeyEvent) {
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
            self.should_quit = true;
            return;
        }
        self.status = None;

        if self.search.is_some() {
            match key.code {
                KeyCode::Esc => {
                    let current = self.selected().map(|e| e.name.clone());
                    self.search = None;
                    self.refresh_visible(current.as_deref());
                }
                KeyCode::Enter => self.activate_selected(),
                KeyCode::Up => self.move_selection(-1),
                KeyCode::Down => self.move_selection(1),
                KeyCode::Backspace => {
                    if let Some(query) = self.search.as_mut() {
                        query.pop();
                    }
                    self.refresh_visible(None);
                }
                KeyCode::Char(c) => {
                    if let Some(query) = self.search.as_mut() {
                        query.push(c);
                    }
                    self.refresh_visible(None);
                }
                _ => {}
            }
            return;
        }

        match key.code {
            KeyCode::Char('q') | KeyCode::Esc => self.should_quit = true,
            KeyCode::Up | KeyCode::Char('k') => self.move_selection(-1),
            KeyCode::Down | KeyCode::Char('j') => self.move_selection(1),
            KeyCode::PageUp => self.move_selection(-10),
            KeyCode::PageDown => self.move_selection(10),
            KeyCode::Home | KeyCode::Char('g') => self.move_selection(isize::MIN / 2),
            KeyCode::End | KeyCode::Char('G') => self.move_selection(isize::MAX / 2),
            KeyCode::Enter | KeyCode::Right | KeyCode::Char('l') => self.activate_selected(),
            KeyCode::Backspace | KeyCode::Left | KeyCode::Char('h') => self.go_parent(),
            KeyCode::Char('.') => {
                self.show_hidden = !self.show_hidden;
                let current = self.selected().map(|e| e.name.clone());
                self.refresh_visible(current.as_deref());
            }
            KeyCode::Char('/') => {
                self.search = Some(String::new());
                self.refresh_visible(None);
            }
            _ => {}
        }
    }
}

/// Read a directory, sorted with folders first, then case-insensitively by name.
fn read_entries(dir: &Path) -> io::Result<Vec<Entry>> {
    let mut entries: Vec<Entry> = fs::read_dir(dir)?
        .filter_map(Result::ok)
        .map(|de| {
            let path = de.path();
            let size = fs::metadata(&path)
                .ok()
                .filter(|m| m.is_file())
                .map(|m| m.len());
            Entry {
                name: de.file_name().to_string_lossy().into_owned(),
                path,
                size,
            }
        })
        .collect();

    entries.sort_by_cached_key(|e| (!e.path.is_dir(), e.name.to_lowercase()));
    Ok(entries)
}
