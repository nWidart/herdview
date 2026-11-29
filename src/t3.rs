//! Resolves T3 Code thread ids to thread and project titles, lineage and
//! live status by reading T3's local state database read-only.

use std::collections::HashMap;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use rusqlite::{Connection, OpenFlags, OptionalExtension};

#[derive(Clone, Debug, Default)]
pub struct ThreadInfo {
    pub title: String,
    pub project: String,
    /// Thread creation time in seconds since the Unix epoch.
    pub created_at: Option<u64>,
    /// `$.lineage.parentThreadId`, set only for subagents and delegates
    /// (`relationshipToParent = 'subagent'`). Forks and side chats stay
    /// top-level.
    pub parent_thread: Option<String>,
    /// `$.lineage.rootThreadId`, under the same condition.
    pub root_thread: Option<String>,
}

impl ThreadInfo {
    /// The parent, then the root when it differs.
    pub fn parent_threads(&self) -> Vec<String> {
        let mut out: Vec<String> = self.parent_thread.iter().cloned().collect();
        if let Some(root) = &self.root_thread
            && !out.contains(root)
        {
            out.push(root.clone());
        }
        out
    }
}

/// What a thread is doing, derived from its newest run, pending runtime
/// requests, and its settled and archived marks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ThreadStatus {
    /// A pending approval request (a command, file change, and so on).
    Approval,
    /// A pending question to the user.
    Input,
    Working,
    Starting,
    Waiting,
    Failed,
    Idle,
    Settled,
    Archived,
}

impl ThreadStatus {
    pub fn label(self) -> &'static str {
        match self {
            Self::Approval => "approval",
            Self::Input => "input",
            Self::Working => "working",
            Self::Starting => "starting",
            Self::Waiting => "waiting",
            Self::Failed => "failed",
            Self::Idle => "idle",
            Self::Settled => "settled",
            Self::Archived => "archived",
        }
    }
}

/// Picks one status. Things needing the user come first, then an active
/// run, then the thread's archived and settled marks, then how the last run
/// ended.
fn thread_status(
    archived: bool,
    settled: bool,
    run_status: Option<&str>,
    pending_request: Option<&str>,
) -> ThreadStatus {
    match (pending_request, run_status) {
        (Some("user_input"), _) => ThreadStatus::Input,
        (Some(_), _) => ThreadStatus::Approval,
        (None, Some("running")) => ThreadStatus::Working,
        (None, Some("queued" | "preparing" | "starting")) => ThreadStatus::Starting,
        (None, Some("waiting")) => ThreadStatus::Waiting,
        _ if archived => ThreadStatus::Archived,
        _ if settled => ThreadStatus::Settled,
        (None, Some("failed")) => ThreadStatus::Failed,
        _ => ThreadStatus::Idle,
    }
}

/// T3 renames a thread after its first message, so cached info expires.
const CACHE_TTL: Duration = Duration::from_secs(30);

pub struct Titles {
    conn: Option<Connection>,
    cache: HashMap<String, (Instant, ThreadInfo)>,
    /// The latest query error in this refresh. Cleared by `begin_refresh`.
    last_error: Option<String>,
}

fn db_path() -> Option<PathBuf> {
    let base = match std::env::var_os("T3CODE_HOME") {
        Some(home) => PathBuf::from(home),
        None => PathBuf::from(std::env::var_os("HOME")?).join(".t3"),
    };
    Some(base.join("userdata").join("statev2.sqlite"))
}

impl Titles {
    pub fn open() -> Self {
        let mut titles = Self {
            conn: None,
            cache: HashMap::new(),
            last_error: None,
        };
        titles.begin_refresh();
        titles
    }

    /// Starts a refresh: clears the previous refresh's error and opens the
    /// DB if it is not open yet, so a T3 started after agent-top is picked
    /// up later.
    pub fn begin_refresh(&mut self) {
        self.last_error = None;
        if self.conn.is_some() {
            return;
        }
        self.conn = db_path().and_then(|path| {
            Connection::open_with_flags(
                path,
                OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
            )
            .ok()
        });
    }

