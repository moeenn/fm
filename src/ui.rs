use std::{
    env,
    ops::Range,
    path::{Component, Path, PathBuf},
};

use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{
        Block, Borders, Cell, Clear, List, ListItem, ListState, Padding, Paragraph, Row, Table,
        TableState,
    },
};

use crate::app::{App, CONFIRM_CHOICES, MenuKind, MenuLayout, Mode, TrashView, bookmark_name};

/// Total width of the actions menu, borders included.
const ACTIONS_MENU_WIDTH: u16 = 60;

/// Colour of borders and separators.
const BORDER_COLOR: Color = Color::DarkGray;

/// Borders and separators: dark grey, dimmed further, to recede more than
/// dimmed text.
const BORDER: Style = Style::new().fg(BORDER_COLOR).add_modifier(Modifier::DIM);

/// Selected rows of tables, menus and the sidebar: the terminal's blue
/// behind text in the terminal's background colour. Terminals have no colour
/// name for their background, so blue text on the default background is
/// reversed. Marked rows stay bold when selected.
const SELECTION: Style = Style::new()
    .fg(Color::Blue)
    .bg(Color::Reset)
    .add_modifier(Modifier::REVERSED);

pub fn draw(frame: &mut Frame, app: &mut App) {
    let [main, footer] =
        Layout::vertical([Constraint::Fill(1), Constraint::Length(1)]).areas(frame.area());

    // The locations sidebar runs beside the folder, from the top down to the
    // footer; the header sits above the folder only.
    app.sidebar_layout = None;
    let main = if app.show_sidebar {
        let width = locations_width(app).min(main.width / 2);
        let [sidebar, main] =
            Layout::horizontal([Constraint::Length(width), Constraint::Fill(1)]).areas(main);
        draw_locations(frame, sidebar, app);
        main
    } else {
        main
    };
    let [header, body] = Layout::vertical([Constraint::Length(1), Constraint::Fill(1)]).areas(main);

    // The goto prompt takes the place of the breadcrumbs.
    app.crumbs.clear();
    let bold = Style::new().add_modifier(Modifier::BOLD);
    let (title, title_style) = if let Some(prompt) = &app.goto {
        const PREFIX: &str = "Go to: ";
        let cursor = 1 + PREFIX.chars().count() + prompt.input.cursor;
        frame.set_cursor_position((header.x + cursor as u16, header.y));
        let mut spans = vec![Span::raw(PREFIX), Span::raw(prompt.input.text.as_str())];
        if let Some(completion) = prompt.completion() {
            spans.push(Span::styled(
                completion,
                Style::new().add_modifier(Modifier::DIM),
            ));
        }
        (Line::from(spans), Style::new())
    } else if app.trash.is_some() {
        (Line::from("Trash"), bold)
    } else {
        let (line, crumbs) = breadcrumbs(&app.cwd);
        // Past the left padding; crumbs cut off at the right edge shrink.
        app.crumbs = crumbs
            .into_iter()
            .map(|(cols, dir)| {
                let x = header.x.saturating_add(1).saturating_add(cols.start);
                let area = Rect::new(x, header.y, cols.end - cols.start, 1);
                (area.intersection(header), dir)
            })
            .collect();
        (line, bold)
    };
    frame.render_widget(
        Paragraph::new(title)
            .style(title_style)
            .block(Block::new().padding(Padding::left(1))),
        header,
    );

    app.body_area = body;
    if let Some(view) = app.trash.as_mut() {
        draw_trash(frame, body, view, app.mark_color);
    } else {
        draw_entries(frame, body, app);
    }

    let hints = if app.goto.is_some() {
        "tab: next suggestion  right: accept suggestion  enter: go  esc: cancel"
    } else if app.trash.is_some() {
        "space: mark  ctrl+a: mark all  /: actions  del: delete permanently  esc: back"
    } else if app.sidebar_focused && app.mode == Mode::Interactive {
        "type: jump  enter: open  tab: folder  esc: normal mode"
    } else if app.sidebar_focused {
        "enter: open  tab: folder  i: interactive  l: hide locations  q: quit"
    } else if app.mode == Mode::Interactive {
        "type: jump  space: mark  ctrl+a: mark all  /: actions  tab: locations  esc: normal mode"
    } else {
        "i: interactive  space: mark  .: hidden  /: actions  tab: locations  f: find  g: goto  q: quit"
    };
    // The active mode leads the line, with a space before whatever follows.
    let mode = Span::styled(
        format!(" {} ", app.mode.label()),
        Style::new().add_modifier(Modifier::REVERSED | Modifier::BOLD),
    );
    let start = footer.x + mode.width() as u16 + 1;
    // The goto prompt owns the cursor while it is open.
    let search = app.search.as_ref().filter(|_| app.goto.is_none());
    let rest = match (search, &app.status) {
        (Some(query), _) => {
            frame.set_cursor_position((start + 1 + query.chars().count() as u16, footer.y));
            vec![Span::raw("/"), Span::raw(query.as_str())]
        }
        (None, Some(status)) => vec![Span::raw(status.as_str())],
        (None, None) => vec![Span::styled(
            hints,
            Style::new().add_modifier(Modifier::DIM),
        )],
    };
    let footer_line = Line::from(
        [mode, Span::raw(" ")]
            .into_iter()
            .chain(rest)
            .collect::<Vec<_>>(),
    );
    frame.render_widget(Paragraph::new(footer_line), footer);

    if let Some(prompt) = &app.name_prompt {
        let popup = body.centered(
            Constraint::Length(ACTIONS_MENU_WIDTH.min(body.width)),
            Constraint::Length(3),
        );
        frame.render_widget(Clear, popup);
        frame.render_widget(
            Paragraph::new(format!(" {}", prompt.name.text)).block(popup_block().title(
                if prompt.rename {
                    " Rename to "
                } else {
                    " Duplicate as "
                },
            )),
            popup,
        );
        let cursor = popup.x + 2 + prompt.name.cursor as u16;
        frame.set_cursor_position((cursor.min(popup.right().saturating_sub(2)), popup.y + 1));
        return;
    }

    let Some(kind) = app.menu.as_ref().map(|m| m.kind) else {
        return;
    };
    let selected = app.menu.as_ref().and_then(|m| m.state.selected());
    // The menu item shown on each line of the list; `None` for separators.
    let mut lines: Option<Vec<Option<usize>>> = None;
    let (title, items, width): (String, Vec<ListItem>, u16) = match kind {
        MenuKind::Actions => {
            let inner = ACTIONS_MENU_WIDTH.min(body.width).saturating_sub(2) as usize;
            let mut items = Vec::new();
            let mut indices = Vec::new();
            for (i, group) in app.action_groups().into_iter().enumerate() {
                if i > 0 {
                    items.push(separator(inner));
                    indices.push(None);
                }
                for action in group {
                    let index = indices.iter().flatten().count();
                    items.push(action_item(
                        action.label(),
                        app.shortcut(action),
                        inner,
                        selected == Some(index),
                    ));
                    indices.push(Some(index));
                }
            }
            lines = Some(indices);
            (" Actions ".to_string(), items, ACTIONS_MENU_WIDTH)
        }
        MenuKind::ConfirmUnmount => {
            let name = app
                .pending_unmount
                .as_ref()
                .map(|d| d.name())
                .unwrap_or_default();
            let items = CONFIRM_CHOICES
                .iter()
                .map(|c| ListItem::new(format!(" {c}")))
                .collect();
            (format!(" Unmount {name}? "), items, ACTIONS_MENU_WIDTH)
        }
        MenuKind::ConfirmDelete => {
            let what = match app.pending_delete.as_slice() {
                [path] => path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default(),
                paths => format!("{} items", paths.len()),
            };
            let items = CONFIRM_CHOICES
                .iter()
                .map(|c| ListItem::new(format!(" {c}")))
                .collect();
            (
                format!(" Move {what} to trash? "),
                items,
                ACTIONS_MENU_WIDTH,
            )
        }
        MenuKind::ConfirmPurge => {
            let what = match app.pending_purge.as_slice() {
                [item] => item.display_name(),
                items => format!("{} items", items.len()),
            };
            let items = CONFIRM_CHOICES
                .iter()
                .map(|c| ListItem::new(format!(" {c}")))
                .collect();
            (
                format!(" Permanently delete {what}? "),
                items,
                ACTIONS_MENU_WIDTH,
            )
        }
        MenuKind::ConfirmEmpty => {
            let items = CONFIRM_CHOICES
                .iter()
                .map(|c| ListItem::new(format!(" {c}")))
                .collect();
            (
                " Permanently delete everything in trash? ".to_string(),
                items,
                ACTIONS_MENU_WIDTH,
            )
        }
        MenuKind::ConfirmBookmark => {
            let items = CONFIRM_CHOICES
                .iter()
                .map(|c| ListItem::new(format!(" {c}")))
                .collect();
            (
                format!(" Bookmark {}? ", bookmark_name(&app.cwd)),
                items,
                ACTIONS_MENU_WIDTH,
            )
        }
    };
    let separated = lines.is_some();
    let lines = lines.unwrap_or_else(|| (0..items.len()).map(Some).collect());
    let (area, offset) = if separated {
        // The menu state indexes items; shift it past the separators above.
        let index = selected.unwrap_or(0);
        let line = lines.iter().position(|&l| l == Some(index));
        let mut state = ListState::default().with_selected(line);
        let area = draw_menu(frame, body, &title, items, width, &mut state);
        (area, state.offset())
    } else if let Some(menu) = app.menu.as_mut() {
        let area = draw_menu(frame, body, &title, items, width, &mut menu.state);
        (area, menu.state.offset())
    } else {
        return;
    };
    app.menu_layout = Some(MenuLayout {
        area,
        rows: lines.into_iter().skip(offset).collect(),
    });
}

