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
        let processes: Vec<Proc> = self
            .sys
            .processes()
            .values()
            .map(|p| {
                let pid = p.pid().as_u32();
                Proc {
                    pid,
                    ppid: p.parent().map(|pp| pp.as_u32()).unwrap_or(0),
                    name: p.name().to_string_lossy().into_owned(),
                    cmd: p.cmd().iter().map(|a| a.to_string_lossy().into_owned()).collect(),
                    cwd: p.cwd().map(|c| c.to_string_lossy().into_owned()),
                    started_at: p.start_time(),
                    cpu_percent: p.cpu_usage(),
                    cpu_time_ms: p.accumulated_cpu_time(),
                    rss_bytes: p.memory(),
                    footprint_bytes: pidrusage::<RUsageInfoV2>(pid as i32).ok().map(|r| r.ri_phys_footprint),
                }
            })
            .collect();
        let load = System::load_average();
        let docker = docker::read(&processes, &cfg.classify);
        Snapshot {
            taken_at: now_secs(),
            cores: std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1),
            load: [load.one, load.five, load.fifteen],
            mem_total: self.sys.total_memory(),
            mem_used: self.sys.used_memory(),
            mem_available: self.sys.available_memory(),
            swap_used: self.sys.used_swap(),
            processes,
            slot_holds: heavyslot::read(&cfg.heavy_slot).unwrap_or_default(),
            docker,
        }
    }
}
