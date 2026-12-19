use crate::config::Config;
use crate::model::{Proc, Snapshot};
use crate::util::now_secs;
use crate::{docker, heavyslot};
use libproc::pid_rusage::{RUsageInfoV2, pidrusage};
use sysinfo::{ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};

pub struct Collector {
    sys: System,
    primed: bool,
}

impl Default for Collector {
    fn default() -> Self {
        Self::new()
    }
}

impl Collector {
    pub fn new() -> Self {
        Collector {
            sys: System::new(),
            primed: false,
        }
    }

    fn refresh(&mut self) {
        let kind = ProcessRefreshKind::nothing()
            .with_cpu()
            .with_memory()
            .with_cmd(UpdateKind::OnlyIfNotSet)
            .with_cwd(UpdateKind::OnlyIfNotSet);
        self.sys.refresh_processes_specifics(ProcessesToUpdate::All, true, kind);
        self.sys.refresh_memory();
    }

    /// CPU percentages need two samples; the first call waits one sampling interval.
    pub fn snapshot(&mut self, cfg: &Config) -> Snapshot {
        if !self.primed {
            self.refresh();
            std::thread::sleep(sysinfo::MINIMUM_CPU_UPDATE_INTERVAL.max(std::time::Duration::from_millis(500)));
            self.primed = true;
        }
        self.refresh();
        let mut roots: std::collections::HashMap<String, Option<String>> = std::collections::HashMap::new();
        let processes: Vec<Proc> = self
            .sys
            .processes()
            .values()
            .map(|p| {
                let pid = p.pid().as_u32();
                let cwd = p.cwd().map(|c| c.to_string_lossy().into_owned());
                let repo_root = cwd
                    .as_ref()
                    .and_then(|c| roots.entry(c.clone()).or_insert_with(|| repo_root_of(c)).clone());
                let usage = pidrusage::<RUsageInfoV2>(pid as i32).ok();
                Proc {
                    repo_root,
                    disk_io_bytes: usage
                        .as_ref()
                        .map_or(0, |r| r.ri_diskio_bytesread + r.ri_diskio_byteswritten),
                    pid,
                    ppid: p.parent().map(|pp| pp.as_u32()).unwrap_or(0),
                    name: p.name().to_string_lossy().into_owned(),
                    cmd: p.cmd().iter().map(|a| a.to_string_lossy().into_owned()).collect(),
                    cwd,
                    started_at: p.start_time(),
                    cpu_percent: p.cpu_usage(),
                    cpu_time_ms: p.accumulated_cpu_time(),
                    rss_bytes: p.memory(),
                    footprint_bytes: usage.as_ref().map(|r| r.ri_phys_footprint),
                }
            })
            .collect();
        let load = System::load_average();
        let mut problems = Vec::new();
        let docker = docker::read(&processes, &cfg.classify);
        if docker.as_ref().is_some_and(|d| !d.containers_known) {
            problems.push("Docker VM is running but the docker CLI could not list containers".to_string());
        }
        let (slots, slots_unreadable) = match heavyslot::read(&cfg.heavy_slot) {
            Ok(status) => (status, false),
            Err(e) => {
                problems.push(format!("Heavy-slot status unreadable, automatic cleanup paused: {e}"));
                (heavyslot::SlotStatus::default(), true)
            }
        };
        let mem_total = self.sys.total_memory();
        let mem_used = self.sys.used_memory().min(mem_total);
        Snapshot {
            taken_at: now_secs(),
            cores: std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1),
            load: [load.one, load.five, load.fifteen],
            mem_total,
            mem_used,
            mem_available: mem_total - mem_used,
            swap_used: self.sys.used_swap(),
            mem_pressure: sysctl_i32("kern.memorystatus_vm_pressure_level")
                .map(|v| v as u8)
                .unwrap_or(0),
            processes,
            slot_holds: slots.holds,
            slot_capacity: slots.capacity,
            slots_unreadable,
            launchd_jobs: launchd_job_pids(),
            disk: None,
            docker,
            problems,
        }
    }
}

/// Nearest ancestor directory that holds `.git` (a directory, or a file in a linked worktree).
pub fn repo_root_of(dir: &str) -> Option<String> {
    let mut path = std::path::Path::new(dir);
    loop {
        if path.join(".git").exists() {
            return Some(path.to_string_lossy().into_owned());
        }
        path = path.parent()?;
    }
}

/// First column of `launchctl list`: the pid of each running job in this user's domain.
fn launchd_job_pids() -> Vec<u32> {
    let argv = ["launchctl".to_string(), "list".to_string()];
    crate::util::run(&argv, None, std::time::Duration::from_secs(10))
        .unwrap_or_default()
        .lines()
        .filter_map(|l| l.split_whitespace().next()?.parse().ok())
        .collect()
}

fn sysctl_i32(name: &str) -> Option<i32> {
    let cname = std::ffi::CString::new(name).ok()?;
    let mut value: i32 = 0;
    let mut size = std::mem::size_of::<i32>();
    let rc = unsafe {
        libc::sysctlbyname(
            cname.as_ptr(),
            (&mut value as *mut i32).cast(),
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    (rc == 0).then_some(value)
}
