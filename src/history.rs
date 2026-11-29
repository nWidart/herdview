//! Optional on-disk history: per-agent samples in SQLite, and the report
//! that reads them back ("what ate RAM overnight").
//!
//! Refreshes run every 2s, but each agent gets one row per `BUCKET` (30s):
//! `cpu` is the mean of the refreshes in the bucket and `mem` and `procs`
//! are their maxima. Peaks therefore survive downsampling, and a day costs
//! 2,880 rows per agent instead of 43,200. `cost` and `ctx` are ai-ledger's
//! latest figures in the bucket, `NULL` without them.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rusqlite::{Connection, params};

use crate::agents::Agent;
use crate::report::{agent_key, fmt_mem};

const BUCKET: u64 = 30;

const SCHEMA: &str = "
    CREATE TABLE IF NOT EXISTS samples (
        ts INTEGER NOT NULL,
        key TEXT NOT NULL,
        title TEXT NOT NULL,
        project TEXT NOT NULL,
        cpu REAL NOT NULL,
        mem INTEGER NOT NULL,
        procs INTEGER NOT NULL,
        cost REAL,
        ctx INTEGER
    );
    CREATE INDEX IF NOT EXISTS samples_ts ON samples (ts);
    CREATE INDEX IF NOT EXISTS samples_key_ts ON samples (key, ts);
";

pub fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or_default()
}

/// `$XDG_DATA_HOME/agent-top/history.sqlite`, else
/// `~/.local/share/agent-top/history.sqlite`.
pub fn default_path() -> anyhow::Result<PathBuf> {
    let base = match std::env::var_os("XDG_DATA_HOME").filter(|v| !v.is_empty()) {
        Some(dir) => PathBuf::from(dir),
        None => {
            let home = std::env::var_os("HOME")
                .ok_or_else(|| anyhow::anyhow!("HOME is not set; pass --log PATH"))?;
            PathBuf::from(home).join(".local/share")
        }
    };
    Ok(base.join("agent-top/history.sqlite"))
}

fn open(path: &Path) -> anyhow::Result<Connection> {
    if let Some(dir) = path.parent().filter(|dir| !dir.as_os_str().is_empty()) {
        std::fs::create_dir_all(dir)?;
    }
    let conn = Connection::open(path)?;
    // Lets `--report` read while a logger writes.
    conn.pragma_update(None, "journal_mode", "WAL")?;
    conn.execute_batch(SCHEMA)?;
    migrate(&conn)?;
    // rusqlite waits up to 5s on a lock by default, which would freeze the TUI.
    conn.busy_timeout(Duration::from_millis(250))?;
    Ok(conn)
}

/// Columns added after the first release, nullable so old rows stay valid.
const ADDED_COLUMNS: [(&str, &str); 2] = [("cost", "REAL"), ("ctx", "INTEGER")];

fn has_column(conn: &Connection, column: &str) -> rusqlite::Result<bool> {
    let mut query = conn.prepare("SELECT 1 FROM pragma_table_info('samples') WHERE name = ?1")?;
    query.exists([column])
}

/// Adds the columns a log written by an older agent-top lacks.
fn migrate(conn: &Connection) -> rusqlite::Result<()> {
    for (column, kind) in ADDED_COLUMNS {
        if !has_column(conn, column)? {
            conn.execute_batch(&format!("ALTER TABLE samples ADD COLUMN {column} {kind}"))?;
        }
    }
    Ok(())
}

struct Bucket {
    title: String,
    project: String,
    cpu_sum: f64,
    refreshes: u32,
    mem_max: u64,
    procs_max: usize,
    cost: Option<f64>,
    ctx: Option<u64>,
}

pub struct HistoryLog {
    conn: Connection,
    pending: HashMap<String, Bucket>,
    bucket_start: Option<u64>,
}

impl HistoryLog {
    pub fn open(path: &Path) -> anyhow::Result<Self> {
        Ok(Self::with_connection(open(path)?))
    }

    fn with_connection(conn: Connection) -> Self {
        Self {
            conn,
            pending: HashMap::new(),
            bucket_start: None,
        }
    }

    /// Adds one refresh to the current bucket and writes the bucket once it
    /// spans `BUCKET` seconds. On a write error the rows stay pending and the
    /// next write retries them.
    pub fn record(&mut self, ts: u64, agents: &[Agent]) -> rusqlite::Result<()> {
        for agent in agents {
            let bucket = self
                .pending
                .entry(agent_key(agent))
                .or_insert_with(|| Bucket {
                    title: String::new(),
                    project: String::new(),
                    cpu_sum: 0.0,
                    refreshes: 0,
                    mem_max: 0,
                    procs_max: 0,
                    cost: None,
                    ctx: None,
                });
            bucket.title.clone_from(&agent.title);
            bucket.project.clone_from(&agent.project);
            bucket.cpu_sum += f64::from(agent.cpu);
            bucket.refreshes += 1;
            bucket.mem_max = bucket.mem_max.max(agent.mem);
            bucket.procs_max = bucket.procs_max.max(agent.members.len());
            if let Some(ledger) = &agent.ledger {
                bucket.cost = ledger.cost.or(bucket.cost);
                bucket.ctx = ledger.context.or(bucket.ctx);
            }
        }
        let start = *self.bucket_start.get_or_insert(ts);
        if ts.saturating_sub(start) >= BUCKET {
            self.flush(ts)?;
        }
        Ok(())
    }

