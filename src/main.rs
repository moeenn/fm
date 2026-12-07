mod app;
mod bookmarks;
mod config;
mod devices;
mod goto;
mod ops;
mod trash;
mod ui;

use std::io;

use ratatui::{
    DefaultTerminal,
    crossterm::{
        event::{self, Event, KeyEventKind},
        style,
    },
};

use app::App;

fn main() -> io::Result<()> {
    // With NO_COLOR set, crossterm emits every colour change as a full SGR
    // reset, which also clears the reverse attribute used for selection.
    style::force_color_output(true);
    let mut terminal = ratatui::init();
    let result = run(&mut terminal);
    ratatui::restore();
    result
}

fn run(terminal: &mut DefaultTerminal) -> io::Result<()> {
    let mut app = App::new();
    while !app.should_quit {
        terminal.draw(|frame| ui::draw(frame, &mut app))?;
        if let Event::Key(key) = event::read()?
            && key.kind == KeyEventKind::Press
        {
            app.handle_key(key);
        }
    }
    Ok(())
}
