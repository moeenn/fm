use std::{
    env,
    ops::Range,
    path::{Component, Path},
};

use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{
        Block, Cell, Clear, List, ListItem, ListState, Padding, Paragraph, Row, Table, TableState,
    },
};

use crate::app::{App, CONFIRM_CHOICES, MenuKind, MenuLayout, TrashView};

/// Total width of the actions menu, borders included.
const ACTIONS_MENU_WIDTH: u16 = 60;

pub fn draw(frame: &mut Frame, app: &mut App) {
    let [header, body, footer] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Fill(1),
        Constraint::Length(1),
    ])
    .areas(frame.area());

    let title = match app.trash {
        Some(_) => Line::from("Trash"),
        None => breadcrumbs(&app.cwd),
    };
    frame.render_widget(
        Paragraph::new(title)
            .style(Style::new().add_modifier(Modifier::BOLD))
            .block(Block::new().padding(Padding::left(1))),
        header,
    );

    app.body_area = body;
    if let Some(view) = app.trash.as_mut() {
        draw_trash(frame, body, view, app.highlight_color);
    } else {
        draw_entries(frame, body, app);
    }

    let hints = if app.trash.is_some() {
        "space: mark  ctrl+a: mark all  /: actions  del: delete permanently  esc: back"
    } else {
        "space: mark  ctrl+a: mark all  ctrl+h: hidden  /: actions  ctrl+b: bookmarks  ctrl+d: devices  esc: quit"
    };
    let footer_line = match (&app.search, &app.status) {
        // Errors from the goto prompt show until the next key.
        (None, None) if let Some(prompt) = &app.goto => {
            const PREFIX: &str = "Go to: ";
            let cursor = PREFIX.chars().count() + prompt.input.cursor;
            frame.set_cursor_position((footer.x + cursor as u16, footer.y));
            let mut spans = vec![Span::raw(PREFIX), Span::raw(prompt.input.text.as_str())];
            if let Some(completion) = prompt.completion() {
                spans.push(Span::styled(
                    completion,
                    Style::new().add_modifier(Modifier::DIM),
                ));
            }
            Line::from(spans)
        }
        (Some(query), _) => {
            frame.set_cursor_position((footer.x + 1 + query.chars().count() as u16, footer.y));
            Line::from(vec![Span::raw("/"), Span::raw(query.as_str())])
        }
        (None, Some(status)) => Line::from(status.as_str()),
        (None, None) => Line::from(Span::styled(
            hints,
            Style::new().add_modifier(Modifier::DIM),
        )),
    };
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
                    items.push(
                        ListItem::new("─".repeat(inner))
                            .style(Style::new().add_modifier(Modifier::DIM)),
                    );
                    indices.push(None);
                }
                for action in group {
                    items.push(ListItem::new(format!(" {}", action.label())));
                    indices.push(Some(indices.iter().flatten().count()));
                }
            }
            lines = Some(indices);
            (" Actions ".to_string(), items, ACTIONS_MENU_WIDTH)
        }
        MenuKind::Bookmarks => {
            let labels: Vec<String> = app
                .bookmarks()
                .iter()
                .map(|p| format!(" {} ", tilde(p)))
                .collect();
            let longest = labels.iter().map(|i| i.chars().count()).max().unwrap_or(0) as u16;
            let items = labels.into_iter().map(ListItem::new).collect();
            (
                " Bookmarks ".to_string(),
                items,
                (longest + 2).max(ACTIONS_MENU_WIDTH),
            )
        }
        MenuKind::Devices => {
            let rows: Vec<(String, &str)> = app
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
            // Name, a gap of at least two columns, size, trailing space.
            let longest = rows
                .iter()
                .map(|(name, size)| name.chars().count() + 2 + size.chars().count() + 1)
                .max()
                .unwrap_or(0) as u16;
            let width = (longest + 2).max(ACTIONS_MENU_WIDTH);
            let inner = width.min(body.width).saturating_sub(2) as usize;
            let items = rows
                .into_iter()
                .zip(app.devices())
                .enumerate()
                .map(|(i, ((name, size), device))| {
                    let gap = inner
                        .saturating_sub(name.chars().count() + size.chars().count() + 1)
                        .max(2);
                    let label = format!("{name}{}{size} ", " ".repeat(gap));
                    // Selected items keep default colours so the inverted highlight is consistent.
                    if device.is_mounted() || selected == Some(i) {
                        ListItem::new(label)
                    } else {
                        ListItem::new(label).style(Style::new().add_modifier(Modifier::DIM))
                    }
                })
                .collect();
            (" Devices ".to_string(), items, width)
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
    };
    let lines = lines.unwrap_or_else(|| (0..items.len()).map(Some).collect());
    let (area, offset) = if kind == MenuKind::Actions {
        // The menu state indexes actions; shift it past the separators above.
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
        // Dimming the selected row's size would muddy the inverted highlight.
        let size_style = if selected == Some(i) {
            Style::new()
        } else {
            Style::new().add_modifier(Modifier::DIM)
        };
        let row = Row::new([
            Cell::from(format!(" {}", entry.display_name())),
            Cell::from(Line::styled(format!("{size} "), size_style).right_aligned()),
        ]);
        // Marked rows keep their colour when selected, so the inverted highlight shows it.
        if app.is_marked(entry) {
            row.style(
                Style::new()
                    .fg(app.highlight_color)
                    .add_modifier(Modifier::BOLD),
            )
        // Selected rows keep default colours so the inverted highlight is consistent.
        } else if entry.is_hidden() && selected != Some(i) {
            row.style(Style::new().add_modifier(Modifier::DIM))
        } else {
            row
        }
    });
    let table = Table::new(rows, [Constraint::Fill(1), Constraint::Length(11)])
        .column_spacing(1)
        .row_highlight_style(Style::new().add_modifier(Modifier::REVERSED));
    frame.render_stateful_widget(table, body, &mut state);
}

/// Render the trash screen: name and original folder of each item.
fn draw_trash(frame: &mut Frame, body: Rect, view: &mut TrashView, highlight_color: Color) {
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
        // Dimming the selected row's details would muddy the inverted highlight.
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
        // Marked rows keep their colour when selected, so the inverted highlight shows it.
        if view.is_marked(item) {
            row.style(
                Style::new()
                    .fg(highlight_color)
                    .add_modifier(Modifier::BOLD),
            )
        } else {
            row
        }
    });
    let table = Table::new(rows, [Constraint::Fill(1), Constraint::Fill(1)])
        .column_spacing(2)
        .row_highlight_style(Style::new().add_modifier(Modifier::REVERSED));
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

/// A bordered block for popups, with dimmed borders but not titles.
fn popup_block() -> Block<'static> {
    Block::bordered()
        .border_style(Style::new().add_modifier(Modifier::DIM))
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
        .highlight_style(Style::new().add_modifier(Modifier::REVERSED));
    frame.render_widget(Clear, popup);
    frame.render_stateful_widget(list, popup, state);
    popup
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
fn breadcrumbs(path: &Path) -> Line<'static> {
    let dim = Style::new().add_modifier(Modifier::DIM);
    let mut parts: Vec<String> = path
        .components()
        .map(|c| match c {
            Component::RootDir => "/".to_string(),
            other => other.as_os_str().to_string_lossy().into_owned(),
        })
        .collect();
    let current = parts.pop().unwrap_or_default();
    let mut spans: Vec<Span> = Vec::new();
    for part in parts {
        spans.push(Span::styled(part, dim));
        spans.push(Span::styled(" • ", dim));
    }
    spans.push(Span::raw(current));
    Line::from(spans)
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
