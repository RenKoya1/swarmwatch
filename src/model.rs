use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct Proc {
    pub pid: u32,
    pub ppid: u32,
    pub name: String,
    pub cmd: Vec<String>,
    pub cwd: Option<String>,
    /// Unix seconds. Together with `pid` it identifies a process across PID reuse.
    pub started_at: u64,
    pub cpu_percent: f32,
    /// Total CPU time consumed since start, in milliseconds.
    pub cpu_time_ms: u64,
    pub rss_bytes: u64,
    /// macOS physical footprint (what Activity Monitor calls Memory); `None` when unreadable.
    pub footprint_bytes: Option<u64>,
    /// Nearest ancestor of `cwd` holding `.git`: the checkout the process works in.
    #[serde(default)]
    pub repo_root: Option<String>,
    /// Bytes read from and written to disk since start; 0 when unreadable.
    #[serde(default)]
    pub disk_io_bytes: u64,
}

impl Proc {
    pub fn memory_bytes(&self) -> u64 {
        self.footprint_bytes.unwrap_or(self.rss_bytes)
    }

    pub fn age_secs(&self, now: u64) -> u64 {
        now.saturating_sub(self.started_at)
    }

    pub fn command_line(&self) -> String {
        if self.cmd.is_empty() {
            self.name.clone()
        } else {
            self.cmd.join(" ")
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct SlotHold {
    pub lane: String,
    pub pid: u32,
    pub command: String,
    pub cwd: String,
    /// Unix seconds.
    pub granted_at: f64,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Container {
    pub name: String,
    pub project: Option<String>,
    pub mem_bytes: u64,
    pub cpu_percent: f32,
    pub restart_policy: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct DockerState {
    pub vm_pid: Option<u32>,
    pub vm_bytes: u64,
    pub containers: Vec<Container>,
    /// False when the docker CLI could not list containers; `containers` is then unknown.
    pub containers_known: bool,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct Snapshot {
    pub taken_at: u64,
    pub cores: usize,
    pub load: [f64; 3],
    pub mem_total: u64,
    /// App memory + wired + compressed: Activity Monitor's "Memory Used".
    pub mem_used: u64,
    /// `mem_total - mem_used`: what apps can still get, file cache included.
    pub mem_available: u64,
    pub swap_used: u64,
    /// Kernel memory pressure: 1 normal, 2 warning, 4 critical, 0 unknown.
    pub mem_pressure: u8,
    pub processes: Vec<Proc>,
    pub slot_holds: Vec<SlotHold>,
    /// Slots per heavy-run lane, when the queue reports them.
    #[serde(default)]
    pub slot_capacity: std::collections::BTreeMap<String, u32>,
    /// A heavy-slot command is configured but could not be read: live work is unknown.
    pub slots_unreadable: bool,
    /// Pids launchd runs as jobs: their parent is pid 1 by design, not because it exited.
    pub launchd_jobs: Vec<u32>,
    pub docker: Option<DockerState>,
    /// Latest worktree and store scan; filled in by the caller, as it is slow.
    #[serde(default)]
    pub disk: Option<crate::disk::DiskState>,
    /// Integrations that failed during this snapshot, for display.
    pub problems: Vec<String>,
}

impl Snapshot {
    pub fn process(&self, pid: u32) -> Option<&Proc> {
        self.processes.iter().find(|p| p.pid == pid)
    }

    /// `pid` and every process below it.
    pub fn tree(&self, pid: u32) -> Vec<&Proc> {
        let mut out: Vec<&Proc> = self.process(pid).into_iter().collect();
        let mut i = 0;
        while i < out.len() {
            let parent = out[i].pid;
            out.extend(self.processes.iter().filter(|p| p.ppid == parent && p.pid != parent));
            i += 1;
        }
        out
    }

    pub fn ancestors(&self, pid: u32) -> Vec<&Proc> {
        let mut out = Vec::new();
        let mut current = self.process(pid);
        while let Some(p) = current {
            if p.ppid == 0 || p.ppid == p.pid || out.len() > 64 {
                break;
            }
            current = self.process(p.ppid);
            if let Some(parent) = current {
                out.push(parent);
            }
        }
        out
    }
}

pub fn gib(bytes: u64) -> f64 {
    bytes as f64 / (1024.0 * 1024.0 * 1024.0)
}

pub fn human_bytes(bytes: u64) -> String {
    let g = gib(bytes);
    if g >= 10.0 {
        format!("{g:.0}G")
    } else if g >= 1.0 {
        format!("{g:.1}G")
    } else {
        format!("{:.0}M", bytes as f64 / (1024.0 * 1024.0))
    }
}

pub fn human_duration(secs: u64) -> String {
    if secs >= 86_400 {
        format!("{}d{}h", secs / 86_400, (secs % 86_400) / 3600)
    } else if secs >= 3600 {
        format!("{}h{}m", secs / 3600, (secs % 3600) / 60)
    } else if secs >= 60 {
        format!("{}m", secs / 60)
    } else {
        format!("{secs}s")
    }
}