    /// Writes all pending rows in one transaction.
    pub fn flush(&mut self, ts: u64) -> rusqlite::Result<()> {
        if self.pending.is_empty() {
            self.bucket_start = None;
            return Ok(());
        }
        let tx = self.conn.transaction()?;
        {
            let mut insert = tx.prepare_cached(
                "INSERT INTO samples (ts, key, title, project, cpu, mem, procs, cost, ctx)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            )?;
            for (key, bucket) in &self.pending {
                insert.execute(params![
                    ts as i64,
                    key,
                    bucket.title,
                    bucket.project,
                    bucket.cpu_sum / f64::from(bucket.refreshes),
                    bucket.mem_max as i64,
                    bucket.procs_max as i64,
                    bucket.cost,
                    bucket.ctx.map(|ctx| ctx as i64),
                ])?;
            }
        }
        tx.commit()?;
        self.pending.clear();
        self.bucket_start = None;
        Ok(())
    }
}

/// One agent's usage over the report window.
#[derive(Debug)]
pub struct Usage {
    pub title: String,
    pub project: String,
    pub peak_mem: u64,
    pub avg_cpu: f64,
    pub peak_cpu: f64,
    /// The session's cost at its latest sample, from ai-ledger.
    pub cost: Option<f64>,
    pub first: u64,
    pub last: u64,
}

pub fn usage(conn: &Connection, since: u64) -> rusqlite::Result<Vec<Usage>> {
    // Titles change (T3 renames a thread after its first message), so take
    // the latest title and project in the window. Cost only grows, so its
    // maximum is the latest. A log from before the cost column has none.
    let cost = if has_column(conn, "cost")? {
        "MAX(cost)"
    } else {
        "NULL"
    };
    let mut query = conn.prepare(&format!(
        "SELECT
            (SELECT l.title FROM samples l WHERE l.key = s.key AND l.ts >= ?1
             ORDER BY l.ts DESC LIMIT 1),
            (SELECT l.project FROM samples l WHERE l.key = s.key AND l.ts >= ?1
             ORDER BY l.ts DESC LIMIT 1),
            MAX(mem), AVG(cpu), MAX(cpu), MIN(ts), MAX(ts), {cost}
         FROM samples s WHERE ts >= ?1 GROUP BY key"
    ))?;
    query
        .query_map([since as i64], |row| {
            Ok(Usage {
                title: row.get(0)?,
                project: row.get(1)?,
                peak_mem: row.get::<_, i64>(2)? as u64,
                avg_cpu: row.get(3)?,
                peak_cpu: row.get(4)?,
                first: row.get::<_, i64>(5)? as u64,
                last: row.get::<_, i64>(6)? as u64,
                cost: row.get(7)?,
            })
        })?
        .collect()
}

/// Parses `90s`, `30m`, `8h` or `2d`.
pub fn parse_duration(text: &str) -> Result<Duration, String> {
    let split = text.char_indices().last().map_or(0, |(i, _)| i);
    let (number, unit) = text.split_at(split);
    let scale = match unit {
        "s" => 1,
        "m" => 60,
        "h" => 3_600,
        "d" => 86_400,
        _ => return Err(format!("expected a number and s, m, h or d, got {text:?}")),
    };
    let value: u64 = number
        .parse()
        .map_err(|_| format!("expected a number and s, m, h or d, got {text:?}"))?;
    let secs = value
        .checked_mul(scale)
        .ok_or_else(|| format!("duration {text:?} is too long"))?;
    Ok(Duration::from_secs(secs))
}

fn fmt_span(secs: u64) -> String {
    match secs {
        0..3_600 => format!("{}m", secs / 60),
        _ => format!("{}h{:02}m", secs / 3_600, secs % 3_600 / 60),
    }
}

const TOP: usize = 10;

fn render(rows: &mut [Usage], window: Duration) -> String {
    use std::fmt::Write as _;
    let mut out = String::new();
    let header = format!(
        "{:<44} {:<20} {:>10} {:>8} {:>8} {:>8} {:>8}\n",
        "TITLE", "PROJECT", "PEAK MEM", "AVG CPU", "MAX CPU", "COST", "SEEN"
    );
    let line = |out: &mut String, u: &Usage| {
        let title: String = u.title.chars().take(44).collect();
        let project: String = u.project.chars().take(20).collect();
        let cost = u
            .cost
            .map_or_else(|| "—".to_owned(), |c| format!("${c:.2}"));
        let _ = writeln!(
            out,
            "{title:<44} {project:<20} {:>10} {:>7.1}% {:>7.1}% {cost:>8} {:>8}",
            fmt_mem(u.peak_mem),
            u.avg_cpu,
            u.peak_cpu,
            fmt_span(u.last - u.first),
        );
    };
    let _ = writeln!(
        out,
        "Last {} — {} agents logged\n",
        fmt_span(window.as_secs()),
        rows.len()
    );
    rows.sort_by_key(|u| std::cmp::Reverse(u.peak_mem));
    out.push_str("Highest peak memory\n");
    out.push_str(&header);
    rows.iter().take(TOP).for_each(|u| line(&mut out, u));
    rows.sort_by(|a, b| b.avg_cpu.total_cmp(&a.avg_cpu));
    out.push_str("\nHighest average CPU\n");
    out.push_str(&header);
    rows.iter().take(TOP).for_each(|u| line(&mut out, u));
    out
}

pub fn report(path: &Path, window: Duration) -> anyhow::Result<String> {
    if !path.exists() {
        anyhow::bail!(
            "no history at {}; run agent-top --log first",
            path.display()
        );
    }
    let conn = Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let mut rows = usage(&conn, now().saturating_sub(window.as_secs()))?;
    if rows.is_empty() {
        return Ok(format!(
            "No samples in the last {}.\n",
            fmt_span(window.as_secs())
        ));
    }
    Ok(render(&mut rows, window))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agents::{AgentKey, Member};

    fn agent(id: &str, cpu: f32, mem: u64, procs: usize) -> Agent {
        Agent {
            key: AgentKey::Thread(id.to_owned()),
            kind: "claude",
            title: format!("title {id}"),
            project: "app".to_owned(),
            model: String::new(),
            since: 0,
            cpu,
            mem,
            members: (0..procs)
                .map(|i| Member {
                    pid: i as u32,
                    start_time: 0,
                    depth: i.min(1),
                    name: "x".to_owned(),
                    cmd: "x".to_owned(),
                    cpu: 0.0,
                    mem: 0,
                })
                .collect(),
            thread_id: None,
            session_id: None,
            session_status: None,
            ledger: None,
            parent_threads: Vec::new(),
            status: None,
        }
    }

    fn memory_log() -> HistoryLog {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(SCHEMA).unwrap();
        HistoryLog::with_connection(conn)
    }

    fn count(log: &HistoryLog) -> i64 {
        log.conn
            .query_row("SELECT COUNT(*) FROM samples", [], |r| r.get(0))
            .unwrap()
    }

    #[test]
    fn buckets_keep_mean_cpu_and_peak_memory() {
        let mut log = memory_log();
        log.record(1_000, &[agent("a", 10.0, 500, 2)]).unwrap();
        log.record(1_002, &[agent("a", 30.0, 900, 4)]).unwrap();
        assert_eq!(count(&log), 0, "bucket not full yet");
        log.record(1_030, &[agent("a", 20.0, 700, 3)]).unwrap();
        assert_eq!(count(&log), 1);
        let (ts, key, cpu, mem, procs): (i64, String, f64, i64, i64) = log
            .conn
            .query_row("SELECT ts, key, cpu, mem, procs FROM samples", [], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
            })
            .unwrap();
        assert_eq!((ts, key.as_str()), (1_030, "thread:a"));
        assert_eq!(cpu, 20.0);
        assert_eq!((mem, procs), (900, 4));
    }

