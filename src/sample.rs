//! Turns the live `sysinfo` process table into plain snapshot rows, so the
//! grouping logic in `agents` works on data that tests can build by hand.

use sysinfo::{Process, System, Uid};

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
    /// Physical footprint in bytes on macOS (what Activity Monitor shows),
    /// resident memory elsewhere or when the footprint cannot be read.
    pub mem: u64,
    /// Start time in seconds since the Unix epoch.
    pub start_time: u64,
    /// Owner of the process.
    pub user: Option<Uid>,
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
            mem: footprint(pid.as_u32()).unwrap_or_else(|| process.memory()),
            start_time: process.start_time(),
            user: process.user_id().cloned(),
        })
        .collect()
}

/// The user that runs agent-top.
pub fn current_user(sys: &System) -> Option<Uid> {
    let pid = sysinfo::get_current_pid().ok()?;
    sys.process(pid)?.user_id().cloned()
}

/// Reads `ri_phys_footprint`, which counts memory shared with other
/// processes only once. Fails for processes of other users.
#[cfg(target_os = "macos")]
fn footprint(pid: u32) -> Option<u64> {
    let mut info = std::mem::MaybeUninit::<libc::rusage_info_v2>::uninit();
    // SAFETY: RUSAGE_INFO_V2 tells the kernel to write one `rusage_info_v2`
    // into `info`, which is sized and aligned for it.
    let ok = unsafe {
        libc::proc_pid_rusage(
            i32::try_from(pid).ok()?,
            libc::RUSAGE_INFO_V2,
            info.as_mut_ptr().cast(),
        )
    } == 0;
    // SAFETY: the call succeeded, so the kernel filled `info`.
    ok.then(|| unsafe { info.assume_init() }.ri_phys_footprint)
}

#[cfg(not(target_os = "macos"))]
fn footprint(_pid: u32) -> Option<u64> {
    None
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