/// Render the entries of the current folder.
fn draw_entries(frame: &mut Frame, body: Rect, app: &mut App) {
    let selected = app.state.selected();
    let (range, mut state) = scroll(&mut app.state, app.visible.len(), body.height);
    let rows = range.map(|i| {
        let entry = app.entry(i);
        let size = entry.size.map(human_size).unwrap_or_default();
        // Dimming the selected row's size would muddy the highlight.
        let size_style = if selected == Some(i) {
            Style::new()
        } else {
            Style::new().add_modifier(Modifier::DIM)
        };
        let row = Row::new([
            Cell::from(format!(" {}", entry.display_name())),
            Cell::from(Line::styled(format!("{size} "), size_style).right_aligned()),
        ]);
        // Reversed like the selection: the mark colour behind text in the
        // terminal's background colour. Marked rows stay bold when selected.
        if app.is_marked(entry) {
            row.style(
                Style::new()
                    .fg(app.mark_color)
                    .bg(Color::Reset)
                    .add_modifier(Modifier::BOLD | Modifier::REVERSED),
            )
        // Selected rows keep default colours so the highlight is consistent.
        } else if entry.is_hidden() && selected != Some(i) {
            row.style(Style::new().add_modifier(Modifier::DIM))
        } else {
            row
        }
    });
    let table = Table::new(rows, [Constraint::Fill(1), Constraint::Length(11)])
        .column_spacing(1)
        .row_highlight_style(SELECTION);
    frame.render_stateful_widget(table, body, &mut state);
}

