//! Finds the Codex threads a `codex` process hosts. One `codex app-server`
//! (T3 Code, the VS Code extension) runs many threads at once, so the
//! process table alone shows a single agent.
//!
//! A loaded thread keeps its rollout file, `rollout-<time>-<thread id>.jsonl`,
//! open, so the process's open files name its live threads. Codex's state
//! database, `$CODEX_HOME/state_<n>.sqlite`, gives each thread's name, model
//! and folder.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use rusqlite::{Connection, OpenFlags};

/// What Codex's state database knows about one thread.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Thread {
    pub id: String,
    /// The thread title, as T3 or the user set it.
    pub name: Option<String>,
    pub model: Option<String>,
    /// The thread's working folder.
    pub cwd: Option<String>,
    /// Seconds since the Unix epoch.
    pub created_at: Option<u64>,
}

/// `$CODEX_HOME`, else `~/.codex`.
fn home() -> Option<PathBuf> {
    match std::env::var_os("CODEX_HOME").filter(|v| !v.is_empty()) {
        Some(dir) => Some(PathBuf::from(dir)),
        None => Some(PathBuf::from(std::env::var_os("HOME")?).join(".codex")),
    }
}

/// The newest `state_<n>.sqlite` in `dir`.
fn state_db(dir: &Path) -> Option<PathBuf> {
    std::fs::read_dir(dir)
        .ok()?
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().into_string().ok()?;
            let version: u32 = name
                .strip_prefix("state_")?
                .strip_suffix(".sqlite")?
                .parse()
                .ok()?;
            Some((version, entry.path()))
        })
        .max_by_key(|(version, _)| *version)
        .map(|(_, path)| path)
}

/// Reads thread details from Codex's state database. The database is opened
/// on first use and again after an error, so a Codex installed or upgraded
/// while herdview runs is picked up.
#[derive(Default)]
pub struct Store {
    conn: Option<Connection>,
}

impl Store {
    /// Details for each id the database knows. Any failure gives an empty
    /// answer: thread rows then fall back to ai-ledger and the folder.
    pub fn threads(&mut self, ids: &[String]) -> HashMap<String, Thread> {
        if ids.is_empty() {
            return HashMap::new();
        }
        if self.conn.is_none() {
            self.conn = home().and_then(|dir| open(&dir));
        }
        let Some(conn) = &self.conn else {
            return HashMap::new();
        };
        match query(conn, ids) {
            Ok(found) => found,
            Err(_) => {
                self.conn = None;
                HashMap::new()
            }
        }
    }
}

