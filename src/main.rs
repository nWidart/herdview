//! agent-top: live CPU and memory per coding agent, grouped by T3 thread.

mod agents;
mod app;
mod sample;
mod t3;
mod ui;

use std::time::{Duration, Instant};

use ratatui::crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};

use app::App;

const REFRESH: Duration = Duration::from_secs(2);
const USAGE: &str = "usage: agent-top\n\nLive CPU and memory per coding agent (claude, codex).";

fn main() -> anyhow::Result<()> {
    if let Some(arg) = std::env::args().nth(1) {
        if arg == "-h" || arg == "--help" {
            println!("{USAGE}");
            return Ok(());
        }
        anyhow::bail!("unknown argument: {arg}\n\n{USAGE}");
    }
    let mut app = App::new()?;
    ratatui::run(|terminal| -> anyhow::Result<()> {
        let mut last_refresh = Instant::now();
        loop {
            terminal.draw(|frame| ui::draw(frame, &mut app))?;
            if event::poll(REFRESH.saturating_sub(last_refresh.elapsed()))?
                && let Event::Key(key) = event::read()?
            {
                if key.kind != KeyEventKind::Press {
                    continue;
                }
                if app.confirm_kill {
                    app.confirm_kill = false;
                    if key.code == KeyCode::Char('y') {
                        app.terminate_selected();
                    }
                    continue;
                }
                match key.code {
                    KeyCode::Char('q') | KeyCode::Esc => return Ok(()),
                    KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                        return Ok(());
                    }
                    KeyCode::Down | KeyCode::Char('j') => app.move_selection(1),
                    KeyCode::Up | KeyCode::Char('k') => app.move_selection(-1),
                    KeyCode::Char('s') => {
                        app.sort = app.sort.next();
                        app.sort_agents();
                    }
                    KeyCode::Char('x') if app.selected.is_some() => app.confirm_kill = true,
                    _ => {}
                }
            }
            if last_refresh.elapsed() >= REFRESH {
                app.refresh();
                last_refresh = Instant::now();
            }
        }
    })
}
