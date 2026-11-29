//! agent-top: live CPU and memory per coding agent, grouped by T3 thread.

mod agents;
mod app;
mod filter;
mod sample;
mod t3;
mod tree;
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
                if key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL) {
                    return Ok(());
                }
                if app.editing_search {
                    match key.code {
                        KeyCode::Enter => app.editing_search = false,
                        KeyCode::Esc => {
                            app.editing_search = false;
                            app.set_search(String::new());
                        }
                        KeyCode::Backspace => {
                            let mut text = app.search.clone();
                            text.pop();
                            app.set_search(text);
                        }
                        KeyCode::Char(c) => {
                            let mut text = app.search.clone();
                            text.push(c);
                            app.set_search(text);
                        }
                        _ => {}
                    }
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
                    // Esc clears an active filter first, then quits.
                    KeyCode::Esc if !app.search.is_empty() => app.set_search(String::new()),
                    KeyCode::Char('q') | KeyCode::Esc => return Ok(()),
                    KeyCode::Char('/') => app.editing_search = true,
                    KeyCode::Char('p') => app.next_project(),
                    KeyCode::Char('f') => app.toggle_follow_top(),
                    KeyCode::Char('m') => app.matches_only = !app.matches_only,
                    KeyCode::Enter | KeyCode::Char(' ') => app.toggle_collapsed(),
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