    pub fn available(&self) -> bool {
        self.conn.is_some()
    }

    pub fn last_error(&self) -> Option<&str> {
        self.last_error.as_deref()
    }

    /// Returns the thread's titles. Hits are re-read after `CACHE_TTL`, and
    /// misses are not cached, so a thread created after startup resolves on
    /// a later refresh.
    pub fn lookup(&mut self, thread_id: &str) -> Option<ThreadInfo> {
        if let Some((read_at, info)) = self.cache.get(thread_id)
            && read_at.elapsed() < CACHE_TTL
        {
            return Some(info.clone());
        }
        let result = self
            .conn
            .as_ref()?
            .query_row(
                "SELECT t.title, COALESCE(p.title, ''), t.created_at,
                    CASE WHEN json_valid(t.payload_json)
                      AND json_extract(t.payload_json, '$.lineage.relationshipToParent') = 'subagent'
                    THEN json_extract(t.payload_json, '$.lineage.parentThreadId') END,
                    CASE WHEN json_valid(t.payload_json)
                      AND json_extract(t.payload_json, '$.lineage.relationshipToParent') = 'subagent'
                    THEN json_extract(t.payload_json, '$.lineage.rootThreadId') END
                 FROM orchestration_v2_projection_threads t
                 LEFT JOIN projection_projects p ON p.project_id = t.project_id
                 WHERE t.thread_id = ?1",
                [thread_id],
                |row| {
                    Ok(ThreadInfo {
                        title: row.get(0)?,
                        project: row.get(1)?,
                        created_at: row
                            .get::<_, Option<String>>(2)?
                            .as_deref()
                            .and_then(parse_iso8601),
                        parent_thread: row.get(3)?,
                        root_thread: row.get(4)?,
                    })
                },
            )
            .optional();
        let info = match result {
            Ok(info) => info?,
            Err(error) => {
                self.last_error = Some(error.to_string());
                return None;
            }
        };
        self.cache
            .insert(thread_id.to_owned(), (Instant::now(), info.clone()));
        Some(info)
    }

    /// Reads the thread's live status. Unlike `lookup` this is not cached:
    /// status changes from turn to turn. One indexed query per thread.
    pub fn status(&mut self, thread_id: &str) -> Option<ThreadStatus> {
        let result = self
            .conn
            .as_ref()?
            .query_row(
                "SELECT t.archived_at IS NOT NULL,
                    json_valid(t.payload_json)
                      AND json_extract(t.payload_json, '$.settledAt') IS NOT NULL,
                    (SELECT r.status FROM orchestration_v2_projection_runs r
                     WHERE r.thread_id = t.thread_id ORDER BY r.ordinal DESC LIMIT 1),
                    (SELECT q.kind FROM orchestration_v2_projection_runtime_requests q
                     WHERE q.thread_id = t.thread_id AND q.status = 'pending' LIMIT 1)
                 FROM orchestration_v2_projection_threads t
                 WHERE t.thread_id = ?1",
                [thread_id],
                |row| {
                    Ok(thread_status(
                        row.get(0)?,
                        row.get(1)?,
                        row.get::<_, Option<String>>(2)?.as_deref(),
                        row.get::<_, Option<String>>(3)?.as_deref(),
                    ))
                },
            )
            .optional();
        match result {
            Ok(status) => status,
            Err(error) => {
                self.last_error = Some(error.to_string());
                None
            }
        }
    }
}