/// Render the trash screen: name and original folder of each item.
fn draw_trash(frame: &mut Frame, body: Rect, view: &mut TrashView, mark_color: Color) {
    if view.items.is_empty() {
        frame.render_widget(
            Paragraph::new(" Trash is empty").style(Style::new().add_modifier(Modifier::DIM)),
            body,
        );
        return;
    }
    let selected = view.state.selected();
    let (range, mut state) = scroll(&mut view.state, view.items.len(), body.height);
    let rows = range.map(|i| (i, &view.items[i])).map(|(i, item)| {
        // Dimming the selected row's details would muddy the highlight.
        let detail_style = if selected == Some(i) {
            Style::new()
        } else {
            Style::new().add_modifier(Modifier::DIM)
        };
        let folder = item.original.parent().map(tilde).unwrap_or_default();
        let row = Row::new([
            Cell::from(format!(" {}", item.display_name())),
            Cell::from(Span::styled(folder, detail_style)),
        ]);
        // Reversed like the selection: the mark colour behind text in the
        // terminal's background colour. Marked rows stay bold when selected.
        if view.is_marked(item) {
            row.style(
                Style::new()
                    .fg(mark_color)
                    .bg(Color::Reset)
                    .add_modifier(Modifier::BOLD | Modifier::REVERSED),
            )
        } else {
            row
        }
    });
    let table = Table::new(rows, [Constraint::Fill(1), Constraint::Fill(1)])
        .column_spacing(2)
        .row_highlight_style(SELECTION);
    frame.render_stateful_widget(table, body, &mut state);
}

