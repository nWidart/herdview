//! herdview: live CPU and memory per coding agent, grouped by Claude session.

mod agents;
mod app;
mod codex;
mod filter;
mod history;
mod ledger;
mod report;
mod sample;
mod sessions;
mod theme;
mod time;
mod tree;
mod ui;

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use clap::Parser;
use ratatui::crossterm::event::{
    self, DisableMouseCapture, EnableMouseCapture, Event, KeyCode, KeyEventKind, KeyModifiers,
    MouseButton, MouseEventKind,
};
use ratatui::crossterm::execute;
use signal_hook::consts::{SIGHUP, SIGINT, SIGTERM};

use app::App;
use history::HistoryLog;
use ledger::Ledger;

pub(crate) const REFRESH: Duration = Duration::from_secs(2);
const LOG_ERROR: &str = "history log: ";

/// Live CPU and memory per coding agent (claude, codex).
#[derive(Parser)]
#[command(version)]
struct Cli {
    /// Print one plain-text table of agents and exit.
    #[arg(long)]
    once: bool,
    /// Print agents as a JSON array and exit (implies --once).
    #[arg(long)]
    json: bool,
    /// Append per-agent samples to a SQLite file
    /// [default: $XDG_DATA_HOME or ~/.local/share, then herdview/history.sqlite].
    /// With --report, read this file.
    #[arg(long, value_name = "PATH", num_args = 0..=1, conflicts_with_all = ["once", "json"])]
    log: Option<Option<PathBuf>>,
    /// With --log: sample without the TUI until killed (for launchd).
    #[arg(long, requires = "log")]
    headless: bool,
    /// Print the agents with the highest peak memory and average CPU from the log.
    #[arg(long, conflicts_with_all = ["once", "json", "headless"])]
    report: bool,
    /// Report window: a number and s, m, h or d.
    #[arg(long, value_name = "DURATION", default_value = "8h",
          value_parser = history::parse_duration, requires = "report")]
    since: Duration,
    /// ai-ledger base URL, for each session's cost, context and state.
    #[arg(long, value_name = "URL", default_value = ledger::DEFAULT_URL)]
    ledger: String,
    /// Do not ask ai-ledger.
    #[arg(long, conflicts_with = "ledger")]
    no_ledger: bool,
}

impl Cli {
    /// A worker-thread client for the TUI and the logger. `--once` and
    /// `--json` poll inline instead, once.
    fn ledger(&self, inline: bool) -> Option<Ledger> {
        match (self.no_ledger, inline) {
            (true, _) => None,
            (false, true) => Some(Ledger::inline(&self.ledger)),
            (false, false) => Some(Ledger::spawn(&self.ledger)),
        }
    }

    fn log_path(&self) -> anyhow::Result<PathBuf> {
        match &self.log {
            Some(Some(path)) => Ok(path.clone()),
            _ => history::default_path(),
        }
    }
}

/// Turns mouse reporting off when dropped, also when unwinding from a panic,
/// so the shell gets plain mouse input back.
struct MouseCapture;

impl Drop for MouseCapture {
    fn drop(&mut self) {
        let _ = execute!(std::io::stdout(), DisableMouseCapture);
    }
}

/// Records the latest refresh. A write error goes to the status line and
/// clears once a later write succeeds.
fn log_refresh(app: &mut App, log: &mut HistoryLog) {
    match log.record(history::now(), &app.agents) {
        Ok(()) if app.status.starts_with(LOG_ERROR) => app.status.clear(),
        Ok(()) => {}
        Err(err) => app.status = format!("{LOG_ERROR}{err}"),
    }
}

fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();
    if cli.report {
        print!("{}", history::report(&cli.log_path()?, cli.since)?);
        return Ok(());
    }
    if cli.once || cli.json {
        // App::new takes two samples 500ms apart, so CPU is a real delta.
        let app = App::new(cli.ledger(true))?;
        if cli.json {
            println!("{}", report::json(&app.agents)?);
        } else {
            print!("{}", report::table(&app.agents));
        }
        return Ok(());
    }
    let mut log = match cli.log {
        Some(_) => Some(HistoryLog::open(&cli.log_path()?)?),
        None => None,
    };
    let mut app = App::new(cli.ledger(false))?;
    if let Some(log) = log.as_mut() {
        log_refresh(&mut app, log);
    }
    if cli.headless {
        let mut log = log.expect("--headless requires --log");
        // launchd stops a job with SIGTERM and a closed terminal sends
        // SIGHUP. Catch both, and Ctrl-C, so the partial bucket is written.
        let stop = Arc::new(AtomicBool::new(false));
        for signal in [SIGTERM, SIGHUP, SIGINT] {
            signal_hook::flag::register(signal, Arc::clone(&stop))?;
        }
        while !stop.load(Ordering::Relaxed) {
            std::thread::sleep(REFRESH);
            app.refresh();
            if let Err(err) = log.record(history::now(), &app.agents) {
                eprintln!("{LOG_ERROR}{err}");
            }
        }
        log.flush(history::now())?;
        return Ok(());
    }
    let result = ratatui::run(|terminal| -> anyhow::Result<()> {
        execute!(std::io::stdout(), EnableMouseCapture)?;
        let _mouse = MouseCapture;
        let mut last_refresh = Instant::now();
        loop {
            terminal.draw(|frame| ui::draw(frame, &mut app))?;
            let event = if event::poll(REFRESH.saturating_sub(last_refresh.elapsed()))? {
                Some(event::read()?)
            } else {
                None
            };
            // The kill prompt waits for a key, so the mouse cannot change
            // the selection under it.
            if let Some(Event::Mouse(mouse)) = event
                && app.kill.is_none()
            {
                let (column, row) = (mouse.column, mouse.row);
                match mouse.kind {
                    MouseEventKind::ScrollDown => app.scroll(column, row, 1),
                    MouseEventKind::ScrollUp => app.scroll(column, row, -1),
                    MouseEventKind::Down(MouseButton::Left) => app.click(column, row),
                    _ => {}
                }
            }
            if let Some(Event::Key(key)) = event {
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
                if let Some(target) = app.kill.take() {
                    if key.code == KeyCode::Char('y') {
                        app.terminate(target);
                    }
                    continue;
                }
                match key.code {
                    // Esc clears the search, then the project filter, then quits.
                    KeyCode::Esc if !app.search.is_empty() => app.set_search(String::new()),
                    KeyCode::Esc if app.project.is_some() => app.clear_project(),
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
                    KeyCode::Char('x') => app.arm_kill(),
                    _ => {}
                }
            }
            if last_refresh.elapsed() >= REFRESH {
                app.refresh();
                if let Some(log) = log.as_mut() {
                    log_refresh(&mut app, log);
                }
                last_refresh = Instant::now();
            }
        }
    });
    // Keep the partial bucket from the last few seconds.
    if let Some(log) = log.as_mut()
        && let Err(err) = log.flush(history::now())
    {
        eprintln!("{LOG_ERROR}{err}");
    }
    result
}