/// Parses `YYYY-MM-DDTHH:MM:SS[.fff](Z|±HH:MM)` into seconds since the Unix
/// epoch. Fractional seconds are dropped.
fn parse_iso8601(text: &str) -> Option<u64> {
    let num = |range: std::ops::Range<usize>| -> Option<i64> {
        let part = text.get(range)?;
        part.bytes()
            .all(|b| b.is_ascii_digit())
            .then(|| part.parse().ok())?
    };
    let bytes = text.as_bytes();
    if bytes.len() < 20
        || bytes[4] != b'-'
        || bytes[7] != b'-'
        || !matches!(bytes[10], b'T' | b' ')
        || bytes[13] != b':'
        || bytes[16] != b':'
    {
        return None;
    }
    let (year, month, day) = (num(0..4)?, num(5..7)?, num(8..10)?);
    let (hour, min, sec) = (num(11..13)?, num(14..16)?, num(17..19)?);
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) || hour > 23 || min > 59 || sec > 60 {
        return None;
    }

    let mut rest = &text[19..];
    if let Some(fraction) = rest.strip_prefix('.') {
        let digits = fraction.bytes().take_while(u8::is_ascii_digit).count();
        rest = &fraction[digits..];
    }
    let offset = match rest.as_bytes() {
        [b'Z'] => 0,
        [sign @ (b'+' | b'-'), h1, h2, b':', m1, m2] => {
            let digit = |b: &u8| b.is_ascii_digit().then(|| i64::from(b - b'0'));
            let minutes = (digit(h1)? * 10 + digit(h2)?) * 60 + digit(m1)? * 10 + digit(m2)?;
            if *sign == b'+' {
                minutes * 60
            } else {
                -minutes * 60
            }
        }
        _ => return None,
    };

    // Days from 1970-01-01 to the civil date (Howard Hinnant's algorithm).
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (month + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;

    let secs = days * 86_400 + hour * 3_600 + min * 60 + sec - offset;
    u64::try_from(secs).ok()
}

#[cfg(test)]
mod tests {
    use super::{ThreadInfo, ThreadStatus, parse_iso8601, thread_status};

    #[test]
    fn status_priority() {
        use ThreadStatus::*;
        for (archived, settled, run, request, want) in [
            (false, false, Some("running"), Some("command"), Approval),
            (false, false, Some("waiting"), Some("user_input"), Input),
            (true, true, Some("running"), None, Working),
            (false, false, Some("preparing"), None, Starting),
            (false, false, Some("waiting"), None, Waiting),
            (true, true, Some("completed"), None, Archived),
            (false, true, Some("failed"), None, Settled),
            (false, false, Some("failed"), None, Failed),
            (false, false, Some("completed"), None, Idle),
            (false, false, Some("interrupted"), None, Idle),
            (false, false, None, None, Idle),
        ] {
            assert_eq!(
                thread_status(archived, settled, run, request),
                want,
                "{archived} {settled} {run:?} {request:?}"
            );
        }
    }

    #[test]
    fn parent_threads_dedupes_root() {
        let info = |parent: Option<&str>, root: Option<&str>| ThreadInfo {
            parent_thread: parent.map(str::to_owned),
            root_thread: root.map(str::to_owned),
            ..ThreadInfo::default()
        };
        assert_eq!(info(Some("a"), Some("a")).parent_threads(), ["a"]);
        assert_eq!(info(Some("b"), Some("a")).parent_threads(), ["b", "a"]);
        assert!(info(None, None).parent_threads().is_empty());
    }

    #[test]
    fn parses_t3_timestamps() {
        assert_eq!(parse_iso8601("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(
            parse_iso8601("2026-11-29T08:54:22.070Z"),
            Some(1_795_942_462)
        );
        assert_eq!(parse_iso8601("2000-02-29T12:00:00Z"), Some(951_825_600));
        assert_eq!(
            parse_iso8601("2026-11-29T10:54:22+02:00"),
            parse_iso8601("2026-11-29T08:54:22Z")
        );
    }

    #[test]
    fn rejects_malformed() {
        for text in [
            "",
            "2026-11-29",
            "2026-13-01T00:00:00Z",
            "2026-11-29T08:54:22",
            "x026-11-29T08:54:22Z",
        ] {
            assert_eq!(parse_iso8601(text), None, "{text}");
        }
    }
}
