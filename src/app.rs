use std::{
    collections::HashSet,
    env, fs,
    hash::Hash,
    io,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use fuzzy_matcher::{FuzzyMatcher, skim::SkimMatcherV2};
use ratatui::{
    crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind},
    layout::{Position, Rect},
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

/// Clicks on the same row closer together than this make a double-click.
const DOUBLE_CLICK: Duration = Duration::from_millis(400);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Paste,
    Cut,
    Copy,
    Delete,
    Duplicate,
    Rename,
    Find,
    Goto,
    Locations,
    Trash,
    /// Run a shell in the current folder.
    Terminal,
    Bookmark,
    RemoveBookmark,
    /// Unmount the highlighted device.
    Unmount,
    /// Put the targeted trash items back.
    Restore,
    /// Delete the targeted trash items for good.
    Purge,
    EmptyTrash,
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
            Action::Locations => "Locations",
            Action::Trash => "Trash",
            Action::Terminal => "Open terminal here",
            Action::Bookmark => "Add Bookmark",
            Action::RemoveBookmark => "Remove bookmark",
            Action::Unmount => "Unmount",
            Action::Restore => "Restore",
            Action::Purge => "Delete permanently",
            Action::EmptyTrash => "Empty trash",
            Action::Quit => "Quit",
        }
    }
}

/// How letter keys are read in the folder view.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// Letters are shortcuts.
    Normal,
    /// Letters jump to the first entry starting with what was typed.
    Interactive,
}