    #[test]
    fn flush_writes_partial_bucket() {
        let mut log = memory_log();
        log.record(1_000, &[agent("a", 1.0, 1, 1), agent("b", 2.0, 2, 1)])
            .unwrap();
        log.flush(1_001).unwrap();
        assert_eq!(count(&log), 2);
        log.flush(1_002).unwrap();
        assert_eq!(count(&log), 2, "nothing pending");
    }

    #[test]
    fn usage_reports_peaks_and_averages_in_window() {
        let mut log = memory_log();
        for (ts, a_mem, b_cpu) in [(100, 5_000, 90.0), (200, 9_000, 10.0), (300, 1_000, 50.0)] {
            log.record(ts, &[agent("a", 4.0, a_mem, 1), agent("b", b_cpu, 10, 1)])
                .unwrap();
            log.flush(ts).unwrap();
        }
        let rows = usage(&log.conn, 150).unwrap();
        assert_eq!(rows.len(), 2);
        let a = rows.iter().find(|u| u.title == "title a").unwrap();
        assert_eq!(a.peak_mem, 9_000);
        assert_eq!((a.first, a.last), (200, 300));
        let b = rows.iter().find(|u| u.title == "title b").unwrap();
        assert_eq!(b.avg_cpu, 30.0);
        assert_eq!(b.peak_cpu, 50.0);

        let mut rows = rows;
        let text = render(&mut rows, Duration::from_secs(8 * 3_600));
        let peak = text.find("Highest peak memory").unwrap();
        let cpu = text.find("Highest average CPU").unwrap();
        // "a" leads by memory, "b" leads by CPU.
        assert!(text[peak..cpu].find("title a") < text[peak..cpu].find("title b"));
        assert!(text[cpu..].find("title b") < text[cpu..].find("title a"));
    }

