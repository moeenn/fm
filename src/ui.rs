use std::{
    env,
    path::{Component, Path},
};

use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Cell, Clear, List, ListState, Paragraph, Row, Table},
};

use crate::app::{App, MenuKind};

/// Total width of the actions menu, borders included.
const ACTIONS_MENU_WIDTH: u16 = 60;

pub fn draw(frame: &mut Frame, app: &mut App) {
    let [header, body, footer] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Fill(1),
        Constraint::Length(1),
    ])
    .areas(frame.area());

    frame.render_widget(
        Paragraph::new(breadcrumbs(&app.cwd)).style(Style::new().add_modifier(Modifier::BOLD)),
        header,
    );

    let selected = app.state.selected();
    let rows = (0..app.visible.len()).map(|i| {
        let entry = app.entry(i);
        let size = entry.size.map(human_size).unwrap_or_default();
        let row = Row::new([
            Cell::from(format!(" {}", entry.display_name())),
            Cell::from(Line::from(format!("{size} ")).right_aligned()),
        ]);
        // Selected rows keep default colours so the inverted highlight is consistent.
        if entry.is_hidden() && selected != Some(i) {
            row.style(Style::new().add_modifier(Modifier::DIM))
        } else {
            row
        }
    });
    let table = Table::new(rows, [Constraint::Fill(1), Constraint::Length(11)])
        .column_spacing(1)
        .row_highlight_style(Style::new().add_modifier(Modifier::REVERSED));
    frame.render_stateful_widget(table, body, &mut app.state);

    let footer_line = match (&app.search, &app.status) {
        (Some(query), _) => {
            frame.set_cursor_position((footer.x + 1 + query.chars().count() as u16, footer.y));
            Line::from(vec![Span::raw("/"), Span::raw(query.as_str())])
        }
        (None, Some(status)) => Line::from(status.as_str()),
        (None, None) => Line::from(Span::styled(
            "enter: open  backspace: up  .: hidden  /: actions  ctrl+b: bookmarks  esc: quit",
            Style::new().add_modifier(Modifier::DIM),
        )),
    };
    frame.render_widget(Paragraph::new(footer_line), footer);

    let Some(kind) = app.menu.as_ref().map(|m| m.kind) else {
        return;
    };
    let (title, items, width) = match kind {
        MenuKind::Actions => {
            let items: Vec<String> = app
                .actions()
                .into_iter()
                .map(|a| format!(" {}", a.label()))
                .collect();
            (" Actions ", items, ACTIONS_MENU_WIDTH)
        }
        MenuKind::Bookmarks => {
            let items: Vec<String> = app
                .bookmarks()
                .iter()
                .map(|p| format!(" {} ", tilde(p)))
                .collect();
            let longest = items.iter().map(|i| i.chars().count()).max().unwrap_or(0) as u16;
            (" Bookmarks ", items, (longest + 2).max(ACTIONS_MENU_WIDTH))
        }
    };
    if let Some(menu) = app.menu.as_mut() {
        draw_menu(frame, body, title, items, width, &mut menu.state);
    }
}

/// Render a menu as a bordered popup of `width` columns centred in `area`.
fn draw_menu(
    frame: &mut Frame,
    area: Rect,
    title: &str,
    items: Vec<String>,
    width: u16,
    state: &mut ListState,
) {
    let popup = area.centered(
        Constraint::Length(width.min(area.width)),
        Constraint::Length(items.len() as u16 + 2),
    );
    let list = List::new(items)
        .block(Block::bordered().title(title))
        .highlight_style(Style::new().add_modifier(Modifier::REVERSED));
    frame.render_widget(Clear, popup);
    frame.render_stateful_widget(list, popup, state);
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
