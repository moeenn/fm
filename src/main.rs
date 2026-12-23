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
        event::{self, DisableMouseCapture, EnableMouseCapture, Event, KeyEventKind},
        execute, style,
    },
};

use app::{App, Handover};

fn main() -> io::Result<()> {
    // With NO_COLOR set, crossterm emits every colour change as a full SGR
    // reset, which also clears the reverse attribute used for selection.
    style::force_color_output(true);
    let mut terminal = ratatui::init();
    let result = execute!(io::stdout(), EnableMouseCapture).and_then(|()| run(&mut terminal));
    let _ = execute!(io::stdout(), DisableMouseCapture);
    ratatui::restore();
    result
}

fn run(terminal: &mut DefaultTerminal) -> io::Result<()> {
    let mut app = App::new();
    while !app.should_quit {
        terminal.draw(|frame| ui::draw(frame, &mut app))?;
        match event::read()? {
            Event::Key(key) if key.kind == KeyEventKind::Press => app.handle_key(key),
            Event::Mouse(mouse) => app.handle_mouse(mouse),
            _ => {}
        }
        if let Some(handover) = app.handover.take() {
            let result = hand_over(terminal, &handover);
            app.finish_handover(&handover, result);
        }
    }
    Ok(())
}

/// Hand the terminal to the program `handover` names, taking it back
/// afterwards.
fn hand_over(terminal: &mut DefaultTerminal, handover: &Handover) -> io::Result<()> {
    execute!(io::stdout(), DisableMouseCapture)?;
    ratatui::restore();
    let result = match handover {
        Handover::Edit(path) => ops::edit(path),
        Handover::Shell(dir) => ops::shell(dir),
    };
    *terminal = ratatui::init();
    execute!(io::stdout(), EnableMouseCapture)?;
    terminal.clear()?;
    result
}