fn open(dir: &Path) -> Option<Connection> {
    let conn = Connection::open_with_flags(
        state_db(dir)?,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .ok()?;
    // Codex writes often; never stall a refresh waiting for its lock.
    conn.busy_timeout(Duration::from_millis(50)).ok()?;
    Some(conn)
}

fn query(conn: &Connection, ids: &[String]) -> rusqlite::Result<HashMap<String, Thread>> {
    let marks = vec!["?"; ids.len()].join(",");
    let mut statement = conn.prepare(&format!(
        "SELECT id, name, model, cwd, created_at FROM threads WHERE id IN ({marks})"
    ))?;
    let nonempty = |text: Option<String>| text.filter(|t| !t.trim().is_empty());
    let rows = statement.query_map(rusqlite::params_from_iter(ids), |row| {
        Ok(Thread {
            id: row.get(0)?,
            name: nonempty(row.get(1)?),
            model: nonempty(row.get(2)?),
            cwd: nonempty(row.get(3)?),
            created_at: row
                .get::<_, Option<i64>>(4)?
                .and_then(|t| u64::try_from(t).ok()),
        })
    })?;
    rows.map(|row| row.map(|thread| (thread.id.clone(), thread)))
        .collect()
}

/// The thread id in a rollout file path, or `None` for any other file.
fn rollout_thread_id(path: &Path) -> Option<String> {
    let name = path.file_name()?.to_str()?;
    let stem = name.strip_prefix("rollout-")?.strip_suffix(".jsonl")?;
    let id = stem.get(stem.len().checked_sub(36)?..)?;
    let uuid = id.char_indices().all(|(i, c)| match i {
        8 | 13 | 18 | 23 => c == '-',
        _ => c.is_ascii_hexdigit(),
    });
    uuid.then(|| id.to_owned())
}

/// Ids of the threads `pid` has loaded, from its open rollout files, sorted.
pub fn live_thread_ids(pid: u32) -> Vec<String> {
    let mut ids: Vec<String> = open_files(pid)
        .iter()
        .filter_map(|path| rollout_thread_id(path))
        .collect();
    ids.sort();
    ids.dedup();
    ids
}

/// Paths of the regular files `pid` has open. Empty when they cannot be
/// read, as for another user's process.
#[cfg(target_os = "macos")]
fn open_files(pid: u32) -> Vec<PathBuf> {
    use std::ffi::CStr;
    use std::mem::size_of;
    use std::os::raw::c_int;

    /// `struct proc_fileinfo` from `sys/proc_info.h`.
    #[repr(C)]
    struct ProcFileInfo {
        openflags: u32,
        status: u32,
        offset: i64,
        kind: i32,
        guardflags: u32,
    }
    /// `struct vnode_fdinfowithpath` from `sys/proc_info.h`.
    #[repr(C)]
    struct VnodeFdInfoWithPath {
        pfi: ProcFileInfo,
        pvip: libc::vnode_info_path,
    }
    const PROC_PIDFDVNODEPATHINFO: c_int = 2;

    let Ok(pid) = c_int::try_from(pid) else {
        return Vec::new();
    };
    // SAFETY: a null buffer asks only for the size the list needs.
    let needed =
        unsafe { libc::proc_pidinfo(pid, libc::PROC_PIDLISTFDS, 0, std::ptr::null_mut(), 0) };
    let Ok(needed) = usize::try_from(needed) else {
        return Vec::new();
    };
    // Room for files opened between the two calls.
    let capacity = needed / size_of::<libc::proc_fdinfo>() + 32;
    let mut fds: Vec<libc::proc_fdinfo> = Vec::with_capacity(capacity);
    let Ok(bytes) = c_int::try_from(capacity * size_of::<libc::proc_fdinfo>()) else {
        return Vec::new();
    };
    // SAFETY: the buffer holds `capacity` entries and `bytes` says so.
    let written = unsafe {
        libc::proc_pidinfo(
            pid,
            libc::PROC_PIDLISTFDS,
            0,
            fds.as_mut_ptr().cast(),
            bytes,
        )
    };
    let Ok(written) = usize::try_from(written) else {
        return Vec::new();
    };
    // SAFETY: the kernel filled `written` bytes of whole entries.
    unsafe { fds.set_len((written / size_of::<libc::proc_fdinfo>()).min(capacity)) };

    fds.iter()
        .filter(|fd| fd.proc_fdtype == libc::PROX_FDTYPE_VNODE as u32)
        .filter_map(|fd| {
            let mut info = std::mem::MaybeUninit::<VnodeFdInfoWithPath>::zeroed();
            let size = size_of::<VnodeFdInfoWithPath>() as c_int;
            // SAFETY: `info` is sized and aligned for the flavor's struct.
            let got = unsafe {
                libc::proc_pidfdinfo(
                    pid,
                    fd.proc_fd,
                    PROC_PIDFDVNODEPATHINFO,
                    info.as_mut_ptr().cast(),
                    size,
                )
            };
            if got != size {
                return None;
            }
            // SAFETY: the call filled the whole struct.
            let info = unsafe { info.assume_init() };
            // SAFETY: `vip_path` is MAXPATHLEN contiguous chars that the kernel
            // ends with a NUL.
            let raw: &[u8; 1024] = unsafe { &*info.pvip.vip_path.as_ptr().cast() };
            let path = CStr::from_bytes_until_nul(raw).ok()?;
            Some(PathBuf::from(path.to_str().ok()?))
        })
        .collect()
}

#[cfg(target_os = "linux")]
fn open_files(pid: u32) -> Vec<PathBuf> {
    std::fs::read_dir(format!("/proc/{pid}/fd"))
        .map(|entries| {
            entries
                .flatten()
                .filter_map(|entry| std::fs::read_link(entry.path()).ok())
                .collect()
        })
        .unwrap_or_default()
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn open_files(_pid: u32) -> Vec<PathBuf> {
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rollout_names_give_thread_ids() {
        let id = "01a28fb2-d349-74b3-beb1-08fa40e1a15d";
        let path =
            format!("/Users/me/.codex/sessions/2026/12/19/rollout-2026-12-19T20-06-31-{id}.jsonl");
        assert_eq!(rollout_thread_id(Path::new(&path)).as_deref(), Some(id));
        for other in [
            "/Users/me/.codex/state_5.sqlite",
            "/Users/me/.codex/sessions/rollout-short.jsonl",
            "/Users/me/.codex/sessions/rollout-2026-12-19T20-06-31-01a28fb2-d349-74b3-beb1-08fa40e1a15d.json",
            "/Users/me/.codex/sessions/rollout-2026-12-19T20-06-31-01a28fb2xd349-74b3-beb1-08fa40e1a15d.jsonl",
        ] {
            assert_eq!(rollout_thread_id(Path::new(other)), None, "{other}");
        }
    }

    #[test]
    fn reads_threads_and_skips_unknown_ids() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE threads (id TEXT PRIMARY KEY, name TEXT, model TEXT, cwd TEXT NOT NULL,
                 created_at INTEGER NOT NULL, title TEXT NOT NULL DEFAULT '');
             INSERT INTO threads (id, name, model, cwd, created_at)
                 VALUES ('a', 'Traffic guidance', 'gpt-6.3-astra', '/w/roadwright', 1797707190),
                        ('b', ' ', NULL, '/w/app', 1797707000);",
        )
        .unwrap();
        let ids = ["a", "b", "missing"].map(str::to_owned);
        let found = query(&conn, &ids).unwrap();
        assert_eq!(found.len(), 2);
        assert_eq!(
            found["a"],
            Thread {
                id: "a".to_owned(),
                name: Some("Traffic guidance".to_owned()),
                model: Some("gpt-6.3-astra".to_owned()),
                cwd: Some("/w/roadwright".to_owned()),
                created_at: Some(1_797_707_190),
            }
        );
        assert_eq!(
            (found["b"].name.clone(), found["b"].model.clone()),
            (None, None)
        );
    }

    #[test]
    fn newest_state_db_wins() {
        let dir = std::env::temp_dir().join(format!("herdview-codex-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for name in [
            "state_4.sqlite",
            "state_12.sqlite",
            "state_5.sqlite-wal",
            "logs_2.sqlite",
        ] {
            std::fs::write(dir.join(name), "").unwrap();
        }
        assert_eq!(state_db(&dir), Some(dir.join("state_12.sqlite")));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn finds_own_open_rollout() {
        let dir = std::env::temp_dir().join(format!("herdview-rollout-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let id = "01a28fb2-cf80-72d1-9ba1-d54510a96f9d";
        let path = dir.join(format!("rollout-2026-12-19T20-06-30-{id}.jsonl"));
        let file = std::fs::File::create(&path).unwrap();
        let ids = live_thread_ids(std::process::id());
        drop(file);
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(ids.contains(&id.to_owned()), "{ids:?}");
    }
}