    #[test]
    fn logs_and_reports_latest_cost() {
        let mut log = memory_log();
        let mut a = agent("a", 1.0, 1, 1);
        for (ts, cost, ctx) in [(100, 1.25, 10), (110, 3.5, 40)] {
            a.ledger = Some(crate::ledger::Session {
                session_id: "a".to_owned(),
                cost: Some(cost),
                context: Some(ctx),
                ..Default::default()
            });
            log.record(ts, std::slice::from_ref(&a)).unwrap();
        }
        // An agent without ai-ledger data writes NULLs.
        log.record(120, &[agent("b", 1.0, 1, 1)]).unwrap();
        log.flush(130).unwrap();
        let (cost, ctx): (Option<f64>, Option<i64>) = log
            .conn
            .query_row(
                "SELECT cost, ctx FROM samples WHERE key = 'thread:a'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!((cost, ctx), (Some(3.5), Some(40)));
        let mut rows = usage(&log.conn, 0).unwrap();
        let b = rows.iter().find(|u| u.title == "title b").unwrap();
        assert_eq!(b.cost, None);
        let text = render(&mut rows, Duration::from_secs(60));
        assert!(text.contains("COST") && text.contains("$3.50"), "{text}");
    }

    #[test]
    fn migrates_a_log_without_cost_columns() {
        let dir = std::env::temp_dir().join(format!("agent-top-migrate-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("history.sqlite");
        {
            let old = Connection::open(&path).unwrap();
            old.execute_batch(
                "CREATE TABLE samples (ts INTEGER NOT NULL, key TEXT NOT NULL,
                    title TEXT NOT NULL, project TEXT NOT NULL, cpu REAL NOT NULL,
                    mem INTEGER NOT NULL, procs INTEGER NOT NULL);
                 INSERT INTO samples VALUES (100, 'pid:1@0', 'old', 'app', 1.0, 5, 1);",
            )
            .unwrap();
            // A read-only report of the old file has no cost.
            assert_eq!(usage(&old, 0).unwrap()[0].cost, None);
        }
        let mut log = HistoryLog::open(&path).unwrap();
        assert!(has_column(&log.conn, "cost").unwrap() && has_column(&log.conn, "ctx").unwrap());
        log.record(200, &[agent("a", 1.0, 1, 1)]).unwrap();
        log.flush(200).unwrap();
        assert_eq!(count(&log), 2);
        drop(log);
        // Opening again does not try to add the columns twice.
        HistoryLog::open(&path).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn parses_durations() {
        assert_eq!(parse_duration("8h"), Ok(Duration::from_secs(28_800)));
        assert_eq!(parse_duration("30m"), Ok(Duration::from_secs(1_800)));
        assert_eq!(parse_duration("2d"), Ok(Duration::from_secs(172_800)));
        assert!(parse_duration("8").is_err());
        assert!(parse_duration("h").is_err());
        assert!(parse_duration("").is_err());
        assert!(parse_duration("999999999999999d").is_err());
    }

    #[test]
    fn usage_takes_latest_title_not_peak_row() {
        let mut log = memory_log();
        let mut early = agent("a", 1.0, 900, 1);
        early.title = "first message".to_owned();
        let mut late = agent("a", 50.0, 100, 1);
        late.title = "Renamed thread".to_owned();
        log.record(100, &[early]).unwrap();
        log.flush(100).unwrap();
        log.record(200, &[late]).unwrap();
        log.flush(200).unwrap();
        let rows = usage(&log.conn, 0).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].title, "Renamed thread");
        assert_eq!(rows[0].peak_mem, 900);
    }

    #[test]
    fn pid_keys_include_start_time() {
        let mut first = agent("x", 0.0, 0, 1);
        first.key = AgentKey::Pid(7);
        first.members[0].start_time = 100;
        let mut reused = agent("x", 0.0, 0, 1);
        reused.key = AgentKey::Pid(7);
        reused.members[0].start_time = 200;
        assert_ne!(agent_key(&first), agent_key(&reused));
    }
}
