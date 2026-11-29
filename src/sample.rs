//! Turns the live `sysinfo` process table into plain snapshot rows, so the
//! grouping logic in `agents` works on data that tests can build by hand.

use sysinfo::{Process, System};

const THREAD_ENV: &str = "T3CODE_THREAD_ID";

/// One process as seen in a single refresh.
#[derive(Clone, Debug, Default)]
pub struct Proc {
    pub pid: u32,
    pub parent: Option<u32>,
    pub name: String,
    pub cmd: Vec<String>,
    pub cwd: Option<String>,
    /// Value of `T3CODE_THREAD_ID` in the process environment.
    pub thread_id: Option<String>,
    /// Percent of one core.
    pub cpu: f32,
    /// Resident memory in bytes.
    pub mem: u64,
    /// Start time in seconds since the Unix epoch.
    pub start_time: u64,
}

pub fn snapshot(sys: &System) -> Vec<Proc> {
    sys.processes()
        .iter()
        .map(|(pid, process)| Proc {
            pid: pid.as_u32(),
            parent: process.parent().map(|parent| parent.as_u32()),
            name: process.name().to_string_lossy().into_owned(),
            cmd: process
                .cmd()
                .iter()
                .map(|arg| arg.to_string_lossy().into_owned())
                .collect(),
            cwd: process.cwd().map(|cwd| cwd.to_string_lossy().into_owned()),
            thread_id: thread_id(process),
            cpu: process.cpu_usage(),
            mem: process.memory(),
            start_time: process.start_time(),
        })
        .collect()
}

fn thread_id(process: &Process) -> Option<String> {
    process.environ().iter().find_map(|entry| {
        entry
            .to_str()?
            .strip_prefix(THREAD_ENV)?
            .strip_prefix('=')
            .map(str::to_owned)
    })
}
