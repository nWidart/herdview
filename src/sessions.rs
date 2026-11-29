//! Reads the session files Claude Code writes for each interactive `claude`
//! process, `~/.claude/sessions/<pid>.json`. They link a process to its
//! transcript's session id, and carry the session's name and busy or idle
//! status.
//!
//! Files outlive their process, and PIDs are reused, so a file counts only
//! when its PID is alive and its `procStart` matches that process's start
//! time.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use serde::Deserialize;

use crate::time::parse_ctime_utc;

/// `procStart` has second resolution and sysinfo rounds its start time, so
/// allow this much difference between the two.
const START_SKEW: u64 = 2;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SessionFile {
    pub session_id: String,
    /// The session title, as T3 or the user set it.
    pub name: Option<String>,
    /// `busy` or `idle`.
    pub status: Option<String>,
    /// `t3-code`, `claude-desktop`, `cli` and so on.
    pub entrypoint: Option<String>,
    /// Session start in seconds since the Unix epoch.
    pub started_at: Option<u64>,
    pub cwd: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Raw {
    pid: u32,
    session_id: String,
    proc_start: String,
    name: Option<String>,
    /// `user`, `auto` (T3 or Claude named it) or `derived` (from the folder).
    name_source: Option<String>,
    status: Option<String>,
    entrypoint: Option<String>,
    /// Milliseconds since the Unix epoch.
    started_at: Option<u64>,
    cwd: Option<String>,
}

/// `$CLAUDE_CONFIG_DIR/sessions`, else `~/.claude/sessions`.
pub fn default_dir() -> Option<PathBuf> {
    let base = match std::env::var_os("CLAUDE_CONFIG_DIR").filter(|v| !v.is_empty()) {
        Some(dir) => PathBuf::from(dir),
        None => PathBuf::from(std::env::var_os("HOME")?).join(".claude"),
    };
    Some(base.join("sessions"))
}

/// Reads every `*.json` file in `dir` and returns the live ones by PID.
/// `start_time` gives a live process's start time in seconds since the Unix
/// epoch, or `None` when the PID is not running. Unreadable and malformed
/// files are skipped.
pub fn read(dir: &Path, start_time: impl Fn(u32) -> Option<u64>) -> HashMap<u32, SessionFile> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return HashMap::new();
    };
    entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "json"))
        .filter_map(|path| std::fs::read(path).ok())
        .filter_map(|bytes| serde_json::from_slice::<Raw>(&bytes).ok())
        .filter(|raw| {
            let (Some(live), Some(written)) =
                (start_time(raw.pid), parse_ctime_utc(&raw.proc_start))
            else {
                return false;
            };
            live.abs_diff(written) <= START_SKEW
        })
        .map(|raw| {
            let file = SessionFile {
                session_id: raw.session_id,
                // A derived name is only the folder name, so a T3 or
                // ai-ledger title is better.
                name: raw
                    .name
                    .filter(|name| !name.trim().is_empty())
                    .filter(|_| raw.name_source.as_deref() != Some("derived")),
                status: raw.status,
                entrypoint: raw.entrypoint,
                started_at: raw.started_at.map(|ms| ms / 1_000),
                cwd: raw.cwd,
            };
            (raw.pid, file)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A fresh, empty directory under the system temp dir.
    fn temp_dir(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("agent-top-sessions-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn file(pid: u32, session: &str, proc_start: &str) -> String {
        format!(
            r#"{{"pid":{pid},"sessionId":"{session}","cwd":"/Users/me/app","startedAt":1795945353536,
            "procStart":"{proc_start}","kind":"interactive","entrypoint":"t3-code",
            "name":"Fix login","status":"busy","newField":[1,2]}}"#
        )
    }

    #[test]
    fn keeps_only_live_matching_files() {
        let dir = temp_dir("live");
        // 1_795_945_353 is Sun Nov 29 09:42:33 2026 UTC.
        let start = "Sun Nov 29 09:42:33 2026";
        std::fs::write(dir.join("100.json"), file(100, "live", start)).unwrap();
        std::fs::write(dir.join("200.json"), file(200, "stale", start)).unwrap();
        std::fs::write(dir.join("300.json"), file(300, "reused", start)).unwrap();
        std::fs::write(dir.join("400.json"), "{\"pid\":400,").unwrap();
        std::fs::write(dir.join("100.abc.key"), "not json").unwrap();
        std::fs::write(dir.join("500.json"), file(500, "skewed", start)).unwrap();

        let found = read(&dir, |pid| match pid {
            100 | 400 => Some(1_795_945_353),
            // Alive, but started an hour later: the PID was reused.
            300 => Some(1_795_945_353 + 3_600),
            // sysinfo's start time is a second off.
            500 => Some(1_795_945_354),
            _ => None,
        });
        let mut ids: Vec<(&u32, &str)> = found
            .iter()
            .map(|(pid, f)| (pid, f.session_id.as_str()))
            .collect();
        ids.sort();
        assert_eq!(ids, [(&100, "live"), (&500, "skewed")]);

        let live = &found[&100];
        assert_eq!(live.name.as_deref(), Some("Fix login"));
        assert_eq!(live.status.as_deref(), Some("busy"));
        assert_eq!(live.entrypoint.as_deref(), Some("t3-code"));
        assert_eq!(live.started_at, Some(1_795_945_353));
        assert_eq!(live.cwd.as_deref(), Some("/Users/me/app"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn missing_optional_fields_and_blank_name() {
        let dir = temp_dir("minimal");
        std::fs::write(
            dir.join("7.json"),
            r#"{"pid":7,"sessionId":"s","procStart":"Sun Nov 29 09:42:33 2026","name":" "}"#,
        )
        .unwrap();
        // `claude -p` names its session after the folder.
        std::fs::write(
            dir.join("8.json"),
            r#"{"pid":8,"sessionId":"p","procStart":"Sun Nov 29 09:42:33 2026",
               "name":"scratchpad-ac","nameSource":"derived"}"#,
        )
        .unwrap();
        let found = read(&dir, |_| Some(1_795_945_353));
        assert_eq!(
            found[&7],
            SessionFile {
                session_id: "s".to_owned(),
                ..SessionFile::default()
            }
        );
        assert_eq!(found[&8].name, None);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn missing_dir_is_empty() {
        assert!(read(Path::new("/nonexistent/agent-top"), |_| Some(0)).is_empty());
    }
}