/// Scroll `state` so its selection shows in a table `height` rows tall, and
/// return the range of rows on screen with a state for rendering just those.
/// Building only the shown rows keeps large folders cheap to draw.
fn scroll(state: &mut TableState, len: usize, height: u16) -> (Range<usize>, TableState) {
    let height = usize::from(height).max(1);
    let mut offset = state.offset().min(len.saturating_sub(1));
    if let Some(selected) = state.selected() {
        offset = offset.clamp(selected.saturating_sub(height - 1), selected);
    }
    *state.offset_mut() = offset;
    let range = offset..len.min(offset + height);
    let shown = TableState::default().with_selected(state.selected().map(|i| i - offset));
    (range, shown)
}

/// A dimmed horizontal rule between groups of menu items.
fn separator(width: usize) -> ListItem<'static> {
    ListItem::new("─".repeat(width)).style(BORDER)
}

/// An actions menu entry `width` columns wide: its label, and its shortcut
/// dimmed on the right.
fn action_item(
    label: &str,
    shortcut: Option<&str>,
    width: usize,
    selected: bool,
) -> ListItem<'static> {
    let Some(shortcut) = shortcut else {
        return ListItem::new(format!(" {label}"));
    };
    let gap = width
        .saturating_sub(label.chars().count() + shortcut.chars().count() + 2)
        .max(2);
    // Selected items keep default colours so the highlight is consistent.
    let style = if selected {
        Style::new()
    } else {
        Style::new().add_modifier(Modifier::DIM)
    };
    ListItem::new(Line::from(vec![
        Span::raw(format!(" {label}{}", " ".repeat(gap))),
        Span::styled(shortcut.to_string(), style),
        Span::raw(" "),
    ]))
}

/// A bordered block for popups, with dimmed borders but not titles.
fn popup_block() -> Block<'static> {
    Block::bordered()
        .border_style(BORDER)
        .title_style(Style::new().remove_modifier(Modifier::DIM))
}

/// Render a menu as a bordered popup of `width` columns centred in `area`.
fn draw_menu(
    frame: &mut Frame,
    area: Rect,
    title: &str,
    items: Vec<ListItem>,
    width: u16,
    state: &mut ListState,
) -> Rect {
    let popup = area.centered(
        Constraint::Length(width.min(area.width)),
        Constraint::Length(items.len() as u16 + 2),
    );
    let list = List::new(items)
        .block(popup_block().title(title))
        .highlight_style(SELECTION);
    frame.render_widget(Clear, popup);
    frame.render_stateful_widget(list, popup, state);
    popup
}

/// Render the locations sidebar filling `area`, bordered only on its right
/// side. The selection is highlighted while the sidebar has focus, and the
/// opened location otherwise.
fn draw_locations(frame: &mut Frame, area: Rect, app: &mut App) {
    let selected = app.highlighted_location();
    let (bookmarks, devices) = location_labels(app);
    // Inside the right border.
    let inner = area.width.saturating_sub(1) as usize;
    let first_device = bookmarks.len();
    let mut items: Vec<ListItem> = bookmarks.into_iter().map(ListItem::new).collect();
    let mut lines: Vec<Option<usize>> = (0..items.len()).map(Some).collect();
    if !items.is_empty() && !devices.is_empty() {
        items.push(separator(inner));
        lines.push(None);
    }
    for (i, ((name, size), device)) in devices.into_iter().zip(app.devices()).enumerate() {
        let index = first_device + i;
        let gap = inner
            .saturating_sub(name.chars().count() + size.chars().count() + 1)
            .max(2);
        let dim = Style::new().add_modifier(Modifier::DIM);
        // Selected items keep default colours so the highlight is consistent.
        let size_style = if selected == Some(index) {
            Style::new()
        } else {
            dim
        };
        let label = Line::from(vec![
            Span::raw(format!("{name}{}", " ".repeat(gap))),
            Span::styled(size.to_string(), size_style),
            Span::raw(" "),
        ]);
        items.push(if device.is_mounted() || selected == Some(index) {
            ListItem::new(label)
        } else {
            ListItem::new(label).style(dim)
        });
        lines.push(Some(index));
    }

    // The sidebar state indexes locations; shift it past the separator.
    let line = selected.and_then(|index| lines.iter().position(|&l| l == Some(index)));
    let mut state = ListState::default().with_selected(line);
    let block = Block::new()
        .borders(Borders::RIGHT)
        .border_style(BORDER)
        .title_style(Style::new().add_modifier(Modifier::DIM))
        .title(" Locations ");
    let list = List::new(items).block(block).highlight_style(SELECTION);
    frame.render_stateful_widget(list, area, &mut state);
    app.sidebar_layout = Some(MenuLayout {
        area,
        rows: lines.into_iter().skip(state.offset()).collect(),
    });
}

