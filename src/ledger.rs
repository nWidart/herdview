//! Client for ai-ledger, which reads agent transcripts and knows each
//! session's cost, context use and current state.
//!
//! The TUI never waits on ai-ledger: a worker thread polls it once per
//! refresh with the live session ids, and the UI reads the latest answer.
//! ai-ledger is optional. When it does not answer, agent-top keeps the last
//! good answer, marks it stale after `STALE_AFTER` failed polls, and works
//! on without it.

use std::collections::HashMap;
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::Deserialize;

pub const DEFAULT_URL: &str = "http://127.0.0.1:8765";
const TIMEOUT: Duration = Duration::from_millis(300);
const STALE_AFTER: u32 = 3;

/// One session as ai-ledger reports it. Only `session_id` is required, so
/// fields ai-ledger adds or drops never break parsing.
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct Session {
    pub session_id: String,
    pub title: Option<String>,
    pub project: Option<String>,
    /// ISO 8601 time of the transcript's first line.
    pub first_ts: Option<String>,
    pub state: Option<State>,
    /// Context window size in tokens.
    pub window: Option<u64>,
    /// Cost so far in US dollars.
    pub cost: Option<f64>,
    pub requests: Option<u64>,
    /// Tokens in context at the last request.
    pub context: Option<u64>,
    /// Share of input tokens read from cache, 0 to 1.
    pub cache_read: Option<f64>,
    pub errors: Option<u64>,
    /// The session that delegated to this one.
    pub parent_session: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq)]
pub struct State {
    /// `thinking`, `tool`, `wait`, `you`, `idle` or `ended`.
    pub kind: Option<String>,
    pub tool: Option<String>,
}

impl Session {
    /// `kind`, plus the tool when one is set: `tool Bash`.
    pub fn state_label(&self) -> Option<String> {
        let state = self.state.as_ref()?;
        match (&state.kind, &state.tool) {
            (Some(kind), Some(tool)) => Some(format!("{kind} {tool}")),
            (Some(kind), None) => Some(kind.clone()),
            (None, tool) => tool.clone(),
        }
    }

    /// Context used as a percentage of the window.
    pub fn context_percent(&self) -> Option<u64> {
        let window = self.window.filter(|w| *w > 0)?;
        Some(self.context? * 100 / window)
    }

    pub fn tool(&self) -> Option<&str> {
        self.state.as_ref()?.tool.as_deref()
    }
}

#[derive(Deserialize)]
struct Response {
    #[serde(default)]
    sessions: Vec<Session>,
}

fn parse(body: &str) -> Result<Vec<Session>, String> {
    serde_json::from_str::<Response>(body)
        .map(|response| response.sessions)
        .map_err(|err| format!("bad answer: {err}"))
}

/// Blocking HTTP client. Uses `/api/agents`, or `/api/live` filtered to the
/// asked ids when this ai-ledger is too old to have `/api/agents`.
struct Client {
    base: String,
    agent: ureq::Agent,
    /// Set when `/api/agents` answered 404. It is tried again after
    /// `REPROBE`, so an ai-ledger upgraded while agent-top runs is picked up.
    live_since: Option<Instant>,
}

const REPROBE: Duration = Duration::from_secs(60);

impl Client {
    fn new(base: &str) -> Self {
        let agent = ureq::Agent::config_builder()
            .timeout_global(Some(TIMEOUT))
            .http_status_as_error(false)
            // ai-ledger is local, so never route it through a proxy.
            .proxy(None)
            .build()
            .into();
        Self {
            base: base.trim_end_matches('/').to_owned(),
            agent,
            live_since: None,
        }
    }

    fn live_fallback(&self) -> bool {
        self.live_since.is_some()
    }

    fn get(&self, path: &str, query: Option<&str>) -> Result<(u16, String), String> {
        let mut request = self.agent.get(format!("{}{path}", self.base));
        if let Some(ids) = query {
            request = request.query("sessions", ids);
        }
        let mut response = request.call().map_err(|err| err.to_string())?;
        let status = response.status().as_u16();
        let body = response
            .body_mut()
            .read_to_string()
            .map_err(|err| err.to_string())?;
        Ok((status, body))
    }

    fn fetch(&mut self, ids: &[String]) -> Result<Vec<Session>, String> {
        if self
            .live_since
            .is_none_or(|since| since.elapsed() >= REPROBE)
        {
            match self.get("/api/agents", Some(&ids.join(",")))? {
                (200, body) => {
                    self.live_since = None;
                    return parse(&body);
                }
                (404, _) => self.live_since = Some(Instant::now()),
                (status, _) => return Err(format!("HTTP {status}")),
            }
        }
        match self.get("/api/live", None)? {
            (200, body) => Ok(parse(&body)?
                .into_iter()
                .filter(|session| ids.contains(&session.session_id))
                .collect()),
            (status, _) => Err(format!("HTTP {status}")),
        }
    }
}

