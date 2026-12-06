use std::{
    env, fs, io,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use fuzzy_matcher::{FuzzyMatcher, skim::SkimMatcherV2};
use ratatui::{
    crossterm::event::{KeyCode, KeyEvent, KeyModifiers},
    widgets::{ListState, TableState},
};

use crate::{
    bookmarks::Bookmarks,
    config::Config,
    devices::{self, Device},
};

/// Keystrokes closer together than this extend the jump-to prefix.
const JUMP_TIMEOUT: Duration = Duration::from_millis(1000);

#[derive(Debug, Clone, Copy)]
pub enum Action {
    Find,
    Devices,
    Bookmark,
    RemoveBookmark,
    Quit,
}

impl Action {
    pub fn label(self) -> &'static str {
        match self {
            Action::Find => "Find",
            Action::Devices => "Devices",
            Action::Bookmark => "Add Bookmark",
            Action::RemoveBookmark => "Remove bookmark",
            Action::Quit => "Quit",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MenuKind {
    Actions,
    Bookmarks,
    Devices,
    /// Yes/No prompt before unmounting `App::pending_unmount`.
    ConfirmUnmount,
}

/// Entries of the unmount confirmation menu; the first is selected by default.
pub const CONFIRM_CHOICES: [&str; 2] = ["No", "Yes"];

pub struct Menu {
    pub kind: MenuKind,
    pub state: ListState,
}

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
    /// `Some` while a popup menu is open.
    pub menu: Option<Menu>,
    bookmarks: Bookmarks,
    /// Removable devices, as listed when the devices menu was last opened.
    devices: Vec<Device>,
    /// Device awaiting confirmation in the `ConfirmUnmount` menu.
    pub pending_unmount: Option<Device>,
    pub should_quit: bool,
    matcher: SkimMatcherV2,
    /// Prefix typed so far for jump-to, and when its last key arrived.
    jump: String,
    last_jump: Option<Instant>,
}

impl App {
    pub fn new() -> Self {
        let (config, config_error) = Config::load();
        let (bookmarks, bookmarks_error) = Bookmarks::load();
        let home = env::home_dir().unwrap_or_else(|| PathBuf::from("/"));
        let mut app = App {
            cwd: home.clone(),
            entries: Vec::new(),
            visible: Vec::new(),
            state: TableState::default(),
            show_hidden: config.show_hidden,
            search: None,
            status: None,
            menu: None,
            bookmarks,
            devices: Vec::new(),
            pending_unmount: None,
            should_quit: false,
            matcher: SkimMatcherV2::default(),
            jump: String::new(),
            last_jump: None,
        };
        app.change_dir(home, None);
        if let Some(err) = config_error.or(bookmarks_error) {
            app.status = Some(err);
        }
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

    /// Extend the jump-to prefix with `c` (or start a new one if the last
    /// key was too long ago) and return the lowercased prefix.
    fn jump_prefix(&mut self, c: char) -> String {
        let now = Instant::now();
        if self
            .last_jump
            .is_none_or(|t| now.duration_since(t) > JUMP_TIMEOUT)
        {
            self.jump.clear();
        }
        self.last_jump = Some(now);
        self.jump.extend(c.to_lowercase());
        self.jump.clone()
    }

    /// Select the first entry whose name starts with the jump-to prefix.
    fn jump_to(&mut self, c: char) {
        let prefix = self.jump_prefix(c);
        if let Some(index) = (0..self.visible.len())
            .position(|i| self.entry(i).name.to_lowercase().starts_with(&prefix))
        {
            self.state.select(Some(index));
        }
    }

    /// Entries of the actions menu, which depend on whether the current
    /// folder is already bookmarked.
    pub fn actions(&self) -> Vec<Action> {
        let bookmark = if self.bookmarks.contains(&self.cwd) {
            Action::RemoveBookmark
        } else {
            Action::Bookmark
        };
        vec![Action::Find, Action::Devices, bookmark, Action::Quit]
    }

    pub fn bookmarks(&self) -> &[PathBuf] {
        self.bookmarks.paths()
    }

    pub fn devices(&self) -> &[Device] {
        &self.devices
    }

    fn open_menu(&mut self, kind: MenuKind) {
        if kind == MenuKind::Bookmarks && self.bookmarks.paths().is_empty() {
            self.status = Some("no bookmarks".to_string());
            return;
        }
        if kind == MenuKind::Devices {
            match devices::list() {
                Ok(list) if list.is_empty() => {
                    self.status = Some("no removable devices".to_string());
                    return;
                }
                Ok(list) => self.devices = list,
                Err(err) => {
                    self.status = Some(format!("failed to list devices: {err}"));
                    return;
                }
            }
        }
        self.menu = Some(Menu {
            kind,
            state: ListState::default().with_selected(Some(0)),
        });
    }

    fn open_search(&mut self) {
        self.search = Some(String::new());
        self.refresh_visible(None);
    }

    fn run_action(&mut self, action: Action) {
        match action {
            Action::Find => self.open_search(),
            Action::Devices => self.open_menu(MenuKind::Devices),
            Action::Bookmark => {
                let result = self.bookmarks.add(self.cwd.clone());
                self.report_bookmark_save(result, "bookmarked");
            }
            Action::RemoveBookmark => {
                let result = self.bookmarks.remove(&self.cwd.clone());
                self.report_bookmark_save(result, "removed bookmark");
            }
            Action::Quit => self.should_quit = true,
        }
    }

    fn report_bookmark_save(&mut self, result: io::Result<()>, done: &str) {
        self.status = Some(match result {
            Ok(()) => format!("{done} {}", self.cwd.display()),
            Err(err) => format!("failed to save bookmarks: {err}"),
        });
    }

    /// Mount `device`, or ask for confirmation before unmounting it.
    fn toggle_mount(&mut self, device: Device) {
        if device.is_mounted() {
            self.pending_unmount = Some(device);
            self.open_menu(MenuKind::ConfirmUnmount);
            return;
        }
        self.status = Some(match devices::mount(&device) {
            Ok(message) => message,
            Err(err) => format!("failed to mount {}: {err}", device.name()),
        });
    }

    fn unmount(&mut self, device: Device) {
        match devices::unmount(&device) {
            Ok(message) => {
                // Leave the folder that just disappeared.
                if let Some(mountpoint) = &device.mountpoint
                    && self.cwd.starts_with(mountpoint)
                {
                    let home = env::home_dir().unwrap_or_else(|| PathBuf::from("/"));
                    self.change_dir(home, None);
                }
                self.status = Some(message);
            }
            Err(err) => self.status = Some(format!("failed to unmount {}: {err}", device.name())),
        }
    }

    fn handle_menu_key(&mut self, key: KeyEvent) {
        let Some(kind) = self.menu.as_ref().map(|m| m.kind) else {
            return;
        };
        let len = match kind {
            MenuKind::Actions => self.actions().len(),
            MenuKind::Bookmarks => self.bookmarks.paths().len(),
            MenuKind::Devices => self.devices.len(),
            MenuKind::ConfirmUnmount => CONFIRM_CHOICES.len(),
        };
        let Some(menu) = self.menu.as_mut() else {
            return;
        };
        match key.code {
            KeyCode::Esc => {
                self.menu = None;
                self.pending_unmount = None;
            }
            KeyCode::Up => menu.state.select_previous(),
            KeyCode::Down => menu.state.select_next(),
            KeyCode::Enter => {
                let index = menu.state.selected().unwrap_or(0).min(len - 1);
                self.menu = None;
                match kind {
                    MenuKind::Actions => self.run_action(self.actions()[index]),
                    MenuKind::Bookmarks => {
                        let path = self.bookmarks.paths()[index].clone();
                        self.change_dir(path, None);
                    }
                    MenuKind::Devices => self.toggle_mount(self.devices[index].clone()),
                    MenuKind::ConfirmUnmount => {
                        if let Some(device) = self.pending_unmount.take()
                            && CONFIRM_CHOICES[index] == "Yes"
                        {
                            self.unmount(device);
                        }
                    }
                }
            }
            KeyCode::Char(c) if kind == MenuKind::Bookmarks && is_jump_key(c, key.modifiers) => {
                let prefix = self.jump_prefix(c);
                let found = self
                    .bookmarks
                    .paths()
                    .iter()
                    .position(|p| bookmark_name(p).to_lowercase().starts_with(&prefix));
                if let (Some(index), Some(menu)) = (found, self.menu.as_mut()) {
                    menu.state.select(Some(index));
                }
            }
            _ => {}
        }
    }

    pub fn handle_key(&mut self, key: KeyEvent) {
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
            self.should_quit = true;
            return;
        }
        self.status = None;

        if self.menu.is_some() {
            self.handle_menu_key(key);
            return;
        }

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
            KeyCode::Esc => self.should_quit = true,
            KeyCode::Char('b') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.open_menu(MenuKind::Bookmarks)
            }
            KeyCode::Char('d') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.open_menu(MenuKind::Devices)
            }
            KeyCode::Up => self.move_selection(-1),
            KeyCode::Down => self.move_selection(1),
            KeyCode::PageUp => self.move_selection(-10),
            KeyCode::PageDown => self.move_selection(10),
            KeyCode::Home => self.move_selection(isize::MIN / 2),
            KeyCode::End => self.move_selection(isize::MAX / 2),
            KeyCode::Enter | KeyCode::Right => self.activate_selected(),
            KeyCode::Backspace | KeyCode::Left => self.go_parent(),
            KeyCode::Char(c) if is_jump_key(c, key.modifiers) => self.jump_to(c),
            KeyCode::Char('.') => {
                self.show_hidden = !self.show_hidden;
                let current = self.selected().map(|e| e.name.clone());
                self.refresh_visible(current.as_deref());
            }
            KeyCode::Char('/') => self.open_menu(MenuKind::Actions),
            _ => {}
        }
    }
}

/// Whether `c` should extend the jump-to prefix rather than act as a shortcut.
fn is_jump_key(c: char, modifiers: KeyModifiers) -> bool {
    c.is_alphanumeric() && !modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
}

/// The name a bookmark is matched by: its folder name, or the whole path for `/`.
fn bookmark_name(path: &Path) -> String {
    path.file_name()
        .unwrap_or(path.as_os_str())
        .to_string_lossy()
        .into_owned()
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