/// Labels of the locations sidebar: bookmarks by folder name, and devices as a
/// name with its size.
fn location_labels(app: &App) -> (Vec<String>, Vec<(String, &str)>) {
    let bookmarks = app
        .bookmarks()
        .iter()
        .map(|p| format!(" {} ", bookmark_name(p)))
        .collect();
    let devices = app
        .devices()
        .iter()
        .map(|d| {
            let name = match d.label {
                Some(_) => format!(" {}  {}", d.name(), d.path),
                None => format!(" {}", d.name()),
            };
            (name, d.size.as_str())
        })
        .collect();
    (bookmarks, devices)
}

/// Width of the locations sidebar, right border included.
fn locations_width(app: &App) -> u16 {
    let (bookmarks, devices) = location_labels(app);
    // Devices: name, a gap of at least two columns, size, trailing space.
    let longest = bookmarks
        .iter()
        .map(|b| b.chars().count())
        .chain(
            devices
                .iter()
                .map(|(name, size)| name.chars().count() + 2 + size.chars().count() + 1),
        )
        .chain([" Locations ".len()])
        .max()
        .unwrap_or(0) as u16;
    // Room to spare past the longest label.
    longest * 13 / 10 + 1
}

/// Render a path with the home directory shortened to `~`.
fn tilde(path: &Path) -> String {
    match env::home_dir().and_then(|home| path.strip_prefix(home).ok().map(Path::to_path_buf)) {
        Some(rest) if rest.as_os_str().is_empty() => "~".to_string(),
        Some(rest) => format!("~/{}", rest.display()),
        None => path.display().to_string(),
    }
}

/// Render a path as `/ • home • user`, dimming everything but the last part.
/// Also returns the columns of each ancestor's part in the line, with the
/// folder it names.
fn breadcrumbs(path: &Path) -> (Line<'static>, Vec<(Range<u16>, PathBuf)>) {
    let dim = Style::new().add_modifier(Modifier::DIM);
    let mut dir = PathBuf::new();
    let mut parts: Vec<(String, PathBuf)> = path
        .components()
        .map(|c| {
            dir.push(c);
            let name = match c {
                Component::RootDir => "/".to_string(),
                other => other.as_os_str().to_string_lossy().into_owned(),
            };
            (name, dir.clone())
        })
        .collect();
    let current = parts.pop().map(|(name, _)| name).unwrap_or_default();
    let mut spans: Vec<Span> = Vec::new();
    let mut targets = Vec::new();
    let mut x: u16 = 0;
    for (part, dir) in parts {
        let span = Span::styled(part, dim);
        let end = x.saturating_add(span.width() as u16);
        targets.push((x..end, dir));
        let sep = Span::styled(" • ", dim);
        x = end.saturating_add(sep.width() as u16);
        spans.extend([span, sep]);
    }
    spans.push(Span::raw(current));
    (Line::from(spans), targets)
}

/// Format a byte count using binary units, e.g. `512 B`, `1.5 KiB`.
fn human_size(bytes: u64) -> String {
    const UNITS: [&str; 6] = ["KiB", "MiB", "GiB", "TiB", "PiB", "EiB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let mut size = bytes as f64 / 1024.0;
    let mut unit = 0;
    while size >= 1024.0 && unit < UNITS.len() - 1 {
        size /= 1024.0;
        unit += 1;
    }
    format!("{size:.1} {}", UNITS[unit])
}
