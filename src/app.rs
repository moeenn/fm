use std::{
    collections::HashSet,
    env, fs, io,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use fuzzy_matcher::{FuzzyMatcher, skim::SkimMatcherV2};
use ratatui::{
    crossterm::event::{KeyCode, KeyEvent, KeyModifiers},
    style::Color,
    widgets::{ListState, TableState},
};

use crate::{
    bookmarks::Bookmarks,
    config::Config,
    devices::{self, Device},
    goto, ops,
    trash::{self, TrashItem},
};

/// Keystrokes closer together than this extend the jump-to prefix.
const JUMP_TIMEOUT: Duration = Duration::from_millis(1000);

#[derive(Debug, Clone, Copy)]
pub enum Action {
    Paste,
    Cut,
    Copy,
    Delete,
    Duplicate,
    Rename,
    Find,
    Goto,
    Devices,
    Trash,
    Bookmark,
    RemoveBookmark,
    Quit,
}

impl Action {
    pub fn label(self) -> &'static str {
        match self {
            Action::Paste => "Paste",
            Action::Cut => "Cut",
            Action::Copy => "Copy",
            Action::Delete => "Delete",
            Action::Duplicate => "Duplicate",
            Action::Rename => "Rename",
            Action::Find => "Find",
            Action::Goto => "Goto",
            Action::Devices => "Devices",
            Action::Trash => "Trash",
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
    /// Yes/No prompt before trashing `App::pending_delete`.
    ConfirmDelete,
    Trash,
    /// What to do with `App::pending_trash`.
    TrashItem,
}

/// Entries of the confirmation menus; the first is selected by default.
pub const CONFIRM_CHOICES: [&str; 2] = ["No", "Yes"];

/// Entries of the `TrashItem` menu.
pub const TRASH_ITEM_CHOICES: [&str; 2] = ["Restore", "Delete permanently"];

pub struct Menu {
    pub kind: MenuKind,
    pub state: ListState,
}

/// Entries cut or copied, waiting to be pasted.
pub struct Clipboard {
    pub paths: Vec<PathBuf>,
    /// Folder the entries were taken from; pasting is not offered there.
    pub source: PathBuf,
    pub cut: bool,
}

/// A single-line text field.
pub struct TextInput {
    pub text: String,
    /// Cursor position in `text`, in characters.
    pub cursor: usize,
}

impl TextInput {
    /// A field holding `text`, with the cursor at its end.
    fn new(text: String) -> Self {
        let cursor = text.chars().count();
        TextInput { text, cursor }
    }

    /// Byte offset in `text` of the character at `cursor`.
    fn byte_index(&self) -> usize {
        self.text
            .char_indices()
            .nth(self.cursor)
            .map_or(self.text.len(), |(i, _)| i)
    }

    /// Apply a cursor movement or edit; returns whether `text` changed.
    fn edit(&mut self, code: KeyCode) -> bool {
        match code {
            KeyCode::Left => self.cursor = self.cursor.saturating_sub(1),
            KeyCode::Right => self.cursor = (self.cursor + 1).min(self.text.chars().count()),
            KeyCode::Backspace if self.cursor > 0 => {
                self.cursor -= 1;
                let index = self.byte_index();
                self.text.remove(index);
                return true;
            }
            KeyCode::Char(c) => {
                let index = self.byte_index();
                self.text.insert(index, c);
                self.cursor += 1;
                return true;
            }
            _ => {}
        }
        false
    }
}

/// The new-name prompt of the duplicate and rename actions.
pub struct NamePrompt {
    pub source: PathBuf,
    pub name: TextInput,
    /// Rename `source` instead of duplicating it.
    pub rename: bool,
}

impl NamePrompt {
    fn new(source: PathBuf, name: String, rename: bool) -> Self {
        NamePrompt {
            source,
            name: TextInput::new(name),
            rename,
        }
    }
}

/// The path prompt of the goto action.
pub struct GotoPrompt {
    pub input: TextInput,
    /// Completions of `input`, cycled through with tab.
    suggestions: Vec<String>,
    /// Index into `suggestions` of the one offered.
    current: usize,
}

impl GotoPrompt {
    fn new(text: String, cwd: &Path) -> Self {
        GotoPrompt {
            suggestions: goto::suggestions(&text, cwd),
            input: TextInput::new(text),
            current: 0,
        }
    }

    /// The part of the offered suggestion past the typed text, shown after
    /// the cursor while it sits at the end of the input.
    pub fn completion(&self) -> Option<&str> {
        let suggestion = self.suggestions.get(self.current)?;
        let typed = self.input.text.chars().count();
        if self.input.cursor < typed {
            return None;
        }
        suggestion
            .char_indices()
            .nth(typed)
            .map(|(i, _)| &suggestion[i..])
    }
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
    /// Entries awaiting confirmation in the `ConfirmDelete` menu.
    pub pending_delete: Vec<PathBuf>,
    /// Trash contents, as listed when the trash menu was last opened.
    trash: Vec<TrashItem>,
    /// Trash item awaiting a choice in the `TrashItem` menu.
    pub pending_trash: Option<TrashItem>,
    /// Entries of the current folder marked with space.
    marked: HashSet<PathBuf>,
    pub highlight_color: Color,
    clipboard: Option<Clipboard>,
    /// `Some` while the duplicate or rename prompt is open.
    pub name_prompt: Option<NamePrompt>,
    /// `Some` while the goto prompt is open.
    pub goto: Option<GotoPrompt>,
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
            pending_delete: Vec::new(),
            trash: Vec::new(),
            pending_trash: None,
            marked: HashSet::new(),
            highlight_color: config.highlight_color,
            clipboard: None,
            name_prompt: None,
            goto: None,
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

    pub fn is_marked(&self, entry: &Entry) -> bool {
        self.marked.contains(&entry.path)
    }

    fn toggle_mark(&mut self) {
        let Some(path) = self.selected().map(|e| e.path.clone()) else {
            return;
        };
        if !self.marked.remove(&path) {
            self.marked.insert(path);
        }
    }

    /// Mark every visible entry, or unmark them all if they already are.
    fn toggle_mark_all(&mut self) {
        let paths: Vec<PathBuf> = (0..self.visible.len())
            .map(|i| self.entry(i).path.clone())
            .collect();
        if paths.iter().all(|p| self.marked.contains(p)) {
            for path in &paths {
                self.marked.remove(path);
            }
        } else {
            self.marked.extend(paths);
        }
    }

    /// Entries the file actions apply to: the visible marked entries, or the
    /// selected entry when nothing is marked.
    fn targets(&self) -> Vec<&Entry> {
        let marked: Vec<&Entry> = (0..self.visible.len())
            .map(|i| self.entry(i))
            .filter(|e| self.is_marked(e))
            .collect();
        if marked.is_empty() {
            self.selected().into_iter().collect()
        } else {
            marked
        }
    }

    /// Navigate to `dir`, optionally pre-selecting the entry named `select`.
    fn change_dir(&mut self, dir: PathBuf, select: Option<&str>) {
        match read_entries(&dir) {
            Ok(entries) => {
                self.cwd = dir;
                self.entries = entries;
                self.marked.clear();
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
                    .filter_map(|(i, e)| self.matcher.fuzzy_match(&e.name, query).map(|s| (s, i)))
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
            .or(if self.visible.is_empty() {
                None
            } else {
                Some(0)
            });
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

    /// Entries of the actions menu in separated groups, which depend on the
    /// clipboard, on how many entries are targeted and on whether the
    /// current folder is already bookmarked. No group is empty.
    pub fn action_groups(&self) -> Vec<Vec<Action>> {
        let targets = self.targets().len();
        let mut clipboard = Vec::new();
        if targets > 0 {
            clipboard.extend([Action::Cut, Action::Copy]);
        }
        if self
            .clipboard
            .as_ref()
            .is_some_and(|c| c.source != self.cwd)
        {
            clipboard.push(Action::Paste);
        }
        let mut edit = Vec::new();
        if targets > 0 {
            edit.push(Action::Delete);
        }
        if targets == 1 {
            edit.push(Action::Duplicate);
        }
        if targets == 1 && self.marked.is_empty() {
            edit.push(Action::Rename);
        }
        let bookmark = if self.bookmarks.contains(&self.cwd) {
            Action::RemoveBookmark
        } else {
            Action::Bookmark
        };
        [
            clipboard,
            edit,
            vec![Action::Find, Action::Goto],
            vec![Action::Devices, Action::Trash],
            vec![bookmark],
            vec![Action::Quit],
        ]
        .into_iter()
        .filter(|group| !group.is_empty())
        .collect()
    }

    /// Entries of the actions menu, without separators.
    pub fn actions(&self) -> Vec<Action> {
        self.action_groups().into_iter().flatten().collect()
    }

    pub fn bookmarks(&self) -> &[PathBuf] {
        self.bookmarks.paths()
    }

    pub fn devices(&self) -> &[Device] {
        &self.devices
    }

    pub fn trash(&self) -> &[TrashItem] {
        &self.trash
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
        if kind == MenuKind::Trash {
            match trash::list() {
                Ok(list) if list.is_empty() => {
                    self.status = Some("trash is empty".to_string());
                    return;
                }
                Ok(list) => self.trash = list,
                Err(err) => {
                    self.status = Some(format!("failed to list trash: {err}"));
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
            Action::Paste => self.paste(),
            Action::Cut | Action::Copy => {
                let cut = matches!(action, Action::Cut);
                let paths: Vec<PathBuf> = self.targets().iter().map(|e| e.path.clone()).collect();
                self.status = Some(format!(
                    "{} {}",
                    if cut { "cut" } else { "copied" },
                    count(paths.len())
                ));
                self.clipboard = Some(Clipboard {
                    paths,
                    source: self.cwd.clone(),
                    cut,
                });
                self.marked.clear();
            }
            Action::Delete => {
                self.pending_delete = self.targets().iter().map(|e| e.path.clone()).collect();
                self.open_menu(MenuKind::ConfirmDelete);
            }
            Action::Duplicate => {
                if let Some(entry) = self.targets().first() {
                    self.name_prompt = Some(NamePrompt::new(
                        entry.path.clone(),
                        ops::duplicate_name(&entry.name, entry.path.is_dir()),
                        false,
                    ));
                }
            }
            Action::Rename => {
                if let Some(entry) = self.selected() {
                    self.name_prompt = Some(NamePrompt::new(
                        entry.path.clone(),
                        entry.name.clone(),
                        true,
                    ));
                }
            }
            Action::Find => self.open_search(),
            Action::Goto => self.goto = Some(GotoPrompt::new(String::new(), &self.cwd)),
            Action::Devices => self.open_menu(MenuKind::Devices),
            Action::Trash => self.open_menu(MenuKind::Trash),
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

    /// Re-read the current folder, selecting `select` or else keeping the
    /// current selection.
    fn reload(&mut self, select: Option<&str>) {
        let current = self.selected().map(|e| e.name.clone());
        self.change_dir(self.cwd.clone(), select.or(current.as_deref()));
    }

    fn paste(&mut self) {
        let Some(clipboard) = self.clipboard.take() else {
            return;
        };
        let mut done = 0;
        let mut failed = Vec::new();
        let mut last = None;
        for path in &clipboard.paths {
            match ops::paste(path, &self.cwd, clipboard.cut) {
                Ok(dst) => {
                    done += 1;
                    last = dst.file_name().map(|n| n.to_string_lossy().into_owned());
                }
                Err(err) => failed.push(format!("{}: {err}", path.display())),
            }
        }
        // A cut can only be pasted once; a copy stays available.
        if !clipboard.cut {
            self.clipboard = Some(clipboard);
        }
        self.reload(last.as_deref());
        self.status = Some(match failed.first() {
            None => format!("pasted {}", count(done)),
            Some(err) => format!("pasted {}, {} failed: {err}", count(done), failed.len()),
        });
    }

    fn delete(&mut self, paths: Vec<PathBuf>) {
        let mut done = 0;
        let mut failed = Vec::new();
        for path in &paths {
            match trash::trash(path) {
                Ok(()) => done += 1,
                Err(err) => failed.push(format!("{}: {err}", path.display())),
            }
        }
        self.reload(None);
        self.status = Some(match failed.first() {
            None => format!("moved {} to trash", count(done)),
            Some(err) => format!(
                "moved {} to trash, {} failed: {err}",
                count(done),
                failed.len()
            ),
        });
    }

    /// Restore or permanently delete `item`, then return to the trash menu.
    fn handle_trash_item(&mut self, item: TrashItem, choice: &str) {
        let name = item.display_name();
        let restore = choice == "Restore";
        let result = if restore {
            trash::restore(&item)
        } else {
            trash::purge(&item)
        };
        self.reload(None);
        self.open_menu(MenuKind::Trash);
        self.status = Some(match result {
            Ok(()) if restore => format!("restored {}", item.original.display()),
            Ok(()) => format!("permanently deleted {name}"),
            Err(err) => format!("failed to {} {name}: {err}", choice.to_lowercase()),
        });
    }

    fn handle_name_prompt_key(&mut self, key: KeyEvent) {
        let Some(prompt) = self.name_prompt.as_mut() else {
            return;
        };
        match key.code {
            KeyCode::Esc => self.name_prompt = None,
            KeyCode::Enter => {
                let name = prompt.name.text.trim().to_string();
                if name.is_empty() || name == "." || name == ".." || name.contains('/') {
                    self.status = Some(format!("invalid name: {name:?}"));
                    return;
                }
                let dst = self.cwd.join(&name);
                // Keeping the current name closes the rename prompt without changes.
                if prompt.rename && dst == prompt.source {
                    self.name_prompt = None;
                    return;
                }
                if fs::symlink_metadata(&dst).is_ok() {
                    self.status = Some(format!("{name} already exists"));
                    return;
                }
                let source = prompt.source.clone();
                let rename = prompt.rename;
                self.name_prompt = None;
                let (result, verb) = if rename {
                    (ops::rename(&source, &dst), "renamed to")
                } else {
                    (ops::copy(&source, &dst), "duplicated as")
                };
                match result {
                    Ok(()) => {
                        self.reload(Some(&name));
                        self.status = Some(format!("{verb} {name}"));
                    }
                    Err(err) => {
                        self.reload(None);
                        let action = if rename { "rename" } else { "duplicate" };
                        self.status = Some(format!("failed to {action}: {err}"));
                    }
                }
            }
            code => {
                prompt.name.edit(code);
            }
        }
    }

    fn handle_goto_key(&mut self, key: KeyEvent) {
        let Some(prompt) = self.goto.as_mut() else {
            return;
        };
        match key.code {
            KeyCode::Esc => self.goto = None,
            KeyCode::Tab if prompt.suggestions.len() > 1 => {
                prompt.current = (prompt.current + 1) % prompt.suggestions.len();
            }
            // Accept the offered suggestion; tab does too when it is the only one.
            KeyCode::Tab if prompt.suggestions.len() == 1 => {
                let text = prompt.suggestions[0].clone();
                *prompt = GotoPrompt::new(text, &self.cwd);
            }
            KeyCode::Right if prompt.completion().is_some() => {
                let text = prompt.suggestions[prompt.current].clone();
                *prompt = GotoPrompt::new(text, &self.cwd);
            }
            KeyCode::Enter => {
                let text = prompt.input.text.trim().to_string();
                if text.is_empty() {
                    self.goto = None;
                    return;
                }
                let path = goto::resolve(&text, &self.cwd);
                if path.is_dir() {
                    self.goto = None;
                    self.change_dir(path, None);
                } else if let (true, Some(parent), Some(name)) =
                    (path.exists(), path.parent(), path.file_name())
                {
                    // A file opens its folder with the file selected.
                    let name = name.to_string_lossy().into_owned();
                    self.goto = None;
                    self.change_dir(parent.to_path_buf(), Some(&name));
                } else {
                    self.status = Some(format!("no such folder: {}", path.display()));
                }
            }
            code => {
                if prompt.input.edit(code) {
                    prompt.suggestions = goto::suggestions(&prompt.input.text, &self.cwd);
                    prompt.current = 0;
                }
            }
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
            MenuKind::ConfirmUnmount | MenuKind::ConfirmDelete => CONFIRM_CHOICES.len(),
            MenuKind::Trash => self.trash.len(),
            MenuKind::TrashItem => TRASH_ITEM_CHOICES.len(),
        };
        let Some(menu) = self.menu.as_mut() else {
            return;
        };
        match key.code {
            KeyCode::Esc => {
                self.menu = None;
                self.pending_unmount = None;
                self.pending_delete.clear();
                // Backing out of an item's options returns to the trash list.
                if self.pending_trash.take().is_some() {
                    self.open_menu(MenuKind::Trash);
                }
            }
            KeyCode::Up => menu.state.select_previous(),
            // Clamped here because the actions menu is drawn from a copy of
            // this state, which ratatui would otherwise clamp when rendering.
            KeyCode::Down if len > 0 => {
                let next = menu.state.selected().map_or(0, |i| (i + 1).min(len - 1));
                menu.state.select(Some(next));
            }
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
                    MenuKind::ConfirmDelete => {
                        let paths = std::mem::take(&mut self.pending_delete);
                        if CONFIRM_CHOICES[index] == "Yes" {
                            self.delete(paths);
                        }
                    }
                    MenuKind::Trash => {
                        self.pending_trash = Some(self.trash[index].clone());
                        self.open_menu(MenuKind::TrashItem);
                    }
                    MenuKind::TrashItem => {
                        if let Some(item) = self.pending_trash.take() {
                            self.handle_trash_item(item, TRASH_ITEM_CHOICES[index]);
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

        if self.name_prompt.is_some() {
            self.handle_name_prompt_key(key);
            return;
        }

        if self.goto.is_some() {
            self.handle_goto_key(key);
            return;
        }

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
            KeyCode::Char('a') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.toggle_mark_all()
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
            KeyCode::Char(' ') => {
                self.toggle_mark();
                self.move_selection(1);
            }
            KeyCode::Delete if !self.targets().is_empty() => self.run_action(Action::Delete),
            KeyCode::F(2) if self.marked.is_empty() => self.run_action(Action::Rename),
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

/// `1 item`, `3 items`.
fn count(n: usize) -> String {
    format!("{n} item{}", if n == 1 { "" } else { "s" })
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
