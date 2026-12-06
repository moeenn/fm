use std::path::{Component, Path};

use ratatui::{
    Frame,
    layout::{Constraint, Layout},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Cell, Paragraph, Row, Table},
};

use crate::app::App;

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
            "enter: open  backspace: up  .: hidden  /: search  q: quit",
            Style::new().add_modifier(Modifier::DIM),
        )),
    };
    frame.render_widget(Paragraph::new(footer_line), footer);
}

/// Render a path as `/ • home • user`.
fn breadcrumbs(path: &Path) -> String {
    let parts: Vec<String> = path
        .components()
        .map(|c| match c {
            Component::RootDir => "/".to_string(),
            other => other.as_os_str().to_string_lossy().into_owned(),
        })
        .collect();
    parts.join(" • ")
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