/// The latest answer from ai-ledger.
#[derive(Clone, Debug, Default)]
pub struct Snapshot {
    /// From the last good poll, by session id.
    pub sessions: HashMap<String, Session>,
    /// At least one poll succeeded.
    pub answered: bool,
    /// Failed polls since the last good one.
    pub failures: u32,
    /// ai-ledger has no `/api/agents`, so `/api/live` is used.
    pub live_fallback: bool,
}

impl Snapshot {
    fn apply(&mut self, result: Result<Vec<Session>, String>, live_fallback: bool) {
        self.live_fallback = live_fallback;
        match result {
            Ok(sessions) => {
                self.sessions = sessions
                    .into_iter()
                    .map(|session| (session.session_id.clone(), session))
                    .collect();
                self.answered = true;
                self.failures = 0;
            }
            Err(_) => self.failures = self.failures.saturating_add(1),
        }
    }

    /// The kept answer is old: the last `STALE_AFTER` polls failed.
    pub fn stale(&self) -> bool {
        self.failures >= STALE_AFTER
    }

    /// ai-ledger does not answer: it never did, or the answer is stale.
    pub fn unreachable(&self) -> bool {
        self.failures > 0 && (!self.answered || self.stale())
    }
}

enum Mode {
    /// A worker thread polls; `request` only hands it the ids.
    Worker(Sender<Vec<String>>),
    /// `request` polls on the caller's thread, for `--once` and `--json`.
    Inline(Client),
}

pub struct Ledger {
    mode: Mode,
    snapshot: Arc<Mutex<Snapshot>>,
}

impl Ledger {
    /// Starts a worker thread that polls `base` each time `request` is called.
    pub fn spawn(base: &str) -> Self {
        let snapshot = Arc::new(Mutex::new(Snapshot::default()));
        let (sender, receiver) = mpsc::channel::<Vec<String>>();
        let shared = Arc::clone(&snapshot);
        let mut client = Client::new(base);
        std::thread::spawn(move || {
            // Ends when the `Ledger`, and so the sender, is dropped.
            while let Ok(mut ids) = receiver.recv() {
                // Poll only for the newest ids when refreshes queued up.
                while let Ok(newer) = receiver.try_recv() {
                    ids = newer;
                }
                let result = client.fetch(&ids);
                if let Ok(mut snapshot) = shared.lock() {
                    snapshot.apply(result, client.live_fallback());
                }
            }
        });
        Self {
            mode: Mode::Worker(sender),
            snapshot,
        }
    }

    /// Polls synchronously inside `request`, with the same timeout.
    pub fn inline(base: &str) -> Self {
        Self {
            mode: Mode::Inline(Client::new(base)),
            snapshot: Arc::default(),
        }
    }

    /// Asks for these sessions. The worker's answer shows in a later
    /// `snapshot`; an inline poll's answer shows at once.
    pub fn request(&mut self, ids: Vec<String>) {
        match &mut self.mode {
            Mode::Worker(sender) => {
                let _ = sender.send(ids);
            }
            Mode::Inline(client) => {
                let result = client.fetch(&ids);
                if let Ok(mut snapshot) = self.snapshot.lock() {
                    snapshot.apply(result, client.live_fallback());
                }
            }
        }
    }

    pub fn snapshot(&self) -> Snapshot {
        self.snapshot
            .lock()
            .map(|snapshot| snapshot.clone())
            .unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    const LIVE_SESSION: &str = r#"{"session_id":"27b7fb60","title":"Cloud Roadmap Ticket Orchestration",
        "title_from":"agent","project":"mortise-dev","source":"claude","branch":"HEAD",
        "first_ts":"2026-11-28T23:19:18.464Z","last_ts":"2026-11-29T09:42:41.253Z",
        "state":{"kind":"thinking","tool":null,"since":"2026-11-29T09:42:41Z","inferred":true,"long":false},
        "window":1000000,"cost":37.19,"requests":282,"model":"claude-fable-5-2","context":568358,
        "cache_read":0.99,"tools":233,"errors":0,"parent_session":null}"#;

