//! What other agents can ask before starting heavy work: is the machine busy,
//! is a slot free. The menu bar app writes this state each check, so a query
//! is a file read rather than a fresh scan. Only numbers and value-free
//! summaries go in: other agents read it.

use crate::config::{Config, data_dir};
use crate::model::Snapshot;
use crate::rules::{Finding, Tier};
use crate::util::now_secs;
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct LaneStatus {
    pub slots: Option<u32>,
    pub held: u32,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Brief {
    pub tier: Tier,
    pub summary: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct MachineStatus {
    pub taken_at: u64,
    pub cores: usize,
    pub load: [f64; 3],
    pub mem_total: u64,
    pub mem_available: u64,
    pub mem_pressure: u8,
    pub lanes: BTreeMap<String, LaneStatus>,
    pub findings: Vec<Brief>,
    /// Test runs in progress, by package and targets (no paths outside the repository).
    #[serde(default)]
    pub test_runs: Vec<RunBrief>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct RunBrief {
    pub rel_dir: String,
    pub checkout: u64,
    pub targets: Vec<String>,
}

/// The run an agent is about to start.
pub type RunRequest = RunBrief;

impl RunBrief {
    /// The request for a run of `targets` started in `dir`; `None` outside a repository.
    pub fn for_dir(dir: &str, targets: Vec<String>) -> Option<RunBrief> {
        let root = crate::collect::repo_root_of(dir)?;
        Some(RunBrief {
            rel_dir: crate::testruns::relative_dir(&root, dir),
            checkout: crate::testruns::checkout_id(&root),
            targets: targets
                .into_iter()
                .map(|t| t.trim_start_matches("./").trim_end_matches('/').to_string())
                .collect(),
        })
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Verdict {
    pub go: bool,
    pub reasons: Vec<String>,
    /// Seconds since the status was taken.
    pub status_age_secs: u64,
}

pub fn status_from(s: &Snapshot, findings: &[Finding], cfg: &Config) -> MachineStatus {
    let mut lanes: BTreeMap<String, LaneStatus> = s
        .slot_capacity
        .iter()
        .map(|(lane, slots)| {
            (
                lane.clone(),
                LaneStatus {
                    slots: Some(*slots),
                    held: 0,
                },
            )
        })
        .collect();
    for h in &s.slot_holds {
        lanes.entry(h.lane.clone()).or_default().held += 1;
    }
    MachineStatus {
        taken_at: s.taken_at,
        cores: s.cores,
        load: s.load,
        mem_total: s.mem_total,
        mem_available: s.mem_available,
        mem_pressure: s.mem_pressure,
        lanes,
        findings: findings
            .iter()
            .map(|f| Brief {
                tier: f.tier,
                summary: f.summary.clone(),
            })
            .collect(),
        test_runs: crate::testruns::runs(s, cfg)
            .into_iter()
            .map(|r| RunBrief {
                rel_dir: r.rel_dir,
                checkout: r.checkout,
                targets: r.targets,
            })
            .collect(),
    }
}

/// Whether to start a heavy run now. `lane` names the heavy-run lane it would
/// take; `run` describes a test run, to check it against runs already going.
pub fn should_run(st: &MachineStatus, lane: Option<&str>, run: Option<&RunRequest>, cfg: &Config) -> Verdict {
    let mut reasons = Vec::new();
    if let Some(run) = run {
        let same = st.test_runs.iter().filter(|r| {
            r.checkout == run.checkout
                && r.rel_dir == run.rel_dir
                && crate::testruns::targets_overlap(&r.targets, &run.targets)
        });
        let n = same.count();
        if n > 0 {
            reasons.push(format!(
                "{n} overlapping test run(s) already going in {} of this checkout; wait for its result",
                run.rel_dir
            ));
        }
    }
    let per_core = st.load[0] / st.cores.max(1) as f64;
    if per_core > cfg.agent.busy_load_per_core {
        reasons.push(format!(
            "load {:.0} on {} cores is above {:.1} per core",
            st.load[0], st.cores, cfg.agent.busy_load_per_core
        ));
    }
    if st.mem_pressure >= 2 {
        reasons.push("the kernel reports memory pressure".into());
    }
    if let Some(lane) = lane
        && let Some(l) = st.lanes.get(lane)
        && let Some(slots) = l.slots
        && l.held >= slots
    {
        reasons.push(format!("all {slots} {lane} slots are held"));
    }
    Verdict {
        go: reasons.is_empty(),
        reasons,
        status_age_secs: now_secs().saturating_sub(st.taken_at),
    }
}

pub fn state_path() -> std::path::PathBuf {
    data_dir().join("state.json")
}

pub fn write_state(st: &MachineStatus) -> Result<()> {
    let tmp = data_dir().join("state.json.tmp");
    std::io::Write::write_all(
        &mut crate::actions::private_file(&tmp, false)?,
        serde_json::to_vec(st)?.as_slice(),
    )?;
    std::fs::rename(tmp, state_path())?;
    Ok(())
}

/// The state the menu bar app wrote, when it is at most `max_age_secs` old.
pub fn read_fresh(max_age_secs: u64) -> Option<MachineStatus> {
    let st: MachineStatus = serde_json::from_slice(&std::fs::read(state_path()).ok()?).ok()?;
    (now_secs().saturating_sub(st.taken_at) <= max_age_secs).then_some(st)
}

/// The menu bar app's state when fresh, else a scan taken now.
pub fn current(cfg: &Config) -> MachineStatus {
    if let Some(st) = read_fresh(cfg.agent.state_max_age_secs) {
        return st;
    }
    let s = crate::collect::Collector::new().snapshot(cfg);
    let findings = crate::rules::evaluate(&s, cfg);
    status_from(&s, &findings, cfg)
}

pub fn render(st: &MachineStatus) -> String {
    let gib = |b: u64| b as f64 / (1u64 << 30) as f64;
    let mut out = format!(
        "load {:.1}/{:.1}/{:.1} on {} cores · {:.0}G of {:.0}G available · pressure {}\n",
        st.load[0],
        st.load[1],
        st.load[2],
        st.cores,
        gib(st.mem_available),
        gib(st.mem_total),
        st.mem_pressure
    );
    for (lane, l) in &st.lanes {
        match l.slots {
            Some(slots) => out.push_str(&format!("slots {lane}: {}/{slots} held\n", l.held)),
            None => out.push_str(&format!("slots {lane}: {} held\n", l.held)),
        }
    }
    for r in &st.test_runs {
        let targets = if r.targets.is_empty() {
            "whole suite".into()
        } else {
            r.targets.join(" ")
        };
        out.push_str(&format!("test run in {}: {targets}\n", r.rel_dir));
    }
    for f in &st.findings {
        out.push_str(&format!("{:?}: {}\n", f.tier, f.summary));
    }
    out
}
