//! Resolves T3 Code thread ids to thread and project titles by reading
//! T3's local state database read-only.

use std::collections::HashMap;
use std::path::PathBuf;

use rusqlite::{Connection, OpenFlags, OptionalExtension};

#[derive(Clone, Debug)]
pub struct ThreadInfo {
    pub title: String,
    pub project: String,
}

pub struct Titles {
    conn: Option<Connection>,
    cache: HashMap<String, ThreadInfo>,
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
        }
    }

    pub fn available(&self) -> bool {
        self.conn.is_some()
    }

    /// Returns the thread's titles. Misses are not cached, so a thread
    /// created after startup resolves on a later refresh.
    pub fn lookup(&mut self, thread_id: &str) -> Option<ThreadInfo> {
        if let Some(info) = self.cache.get(thread_id) {
            return Some(info.clone());
        }
        let info = self
            .conn
            .as_ref()?
            .query_row(
                "SELECT t.title, COALESCE(p.title, '')
                 FROM orchestration_v2_projection_threads t
                 LEFT JOIN projection_projects p ON p.project_id = t.project_id
                 WHERE t.thread_id = ?1",
                [thread_id],
                |row| {
                    Ok(ThreadInfo {
                        title: row.get(0)?,
                        project: row.get(1)?,
                    })
                },
            )
            .optional()
            .ok()
            .flatten()?;
        self.cache.insert(thread_id.to_owned(), info.clone());
        Some(info)
    }
}