    #[test]
    fn parses_a_live_session() {
        let sessions = parse(&format!(r#"{{"now":"x","sessions":[{LIVE_SESSION}]}}"#)).unwrap();
        let session = &sessions[0];
        assert_eq!(session.session_id, "27b7fb60");
        assert_eq!(session.project.as_deref(), Some("mortise-dev"));
        assert_eq!(session.cost, Some(37.19));
        assert_eq!(session.requests, Some(282));
        assert_eq!(session.context_percent(), Some(56));
        assert_eq!(session.state_label().as_deref(), Some("thinking"));
        assert_eq!(session.parent_session, None);
    }

    #[test]
    fn tolerates_missing_extra_and_null_fields() {
        let sessions = parse(
            r#"{"sessions":[
                {"session_id":"a"},
                {"session_id":"b","cost":null,"window":null,"context":5,"brand_new":{"x":1},
                 "state":{"kind":"tool","tool":"Bash","extra":true},"parent_session":"a"}
            ],"more":1}"#,
        )
        .unwrap();
        assert_eq!(
            sessions[0],
            Session {
                session_id: "a".to_owned(),
                ..Session::default()
            }
        );
        let b = &sessions[1];
        assert_eq!(b.cost, None);
        assert_eq!(b.context_percent(), None, "no window");
        assert_eq!(b.state_label().as_deref(), Some("tool Bash"));
        assert_eq!(b.tool(), Some("Bash"));
        assert_eq!(b.parent_session.as_deref(), Some("a"));
        assert_eq!(parse("{}").unwrap(), []);
        assert!(parse(r#"{"sessions":[{"title":"no id"}]}"#).is_err());
        assert!(parse("<html>").is_err());
    }

    #[test]
    fn snapshot_keeps_last_answer_and_goes_stale() {
        let mut snapshot = Snapshot::default();
        snapshot.apply(Err("down".into()), false);
        assert!(snapshot.unreachable(), "never answered");
        let session = Session {
            session_id: "a".to_owned(),
            ..Session::default()
        };
        snapshot.apply(Ok(vec![session]), false);
        assert!(!snapshot.unreachable());
        for failures in 1..=3 {
            snapshot.apply(Err("down".into()), false);
            assert_eq!(snapshot.stale(), failures == 3);
            assert_eq!(snapshot.unreachable(), failures == 3);
        }
        assert!(snapshot.sessions.contains_key("a"), "last answer kept");
    }

    /// Serves each accepted connection with `reply(request line)`, which
    /// returns a status and a body. `None` holds the connection open without
    /// answering. Returns the base URL.
    fn stub(reply: fn(&str) -> Option<(u16, String)>) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                std::thread::spawn(move || {
                    let mut buf = [0u8; 4096];
                    let n = stream.read(&mut buf).unwrap_or(0);
                    let request = String::from_utf8_lossy(&buf[..n]).into_owned();
                    let line = request.lines().next().unwrap_or_default().to_owned();
                    match reply(&line) {
                        Some((status, body)) => {
                            let _ = write!(
                                stream,
                                "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\n\
                                 Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                                body.len()
                            );
                        }
                        None => std::thread::sleep(Duration::from_secs(3)),
                    }
                });
            }
        });
        base
    }

    fn ids(list: &[&str]) -> Vec<String> {
        list.iter().map(|id| (*id).to_owned()).collect()
    }

    #[test]
    fn agents_endpoint_answers() {
        let base = stub(|line| {
            assert!(line.starts_with("GET /api/agents?sessions="), "{line}");
            assert!(line.contains('a') && line.contains('b'), "{line}");
            Some((
                200,
                r#"{"now":"x","sessions":[{"session_id":"a","cost":1.5}]}"#.to_owned(),
            ))
        });
        let mut ledger = Ledger::inline(&base);
        ledger.request(ids(&["a", "b"]));
        let snapshot = ledger.snapshot();
        assert!(snapshot.answered && !snapshot.live_fallback);
        assert_eq!(snapshot.sessions["a"].cost, Some(1.5));
    }

    #[test]
    fn falls_back_to_live_on_404() {
        let base = stub(|line| {
            if line.starts_with("GET /api/agents") {
                Some((404, "{}".to_owned()))
            } else {
                assert!(line.starts_with("GET /api/live "), "{line}");
                Some((
                    200,
                    r#"{"sessions":[{"session_id":"a"},{"session_id":"other"}]}"#.to_owned(),
                ))
            }
        });
        let mut ledger = Ledger::inline(&base);
        ledger.request(ids(&["a"]));
        let snapshot = ledger.snapshot();
        assert!(snapshot.live_fallback);
        let found: Vec<&String> = snapshot.sessions.keys().collect();
        assert_eq!(found, ["a"], "filtered to the asked ids");
    }

    #[test]
    fn times_out_quickly() {
        let base = stub(|_| None);
        let mut ledger = Ledger::inline(&base);
        let started = std::time::Instant::now();
        ledger.request(ids(&["a"]));
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "{:?}",
            started.elapsed()
        );
        let snapshot = ledger.snapshot();
        assert_eq!(snapshot.failures, 1);
        assert!(snapshot.unreachable());
    }

    #[test]
    fn worker_polls_off_thread() {
        let base = stub(|_| Some((200, r#"{"sessions":[{"session_id":"w"}]}"#.to_owned())));
        let mut ledger = Ledger::spawn(&base);
        ledger.request(ids(&["w"]));
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while !ledger.snapshot().answered {
            assert!(
                std::time::Instant::now() < deadline,
                "worker never answered"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(ledger.snapshot().sessions.contains_key("w"));
    }
}
