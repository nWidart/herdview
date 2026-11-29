//! Resolves T3 Code thread ids to thread and project titles by reading
//! T3's local state database read-only.

use std::collections::HashMap;
use std::path::PathBuf;

use rusqlite::{Connection, OpenFlags, OptionalExtension};

#[derive(Clone, Debug)]
pub struct ThreadInfo {
    pub title: String,
    pub project: String,
    /// Thread creation time in seconds since the Unix epoch.
    pub created_at: Option<u64>,
}

pub struct Titles {
    conn: Option<Connection>,
    cache: HashMap<String, ThreadInfo>,
    /// The most recent query error. Cleared by the next query that succeeds.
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
        let conn = db_path().and_then(|path| {
            Connection::open_with_flags(
                path,
                OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
            )
            .ok()
        });
        Self {
            conn,
            cache: HashMap::new(),
            last_error: None,
        }
    }

    pub fn available(&self) -> bool {
        self.conn.is_some()
    }

    pub fn last_error(&self) -> Option<&str> {
        self.last_error.as_deref()
    }

    /// Returns the thread's titles. Misses are not cached, so a thread
    /// created after startup resolves on a later refresh.
    pub fn lookup(&mut self, thread_id: &str) -> Option<ThreadInfo> {
        if let Some(info) = self.cache.get(thread_id) {
            return Some(info.clone());
        }
        let result = self
            .conn
            .as_ref()?
            .query_row(
                "SELECT t.title, COALESCE(p.title, ''), t.created_at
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
                    })
                },
            )
            .optional();
        let info = match result {
            Ok(info) => {
                self.last_error = None;
                info?
            }
            Err(error) => {
                self.last_error = Some(error.to_string());
                return None;
            }
        };
        self.cache.insert(thread_id.to_owned(), info.clone());
        Some(info)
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
    use super::parse_iso8601;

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
