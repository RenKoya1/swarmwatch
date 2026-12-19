//! What changes between checks. One snapshot cannot tell a long run from a
//! stuck one: both are old and busy. Across checks, a run that is working
//! moves CPU time, disk I/O or its set of processes; a stuck one does not.

use crate::model::Snapshot;
use serde::Serialize;
use std::collections::{BTreeSet, HashMap};

/// A process across PID reuse.
pub type Key = (u32, u64);

#[derive(Clone, Copy)]
struct Sample {
    cpu_ms: u64,
    io: u64,
}

struct RootState {
    first_seen: u64,
    last_cpu: u64,
    last_io: u64,
    /// Last check at which the run was *not* one process spinning alone.
    last_not_spinning: u64,
    pids: BTreeSet<u32>,
    recent_cores: f64,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub enum Activity {
    /// Not watched long enough to judge.
    Unknown,
    Working {
        /// CPU cores used over the last interval.
        cores: f64,
    },
    /// One process at a full core, nothing else moving, no disk I/O.
    Spinning { secs: u64 },
    /// No CPU and no disk I/O at all.
    Stalled { secs: u64 },
}

#[derive(Default)]
pub struct Tracker {
    last_t: u64,
    samples: HashMap<Key, Sample>,
    roots: HashMap<Key, RootState>,
    /// Since when Docker's VM has had no container and little CPU.
    pub docker_quiet_since: Option<u64>,
    /// Since when Spotlight's indexers have used more than the configured CPU.
    pub spotlight_busy_since: Option<u64>,
}

const IO_PROGRESS_BYTES: u64 = 64 * 1024;

impl Tracker {
    /// Records this snapshot; `watched` are the roots whose activity is judged.
    pub fn update(&mut self, s: &Snapshot, watched: &[Key]) {
        let t = s.taken_at;
        let dt = t.saturating_sub(self.last_t).max(1) as f64;
        let first = self.last_t == 0;
        let mut rates: HashMap<u32, (f64, u64)> = HashMap::new();
        let mut next = HashMap::with_capacity(s.processes.len());
        for p in &s.processes {
            let key = (p.pid, p.started_at);
            let now = Sample {
                cpu_ms: p.cpu_time_ms,
                io: p.disk_io_bytes,
            };
            if let Some(prev) = self.samples.get(&key) {
                let cores = now.cpu_ms.saturating_sub(prev.cpu_ms) as f64 / 1000.0 / dt;
                rates.insert(p.pid, (cores, now.io.saturating_sub(prev.io)));
            }
            next.insert(key, now);
        }
        self.samples = next;
        self.roots.retain(|k, _| watched.contains(k));
        for &key in watched {
            let tree = s.tree(key.0);
            let pids: BTreeSet<u32> = tree.iter().map(|p| p.pid).collect();
            let (cores, io, max_one) = tree.iter().fold((0.0, 0u64, 0.0f64), |(c, i, m), p| {
                let (r, d) = rates.get(&p.pid).copied().unwrap_or((0.0, 0));
                (c + r, i + d, m.max(r))
            });
            let state = self.roots.entry(key).or_insert_with(|| RootState {
                first_seen: t,
                last_cpu: t,
                last_io: t,
                last_not_spinning: t,
                pids: pids.clone(),
                recent_cores: 0.0,
            });
            if first {
                continue;
            }
            if cores > 0.02 {
                state.last_cpu = t;
            }
            if io > IO_PROGRESS_BYTES {
                state.last_io = t;
            }
            let spinning_now = max_one >= 0.9 && cores - max_one < 0.1 && io <= IO_PROGRESS_BYTES && pids == state.pids;
            if !spinning_now {
                state.last_not_spinning = t;
            }
            state.pids = pids;
            state.recent_cores = cores;
        }
        self.last_t = t;
    }

    /// A run is judged stuck only after `stuck_secs` of the same behaviour.
    pub fn activity(&self, key: Key, now: u64, stuck_secs: u64) -> Activity {
        let Some(st) = self.roots.get(&key) else {
            return Activity::Unknown;
        };
        if now.saturating_sub(st.first_seen) < stuck_secs {
            return Activity::Unknown;
        }
        let idle = now.saturating_sub(st.last_cpu.max(st.last_io));
        if idle >= stuck_secs {
            return Activity::Stalled { secs: idle };
        }
        let spinning = now.saturating_sub(st.last_not_spinning);
        if spinning >= stuck_secs {
            return Activity::Spinning { secs: spinning };
        }
        Activity::Working { cores: st.recent_cores }
    }

    pub fn activities(&self, now: u64, stuck_secs: u64) -> HashMap<Key, Activity> {
        self.roots
            .keys()
            .map(|&k| (k, self.activity(k, now, stuck_secs)))
            .collect()
    }
}