impl Mode {
    pub fn label(self) -> &'static str {
        match self {
            Mode::Normal => "NORMAL",
            Mode::Interactive => "INTERACTIVE",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MenuKind {
    Actions,
    /// Yes/No prompt before unmounting `App::pending_unmount`.
    ConfirmUnmount,
    /// Yes/No prompt before trashing `App::pending_delete`.
    ConfirmDelete,
    /// Yes/No prompt before permanently deleting `App::pending_purge`.
    ConfirmPurge,
    /// Yes/No prompt before emptying the trash.
    ConfirmEmpty,
    /// Yes/No prompt before bookmarking the current folder.
    ConfirmBookmark,
}

/// A program that takes over the terminal until it exits.
pub enum Handover {
    /// Open this text file in the terminal editor.
    Edit(PathBuf),
    /// Run an interactive shell in this folder.
    Shell(PathBuf),
}

/// Entries of the confirmation menus; the first is selected by default.
pub const CONFIRM_CHOICES: [&str; 2] = ["No", "Yes"];

pub struct Menu {
    pub kind: MenuKind,
    pub state: ListState,
}

/// Where a menu was last drawn, for mouse clicks.
pub struct MenuLayout {
    pub area: Rect,
    /// The menu item on each row inside the border, from the top; `None`
    /// for separators.
    pub rows: Vec<Option<usize>>,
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

/// The trash screen, shown in place of the current folder.
pub struct TrashView {
    /// Trash contents, as listed when the screen was last refreshed.
    pub items: Vec<TrashItem>,
    pub state: TableState,
    /// Ids of the items marked with space.
    marked: HashSet<String>,
}

impl TrashView {
    pub fn is_marked(&self, item: &TrashItem) -> bool {
        self.marked.contains(&item.id)
    }

    fn toggle_mark(&mut self) {
        let Some(id) = self.state.selected().map(|i| self.items[i].id.clone()) else {
            return;
        };
        if !self.marked.remove(&id) {
            self.marked.insert(id);
        }
    }

    /// Move the selection by `delta`, marking as described in `extend_marks`.
    fn extend_mark(&mut self, delta: isize) {
        let from = self.state.selected();
        let to = step(&mut self.state, self.items.len(), delta);
        if let (Some(from), Some(to)) = (from, to) {
            let (from, to) = (self.items[from].id.clone(), self.items[to].id.clone());
            extend_marks(&mut self.marked, from, to);
        }
    }

    /// Mark every item, or unmark them all if they already are.
    fn toggle_mark_all(&mut self) {
        if self.items.iter().all(|t| self.marked.contains(&t.id)) {
            self.marked.clear();
        } else {
            self.marked = self.items.iter().map(|t| t.id.clone()).collect();
        }
    }

    /// Items the trash actions apply to: the marked items, or the selected
    /// item when nothing is marked.
    fn targets(&self) -> Vec<TrashItem> {
        let marked: Vec<TrashItem> = self
            .items
            .iter()
            .filter(|t| self.is_marked(t))
            .cloned()
            .collect();
        if marked.is_empty() {
            self.state
                .selected()
                .map(|i| self.items[i].clone())
                .into_iter()
                .collect()
        } else {
            marked
        }
    }
}

#[derive(Debug, Clone)]
pub struct Entry {
    pub name: String,
    pub path: PathBuf,
    /// Whether this is a folder (or a link to one), as of the last read.
    pub is_dir: bool,
    /// Size in bytes; `None` for anything that isn't a file (or a link to one).
    pub size: Option<u64>,
}

impl Entry {
    pub fn is_hidden(&self) -> bool {
        self.name.starts_with('.')
    }

    /// Display name, with a trailing `/` for folders (including links to folders).
    pub fn display_name(&self) -> String {
        if self.is_dir {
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
    pub mode: Mode,
    pub show_hidden: bool,
    /// `Some` while the search bar is open.
    pub search: Option<String>,
    pub status: Option<String>,
    /// `Some` while a popup menu is open.
    pub menu: Option<Menu>,
    bookmarks: Bookmarks,
    /// Removable devices, as listed when the locations sidebar last took focus.
    devices: Vec<Device>,
    /// Whether the locations sidebar is shown.
    pub show_sidebar: bool,
    /// Whether keys go to the locations sidebar rather than the folder.
    pub sidebar_focused: bool,
    /// Selected location: an index into bookmarks, then devices.
    pub sidebar_state: ListState,
    /// Folder of the location last opened from the sidebar: a bookmark or a
    /// device's mount point.
    opened_location: Option<PathBuf>,
    /// Device awaiting confirmation in the `ConfirmUnmount` menu.
    pub pending_unmount: Option<Device>,
    /// Entries awaiting confirmation in the `ConfirmDelete` menu.
    pub pending_delete: Vec<PathBuf>,
    /// `Some` while the trash screen is shown.
    pub trash: Option<TrashView>,
    /// Trash items awaiting confirmation in the `ConfirmPurge` menu.
    pub pending_purge: Vec<TrashItem>,
    /// Entries of the current folder marked with space.
    marked: HashSet<PathBuf>,
    pub mark_color: Color,
    clipboard: Option<Clipboard>,
    /// `Some` while the duplicate or rename prompt is open.
    pub name_prompt: Option<NamePrompt>,
    /// `Some` while the goto prompt is open.
    pub goto: Option<GotoPrompt>,
    /// A program the main loop should hand the terminal to.
    pub handover: Option<Handover>,
    pub should_quit: bool,
    /// Where the folder or trash table was last drawn, for mouse clicks.
    pub body_area: Rect,
    /// Where the open menu was last drawn.
    pub menu_layout: Option<MenuLayout>,
    /// Where the locations sidebar was last drawn.
    pub sidebar_layout: Option<MenuLayout>,
    /// Where each breadcrumb of the header was last drawn, and the folder it
    /// leads to.
    pub crumbs: Vec<(Rect, PathBuf)>,
    /// Time and row of the last left click, to detect double-clicks.
    last_click: Option<(Instant, usize)>,
    matcher: SkimMatcherV2,
    /// Prefix typed so far for jump-to, and when its last key arrived.
    jump: String,
    last_jump: Option<Instant>,
}

impl App {
    pub fn new() -> Self {
        let config = Config::default();
        let (bookmarks, bookmarks_error) = Bookmarks::load();
        let home = env::home_dir().unwrap_or_else(|| PathBuf::from("/"));
        let mut app = App {
            cwd: home.clone(),
            entries: Vec::new(),
            visible: Vec::new(),
            state: TableState::default(),
            mode: Mode::Normal,
            show_hidden: config.show_hidden,
            search: None,
            status: None,
            menu: None,
            bookmarks,
            devices: Vec::new(),
            show_sidebar: true,
            sidebar_focused: false,
            sidebar_state: ListState::default().with_selected(Some(0)),
            opened_location: None,
            pending_unmount: None,
            pending_delete: Vec::new(),
            trash: None,
            pending_purge: Vec::new(),
            marked: HashSet::new(),
            mark_color: config.mark_color,
            clipboard: None,
            name_prompt: None,
            goto: None,
            handover: None,
            should_quit: false,
            body_area: Rect::default(),
            menu_layout: None,
            sidebar_layout: None,
            crumbs: Vec::new(),
            last_click: None,
            matcher: SkimMatcherV2::default(),
            jump: String::new(),
            last_jump: None,
        };
        app.change_dir(home, None);
        app.refresh_devices();
        if let Some(err) = bookmarks_error {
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

    /// Move the selection by `delta`, marking as described in `extend_marks`.
    fn extend_mark(&mut self, delta: isize) {
        let from = self.state.selected();
        let to = step(&mut self.state, self.visible.len(), delta);
        if let (Some(from), Some(to)) = (from, to) {
            let (from, to) = (self.entry(from).path.clone(), self.entry(to).path.clone());
            extend_marks(&mut self.marked, from, to);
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
                let mut scored: Vec<(_, usize)> = candidates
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
        step(&mut self.state, self.visible.len(), delta);
    }

    fn activate_selected(&mut self) {
        let Some(entry) = self.selected().cloned() else {
            return;
        };
        if entry.is_dir {
            self.change_dir(entry.path, None);
        } else if ops::is_text(&entry.path) {
            self.handover = Some(Handover::Edit(entry.path));
        } else if let Err(err) = open::that_detached(&entry.path) {
            self.status = Some(format!("failed to open {}: {err}", entry.name));
        } else {
            self.status = Some(format!("opened {}", entry.name));
        }
    }

    /// Report how `handover` went and re-read the folder, since the program
    /// may have changed or created files.
    pub fn finish_handover(&mut self, handover: &Handover, result: io::Result<()>) {
        match handover {
            Handover::Edit(path) => {
                let name = path.file_name().map(|n| n.to_string_lossy().into_owned());
                let shown = name.as_deref().unwrap_or_default();
                self.status = Some(match result {
                    Ok(()) => format!("edited {shown}"),
                    Err(err) => format!("failed to edit {shown}: {err}"),
                });
                self.reload(name.as_deref());
            }
            Handover::Shell(_) => {
                if let Err(err) = result {
                    self.status = Some(format!("failed to open shell: {err}"));
                }
                self.reload(None);
            }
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
        let mut device = Vec::new();
        if self.highlighted_device().is_some_and(Device::is_mounted) {
            device.push(Action::Unmount);
        }
        if let Some(view) = &self.trash {
            let mut items = Vec::new();
            if !view.targets().is_empty() {
                items.extend([Action::Restore, Action::Purge]);
            }
            let mut empty = Vec::new();
            if !view.items.is_empty() {
                empty.push(Action::EmptyTrash);
            }
            return [items, empty, device, vec![Action::Quit]]
                .into_iter()
                .filter(|group| !group.is_empty())
                .collect();
        }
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
            vec![Action::Locations, Action::Trash],
            vec![Action::Terminal, bookmark],
            device,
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

    /// Number of entries in the locations sidebar: bookmarks, then devices.
    fn locations_len(&self) -> usize {
        self.bookmarks.paths().len() + self.devices.len()
    }

    /// Re-list removable devices. Bookmarks are still offered when devices
    /// can't be listed.
    fn refresh_devices(&mut self) {
        match devices::list() {
            Ok(list) => self.devices = list,
            Err(err) => {
                self.devices.clear();
                self.status = Some(format!("failed to list devices: {err}"));
            }
        }
        self.clamp_sidebar();
    }

    /// Keep the sidebar selection on a location after the list shrinks.
    fn clamp_sidebar(&mut self) {
        let last = self.locations_len().saturating_sub(1);
        let index = self.sidebar_state.selected().unwrap_or(0).min(last);
        self.sidebar_state.select(Some(index));
    }

    /// Move focus to the sidebar, refreshing its devices, or back to the folder.
    fn toggle_focus(&mut self) {
        self.sidebar_focused = !self.sidebar_focused;
        if self.sidebar_focused {
            self.refresh_devices();
        }
    }

    /// Hide the sidebar, or show and focus it.
    fn toggle_sidebar(&mut self) {
        self.show_sidebar = !self.show_sidebar;
        self.sidebar_focused = false;
        if self.show_sidebar {
            self.toggle_focus();
        }
    }

    /// Folder a location leads to: the bookmark, or the device's mount point.
    fn location_dir(&self, index: usize) -> Option<&Path> {
        match self.bookmarks.paths().get(index) {
            Some(path) => Some(path),
            None => self
                .devices
                .get(index - self.bookmarks.paths().len())?
                .mountpoint
                .as_deref(),
        }
    }

    /// Location highlighted in the sidebar: the selection while the sidebar
    /// has focus, otherwise the location last opened while the current
    /// folder is still inside it.
    pub fn highlighted_location(&self) -> Option<usize> {
        if self.sidebar_focused {
            return self.sidebar_state.selected();
        }
        let opened = self
            .opened_location
            .as_ref()
            .filter(|dir| self.trash.is_none() && self.cwd.starts_with(dir))?;
        (0..self.locations_len()).find(|&i| self.location_dir(i) == Some(opened.as_path()))
    }

    /// Device highlighted in the sidebar, if a device is.
    fn highlighted_device(&self) -> Option<&Device> {
        let index = self.highlighted_location()?;
        self.devices
            .get(index.checked_sub(self.bookmarks.paths().len())?)
    }

    /// Open the selected location: change to a bookmark or a mounted
    /// device's folder, with focus back on the folder, or mount a device.
    fn open_location(&mut self) {
        let Some(index) = self.sidebar_state.selected() else {
            return;
        };
        if let Some(dir) = self.location_dir(index).map(Path::to_path_buf) {
            self.trash = None;
            self.sidebar_focused = false;
            self.opened_location = Some(dir.clone());
            self.change_dir(dir, None);
        } else if let Some(device) = self.devices.get(index - self.bookmarks.paths().len()) {
            self.mount(device.clone());
        }
    }

    /// Select the first location whose name starts with the jump-to prefix.
    fn sidebar_jump(&mut self, c: char) {
        let prefix = self.jump_prefix(c);
        let found = self
            .bookmarks
            .paths()
            .iter()
            .map(|p| bookmark_name(p))
            .chain(self.devices.iter().map(|d| d.name().to_string()))
            .position(|name| name.to_lowercase().starts_with(&prefix));
        if found.is_some() {
            self.sidebar_state.select(found);
        }
    }

    fn move_sidebar_selection(&mut self, delta: isize) {
        let len = self.locations_len();
        if len == 0 {
            return;
        }
        let current = self.sidebar_state.selected().unwrap_or(0) as isize;
        let next = (current + delta).clamp(0, len as isize - 1) as usize;
        self.sidebar_state.select(Some(next));
    }

    fn handle_sidebar_key(&mut self, code: KeyCode) {
        match code {
            KeyCode::Esc => self.sidebar_focused = false,
            KeyCode::Up => self.move_sidebar_selection(-1),
            KeyCode::Down => self.move_sidebar_selection(1),
            KeyCode::Home => self.move_sidebar_selection(isize::MIN / 2),
            KeyCode::End => self.move_sidebar_selection(isize::MAX / 2),
            KeyCode::Enter | KeyCode::Right => self.open_location(),
            KeyCode::Char('/') => self.open_menu(MenuKind::Actions),
            _ => {}
        }
    }

    fn open_menu(&mut self, kind: MenuKind) {
        self.menu = Some(Menu {
            kind,
            state: ListState::default().with_selected(Some(0)),
        });
    }

    /// Show the trash screen, or refresh it while keeping the selected row.
    fn open_trash(&mut self) {
        let index = self
            .trash
            .as_ref()
            .and_then(|t| t.state.selected())
            .unwrap_or(0);
        match trash::list() {
            Ok(items) => {
                let selected = items.len().checked_sub(1).map(|last| index.min(last));
                self.trash = Some(TrashView {
                    items,
                    state: TableState::default().with_selected(selected),
                    marked: HashSet::new(),
                });
            }
            Err(err) => self.status = Some(format!("failed to list trash: {err}")),
        }
    }

    fn open_search(&mut self) {
        self.sidebar_focused = false;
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
                        ops::duplicate_name(&entry.name, entry.is_dir),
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
            Action::Locations => self.toggle_sidebar(),
            Action::Trash => self.open_trash(),
            Action::Terminal => self.handover = Some(Handover::Shell(self.cwd.clone())),
            Action::Bookmark => {
                let result = self.bookmarks.add(self.cwd.clone());
                self.report_bookmark_save(result, "bookmarked");
            }
            Action::RemoveBookmark => {
                let result = self.bookmarks.remove(&self.cwd.clone());
                self.report_bookmark_save(result, "removed bookmark");
            }
            Action::Unmount => {
                self.pending_unmount = self.highlighted_device().cloned();
                self.open_menu(MenuKind::ConfirmUnmount);
            }
            Action::Restore => {
                let items = self.trash.as_ref().map(TrashView::targets);
                self.restore(items.unwrap_or_default());
            }
            Action::Purge => {
                self.pending_purge = self
                    .trash
                    .as_ref()
                    .map(TrashView::targets)
                    .unwrap_or_default();
                self.open_menu(MenuKind::ConfirmPurge);
            }
            Action::EmptyTrash => self.open_menu(MenuKind::ConfirmEmpty),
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

    /// Move trash `items` back where they came from.
    fn restore(&mut self, items: Vec<TrashItem>) {
        let failed: Vec<String> = items
            .iter()
            .filter_map(|item| {
                trash::restore(item)
                    .err()
                    .map(|err| format!("{}: {err}", item.display_name()))
            })
            .collect();
        // Restored entries may land in the current folder.
        self.reload(None);
        self.open_trash();
        let done = format!("restored {}", count(items.len() - failed.len()));
        self.status = Some(summary(done, &failed));
    }

    /// Delete trash `items` for good.
    fn purge(&mut self, items: Vec<TrashItem>) {
        let failed: Vec<String> = items
            .iter()
            .filter_map(|item| {
                trash::purge(item)
                    .err()
                    .map(|err| format!("{}: {err}", item.display_name()))
            })
            .collect();
        self.open_trash();
        let done = format!("permanently deleted {}", count(items.len() - failed.len()));
        self.status = Some(summary(done, &failed));
    }

    fn empty_trash(&mut self) {
        let result = trash::empty();
        self.open_trash();
        self.status = Some(match result {
            Ok(()) => "emptied trash".to_string(),
            Err(err) => format!("failed to empty trash: {err}"),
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
        self.clamp_sidebar();
        self.status = Some(match result {
            Ok(()) => format!("{done} {}", self.cwd.display()),
            Err(err) => format!("failed to save bookmarks: {err}"),
        });
    }

    fn mount(&mut self, device: Device) {
        let message = match devices::mount(&device) {
            Ok(message) => message,
            Err(err) => format!("failed to mount {}: {err}", device.name()),
        };
        self.refresh_devices();
        self.status = Some(message);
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
        let status = self.status.take();
        self.refresh_devices();
        self.status = status.or(self.status.take());
    }

    fn handle_menu_key(&mut self, key: KeyEvent) {
        let Some(kind) = self.menu.as_ref().map(|m| m.kind) else {
            return;
        };
        let len = match kind {
            MenuKind::Actions => self.actions().len(),
            MenuKind::ConfirmUnmount
            | MenuKind::ConfirmDelete
            | MenuKind::ConfirmPurge
            | MenuKind::ConfirmEmpty
            | MenuKind::ConfirmBookmark => CONFIRM_CHOICES.len(),
        };
        let Some(menu) = self.menu.as_mut() else {
            return;
        };
        match key.code {
            KeyCode::Esc => {
                self.menu = None;
                self.pending_unmount = None;
                self.pending_delete.clear();
                self.pending_purge.clear();
            }
            KeyCode::Up => menu.state.select_previous(),
            // Clamped here because menus with separators are drawn from a copy of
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
                    MenuKind::ConfirmPurge => {
                        let items = std::mem::take(&mut self.pending_purge);
                        if CONFIRM_CHOICES[index] == "Yes" {
                            self.purge(items);
                        }
                    }
                    MenuKind::ConfirmEmpty => {
                        if CONFIRM_CHOICES[index] == "Yes" {
                            self.empty_trash();
                        }
                    }
                    MenuKind::ConfirmBookmark => {
                        if CONFIRM_CHOICES[index] == "Yes" {
                            self.run_action(Action::Bookmark);
                        }
                    }
                }
            }
            _ => {}
        }
    }

    fn handle_trash_key(&mut self, key: KeyEvent) {
        let Some(view) = self.trash.as_mut() else {
            return;
        };
        let len = view.items.len();
        match key.code {
            KeyCode::Esc | KeyCode::Backspace | KeyCode::Left => self.trash = None,
            KeyCode::Char('a') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                view.toggle_mark_all()
            }
            KeyCode::Up if key.modifiers.contains(KeyModifiers::SHIFT) => view.extend_mark(-1),
            KeyCode::Down if key.modifiers.contains(KeyModifiers::SHIFT) => view.extend_mark(1),
            KeyCode::Up => _ = step(&mut view.state, len, -1),
            KeyCode::Down => _ = step(&mut view.state, len, 1),
            KeyCode::PageUp => _ = step(&mut view.state, len, -10),
            KeyCode::PageDown => _ = step(&mut view.state, len, 10),
            KeyCode::Home => _ = step(&mut view.state, len, isize::MIN / 2),
            KeyCode::End => _ = step(&mut view.state, len, isize::MAX / 2),
            KeyCode::Char(' ') => view.toggle_mark(),
            KeyCode::Delete if !view.targets().is_empty() => self.run_action(Action::Purge),
            KeyCode::Char('/') => self.open_menu(MenuKind::Actions),
            _ => {}
        }
    }

    /// Scrolling moves the selection; a left click selects a row and a
    /// double-click opens it; a right click selects a row and opens the
    /// actions menu. A click on a breadcrumb opens its folder, and a click on
    /// a location opens it. In menus a click runs the clicked item, and a
    /// click outside closes the menu.
    pub fn handle_mouse(&mut self, mouse: MouseEvent) {
        let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
        let position = Position::new(mouse.column, mouse.row);
        // Prompts only take keys.
        if self.name_prompt.is_some() || self.goto.is_some() {
            return;
        }

        if self.menu.is_some() {
            match mouse.kind {
                MouseEventKind::ScrollUp => self.handle_menu_key(key(KeyCode::Up)),
                MouseEventKind::ScrollDown => self.handle_menu_key(key(KeyCode::Down)),
                MouseEventKind::Down(_) => {
                    self.status = None;
                    let Some(layout) = &self.menu_layout else {
                        return;
                    };
                    if !layout.area.contains(position) {
                        self.handle_menu_key(key(KeyCode::Esc));
                        return;
                    }
                    let row = (mouse.row as usize).checked_sub(layout.area.y as usize + 1);
                    if let Some(index) = row.and_then(|r| layout.rows.get(r).copied().flatten())
                        && let Some(menu) = self.menu.as_mut()
                    {
                        menu.state.select(Some(index));
                        self.handle_menu_key(key(KeyCode::Enter));
                    }
                }
                _ => {}
            }
            return;
        }

        if mouse.kind == MouseEventKind::Down(MouseButton::Left)
            && let Some((_, dir)) = self.crumbs.iter().find(|(area, _)| area.contains(position))
        {
            self.status = None;
            let dir = dir.clone();
            // Select the folder on the way back to where we were.
            let select = self
                .cwd
                .strip_prefix(&dir)
                .ok()
                .and_then(|rest| rest.components().next())
                .map(|c| c.as_os_str().to_string_lossy().into_owned());
            self.change_dir(dir, select.as_deref());
            return;
        }

        if let Some(layout) = &self.sidebar_layout
            && layout.area.contains(position)
        {
            let row = (mouse.row as usize).checked_sub(layout.area.y as usize + 1);
            let index = row.and_then(|r| layout.rows.get(r).copied().flatten());
            match mouse.kind {
                MouseEventKind::ScrollUp => self.move_sidebar_selection(-1),
                MouseEventKind::ScrollDown => self.move_sidebar_selection(1),
                MouseEventKind::Down(MouseButton::Left) => {
                    self.status = None;
                    self.sidebar_focused = true;
                    if index.is_some() {
                        self.sidebar_state.select(index);
                        self.open_location();
                    }
                }
                _ => {}
            }
            return;
        }

        let (state, len) = match self.trash.as_mut() {
            Some(view) => (&mut view.state, view.items.len()),
            None => (&mut self.state, self.visible.len()),
        };
        let hit = self
            .body_area
            .contains(position)
            .then(|| state.offset() + (mouse.row - self.body_area.y) as usize);
        let hit = hit.filter(|&i| i < len);
        match mouse.kind {
            MouseEventKind::ScrollUp => _ = step(state, len, -1),
            MouseEventKind::ScrollDown => _ = step(state, len, 1),
            MouseEventKind::Down(button) => {
                self.status = None;
                self.sidebar_focused = false;
                let Some(index) = hit else {
                    return;
                };
                state.select(Some(index));
                match button {
                    MouseButton::Left => {
                        let now = Instant::now();
                        let double = self.last_click.is_some_and(|(t, i)| {
                            i == index && now.duration_since(t) <= DOUBLE_CLICK
                        });
                        self.last_click = if double { None } else { Some((now, index)) };
                        if double && self.trash.is_none() {
                            self.activate_selected();
                        }
                    }
                    MouseButton::Right => self.open_menu(MenuKind::Actions),
                    MouseButton::Middle => {}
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

        // The search bar keeps focus on the folder while it is open.
        if key.code == KeyCode::Tab && self.show_sidebar && self.search.is_none() {
            self.toggle_focus();
            return;
        }

        if self.trash.is_some() && !self.sidebar_focused {
            self.handle_trash_key(key);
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

        let plain = !key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
        match (self.mode, key.code) {
            (Mode::Interactive, KeyCode::Esc) => self.mode = Mode::Normal,
            (Mode::Interactive, KeyCode::Char(c))
                if plain && (c.is_alphanumeric() || c == '.' || c == '-') =>
            {
                if self.sidebar_focused {
                    self.sidebar_jump(c)
                } else {
                    self.jump_to(c)
                }
            }
            (Mode::Normal, KeyCode::Char(c)) if plain && self.handle_shortcut(c) => {}
            (_, code) if self.sidebar_focused => self.handle_sidebar_key(code),
            (_, code) => self.handle_folder_key(code, key.modifiers),
        }
    }

    /// Run the normal-mode shortcut bound to `c`; returns whether there is one.
    fn handle_shortcut(&mut self, c: char) -> bool {
        match c {
            'q' => self.should_quit = true,
            'i' => self.mode = Mode::Interactive,
            '.' => {
                self.show_hidden = !self.show_hidden;
                let current = self.selected().map(|e| e.name.clone());
                self.refresh_visible(current.as_deref());
            }
            'l' => self.run_action(Action::Locations),
            'f' => self.run_action(Action::Find),
            'g' => self.run_action(Action::Goto),
            't' => self.run_action(Action::Trash),
            'b' => {
                if self.actions().contains(&Action::Bookmark) {
                    self.open_menu(MenuKind::ConfirmBookmark);
                }
            }
            'x' => self.run_offered(Action::Cut),
            'c' => self.run_offered(Action::Copy),
            'p' => self.run_offered(Action::Paste),
            _ => return false,
        }
        true
    }

    /// Key that runs `action` in the view the actions menu was opened from,
    /// if there is one.
    pub fn shortcut(&self, action: Action) -> Option<&'static str> {
        if self.trash.is_some() && !self.sidebar_focused {
            return (action == Action::Purge).then_some("Del");
        }
        let letter = match action {
            Action::Quit => "q",
            Action::Locations => "l",
            Action::Find => "f",
            Action::Goto => "g",
            Action::Trash => "t",
            Action::Bookmark => "b",
            Action::Cut => "x",
            Action::Copy => "c",
            Action::Paste => "p",
            _ => "",
        };
        if !letter.is_empty() && self.mode == Mode::Normal {
            return Some(letter);
        }
        // Function keys and Delete only reach the folder view.
        if self.sidebar_focused {
            return None;
        }
        match action {
            Action::Delete => Some("Del"),
            Action::Rename => Some("F2"),
            Action::Terminal => Some("F4"),
            _ => None,
        }
    }

    /// Run `action` if the actions menu currently offers it.
    fn run_offered(&mut self, action: Action) {
        if self.actions().contains(&action) {
            self.run_action(action);
        }
    }

    /// Keys of the folder view shared by both modes.
    fn handle_folder_key(&mut self, code: KeyCode, modifiers: KeyModifiers) {
        match code {
            KeyCode::Char('a') if modifiers.contains(KeyModifiers::CONTROL) => {
                self.toggle_mark_all()
            }
            KeyCode::Up if modifiers.contains(KeyModifiers::SHIFT) => self.extend_mark(-1),
            KeyCode::Down if modifiers.contains(KeyModifiers::SHIFT) => self.extend_mark(1),
            KeyCode::Up => self.move_selection(-1),
            KeyCode::Down => self.move_selection(1),
            KeyCode::PageUp => self.move_selection(-10),
            KeyCode::PageDown => self.move_selection(10),
            KeyCode::Home => self.move_selection(isize::MIN / 2),
            KeyCode::End => self.move_selection(isize::MAX / 2),
            KeyCode::Enter | KeyCode::Right => self.activate_selected(),
            KeyCode::Backspace | KeyCode::Left => self.go_parent(),
            KeyCode::Char(' ') => self.toggle_mark(),
            KeyCode::Delete if !self.targets().is_empty() => self.run_action(Action::Delete),
            KeyCode::F(2) => self.run_offered(Action::Rename),
            KeyCode::F(4) => self.run_action(Action::Terminal),
            KeyCode::Char('/') => self.open_menu(MenuKind::Actions),
            _ => {}
        }
    }
}

/// Move the selection of a table with `len` rows by `delta`, staying in
/// bounds, and return the new selection.
fn step(state: &mut TableState, len: usize, delta: isize) -> Option<usize> {
    if len == 0 {
        return None;
    }
    let current = state.selected().unwrap_or(0) as isize;
    let next = (current + delta).clamp(0, len as isize - 1) as usize;
    state.select(Some(next));
    Some(next)
}

/// Update marks for a shift+arrow move of the selection from `from` to `to`.
/// Moving onto a marked entry unmarks the one left behind, so retracing a
/// range shrinks it and running over marked entries clears them; otherwise
/// both entries are marked.
fn extend_marks<K: Eq + Hash>(marked: &mut HashSet<K>, from: K, to: K) {
    if from != to && marked.contains(&to) {
        marked.remove(&from);
    } else {
        marked.insert(from);
        marked.insert(to);
    }
}

/// `done`, followed by how many failed and the first failure if any did.
fn summary(done: String, failed: &[String]) -> String {
    match failed.first() {
        None => done,
        Some(err) => format!("{done}, {} failed: {err}", failed.len()),
    }
}

/// `1 item`, `3 items`.
fn count(n: usize) -> String {
    format!("{n} item{}", if n == 1 { "" } else { "s" })
}

/// The name a bookmark is shown and matched by: its folder name, or the
/// whole path for `/`.
pub fn bookmark_name(path: &Path) -> String {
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
            let meta = fs::metadata(&path).ok();
            Entry {
                name: de.file_name().to_string_lossy().into_owned(),
                path,
                is_dir: meta.as_ref().is_some_and(|m| m.is_dir()),
                size: meta.filter(|m| m.is_file()).map(|m| m.len()),
            }
        })
        .collect();

    entries.sort_by_cached_key(|e| (!e.is_dir, e.name.to_lowercase()));
    Ok(entries)
}
