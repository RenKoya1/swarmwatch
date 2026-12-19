use crate::classify::{Kind, classify, in_temp_dir};
use crate::config::Config;
use crate::groups::{top_by_cpu, top_by_memory};
use crate::model::{Snapshot, human_bytes, human_duration};
use crate::privacy::{plain_label, summarize_command};
use crate::testruns::{self, test_targets};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Tier {
    /// Safe to run without asking: decided from facts that cannot belong to live work.
    Auto,
    /// Shown with a button; runs only when the person approves.
    Propose,
    /// Explanation only.
    Info,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Action {
    /// SIGTERM the tree, then SIGKILL what remains. `started_at` guards against PID reuse.
    KillTree {
        pid: u32,
        started_at: u64,
    },
    /// Stop the containers and set their restart policy to `no`.
    StopContainers {
        names: Vec<String>,
    },
    QuitDockerDesktop,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Finding {
    /// Stable for the same situation across checks.
    pub id: String,
    pub tier: Tier,
    pub title: String,
    /// Shown on this machine only; may contain full command lines.
    pub detail: String,
    /// The only text about this finding that is sent to the AI: built from
    /// names and numbers, never from argument values (see `privacy`).
    pub summary: String,
    pub action: Option<Action>,
    pub reclaim_bytes: u64,
}

pub fn evaluate(s: &Snapshot, cfg: &Config) -> Vec<Finding> {
    let mut out = Vec::new();
    let held = slot_held_pids(s);
    orphan_dev_processes(s, cfg, &held, &mut out);
    long_slot_holds(s, cfg, &mut out);
    long_test_runs(s, cfg, &held, &mut out);
    duplicate_test_runs(s, cfg, &mut out);
    docker_vm(s, cfg, &mut out);
    pressure(s, cfg, &mut out);
    out.extend(problem_findings(s));
    out.sort_by(|a, b| a.tier.cmp(&b.tier).then(b.reclaim_bytes.cmp(&a.reclaim_bytes)));
    out
}

/// Slot holders and everything they started: work an agent is waiting on.
fn slot_held_pids(s: &Snapshot) -> HashSet<u32> {
    s.slot_holds.iter().flat_map(|h| s.tree(h.pid)).map(|p| p.pid).collect()
}

fn tree_memory(s: &Snapshot, pid: u32) -> u64 {
    s.tree(pid).iter().map(|p| p.memory_bytes()).sum()
}

fn short(cmd: &str, max: usize) -> String {
    if cmd.chars().count() <= max {
        cmd.to_string()
    } else {
        format!("{}…", cmd.chars().take(max).collect::<String>())
    }
}

fn orphan_dev_processes(s: &Snapshot, cfg: &Config, held: &HashSet<u32>, out: &mut Vec<Finding>) {
    // Without the slot list, a slot holder cannot be told from a leftover.
    if s.slots_unreadable {
        return;
    }
    for p in s
        .processes
        .iter()
        .filter(|p| p.ppid == 1 && !s.launchd_jobs.contains(&p.pid))
    {
        let kind = classify(p, &cfg.classify);
        if !kind.is_dev_tooling() {
            continue;
        }
        // An inline `node -e` is only known to be a leftover when it ran from a temporary directory.
        if kind == Kind::InlineScript && !in_temp_dir(p, &cfg.classify) {
            continue;
        }
        if p.age_secs(s.taken_at) < cfg.orphan_min_age_secs || held.contains(&p.pid) {
            continue;
        }
        let tree = s.tree(p.pid);
        if tree
            .iter()
            .any(|t| cfg.is_protected(&t.command_line()) || held.contains(&t.pid))
        {
            continue;
        }
        let reclaim = tree_memory(s, p.pid);
        let tier = if cfg.classify.auto_kinds.contains(&kind) {
            Tier::Auto
        } else {
            Tier::Propose
        };
        out.push(Finding {
            id: format!("orphan:{}:{}", p.pid, p.started_at),
            tier,
            title: format!(
                "Leftover {} (parent exited {} ago)",
                kind.label(),
                human_duration(p.age_secs(s.taken_at))
            ),
            detail: format!(
                "pid {} with {} process(es), {}: {}",
                p.pid,
                tree.len(),
                human_bytes(reclaim),
                short(&p.command_line(), 140)
            ),
            summary: format!(
                "Leftover {} whose parent exited {} ago, {} processes, {}: {}",
                kind.label(),
                human_duration(p.age_secs(s.taken_at)),
                tree.len(),
                human_bytes(reclaim),
                summarize_command(&p.command_line())
            ),
            action: Some(Action::KillTree {
                pid: p.pid,
                started_at: p.started_at,
            }),
            reclaim_bytes: reclaim,
        });
    }
}

fn long_slot_holds(s: &Snapshot, cfg: &Config, out: &mut Vec<Finding>) {
    for h in &s.slot_holds {
        let held_for = (s.taken_at as f64 - h.granted_at).max(0.0) as u64;
        if held_for < cfg.long_slot_secs {
            continue;
        }
        let Some(p) = s.process(h.pid) else { continue };
        if cfg.is_protected(&p.command_line()) {
            continue;
        }
        let busy = busy_ratio(s, h.pid);
        let scope = if runs_whole_suite(&h.command) {
            " It names no test files, so it runs the whole suite."
        } else {
            ""
        };
        out.push(Finding {
            id: format!("slot:{}:{}", h.pid, p.started_at),
            tier: Tier::Propose,
            title: format!("{} slot held for {}", h.lane, human_duration(held_for)),
            detail: format!(
                "{} in {} (busiest process {:.0}% of one core on average).{}",
                short(&h.command, 140),
                h.cwd,
                busy * 100.0,
                scope
            ),
            summary: format!(
                "{} slot held for {} by `{}` (busiest process {:.0}% of one core on average).{}",
                h.lane,
                human_duration(held_for),
                summarize_command(&h.command),
                busy * 100.0,
                scope
            ),
            action: Some(Action::KillTree {
                pid: h.pid,
                started_at: p.started_at,
            }),
            reclaim_bytes: tree_memory(s, h.pid),
        });
    }
}

/// Highest average CPU use (CPU time / wall time) of any process in the tree.
pub fn busy_ratio(s: &Snapshot, pid: u32) -> f64 {
    s.tree(pid)
        .iter()
        .map(|p| {
            let age = p.age_secs(s.taken_at).max(1) as f64;
            p.cpu_time_ms as f64 / 1000.0 / age
        })
        .fold(0.0, f64::max)
}

/// True when a vitest/jest command names no test file or directory. A `-t`
/// name pattern still loads every file, so it does not count as a filter.
pub fn runs_whole_suite(command: &str) -> bool {
    test_targets(command).is_some_and(|t| t.is_empty())
}

fn duplicate_test_runs(s: &Snapshot, cfg: &Config, out: &mut Vec<Finding>) {
    let runs = testruns::runs(s, cfg);
    for group in testruns::overlapping_groups(&runs) {
        let same_checkout = group.iter().all(|r| r.checkout == group[0].checkout);
        let mut pids: Vec<u32> = group.iter().map(|r| r.pid).collect();
        pids.sort();
        let dir = plain_label(&group[0].rel_dir);
        let lines: Vec<String> = group
            .iter()
            .map(|r| {
                let targets = if r.targets.is_empty() {
                    "whole suite".into()
                } else {
                    r.targets.join(" ")
                };
                format!("{} [{}] for {}", r.owner, targets, human_duration(r.age_secs))
            })
            .collect();
        let advice = if same_checkout {
            "They test the same code: one result is enough, so the later ones can wait."
        } else {
            "They test different checkouts, so each result counts, but they compete for the same cores."
        };
        out.push(Finding {
            id: format!("dup:{}", pids.iter().map(u32::to_string).collect::<Vec<_>>().join("-")),
            tier: Tier::Info,
            title: format!("{} test runs overlap in {}", group.len(), dir),
            detail: format!("{} {}", lines.join("; "), advice),
            summary: format!(
                "{} test runs of overlapping targets in package {} ({}). {}",
                group.len(),
                dir,
                if same_checkout {
                    "same checkout"
                } else {
                    "different checkouts"
                },
                advice
            ),
            action: None,
            reclaim_bytes: 0,
        });
    }
}

fn long_test_runs(s: &Snapshot, cfg: &Config, held: &HashSet<u32>, out: &mut Vec<Finding>) {
    for p in &s.processes {
        if classify(p, &cfg.classify) != Kind::TestRunner || held.contains(&p.pid) {
            continue;
        }
        let parent_is_runner = s
            .process(p.ppid)
            .is_some_and(|pp| classify(pp, &cfg.classify) == Kind::TestRunner);
        if parent_is_runner || p.ppid == 1 {
            continue;
        }
        let age = p.age_secs(s.taken_at);
        if age < cfg.long_test_secs || cfg.is_protected(&p.command_line()) {
            continue;
        }
        let line = p.command_line();
        let scope = if runs_whole_suite(&line) {
            " It names no test files, so it runs the whole suite."
        } else {
            ""
        };
        out.push(Finding {
            id: format!("test:{}:{}", p.pid, p.started_at),
            tier: Tier::Propose,
            title: format!("Test run going for {}", human_duration(age)),
            detail: format!(
                "{} (busiest process {:.0}% of one core on average).{}",
                short(&line, 140),
                busy_ratio(s, p.pid) * 100.0,
                scope
            ),
            summary: format!(
                "Test run going for {}: `{}` (busiest process {:.0}% of one core on average).{}",
                human_duration(age),
                summarize_command(&line),
                busy_ratio(s, p.pid) * 100.0,
                scope
            ),
            action: Some(Action::KillTree {
                pid: p.pid,
                started_at: p.started_at,
            }),
            reclaim_bytes: tree_memory(s, p.pid),
        });
    }
}

fn docker_vm(s: &Snapshot, cfg: &Config, out: &mut Vec<Finding>) {
    let Some(d) = &s.docker else { return };
    if d.vm_bytes < cfg.docker_vm_min_bytes || !d.containers_known {
        return;
    }
    let used: u64 = d.containers.iter().map(|c| c.mem_bytes).sum();
    let cpu: f32 = d.containers.iter().map(|c| c.cpu_percent).sum();
    if d.containers.is_empty() {
        out.push(Finding {
            id: "docker:idle-vm".into(),
            tier: Tier::Propose,
            title: format!("Docker VM holds {} with no container running", human_bytes(d.vm_bytes)),
            detail: "Quitting Docker Desktop returns the memory; open it again when a container is needed.".into(),
            summary: format!("Docker VM holds {} with no container running", human_bytes(d.vm_bytes)),
            action: Some(Action::QuitDockerDesktop),
            reclaim_bytes: d.vm_bytes,
        });
        return;
    }
    if cpu > cfg.thresholds.docker_busy_cpu_percent {
        return;
    }
    let always = d
        .containers
        .iter()
        .filter(|c| c.restart_policy == "always" || c.restart_policy == "unless-stopped")
        .count();
    let mut projects: Vec<String> = d
        .containers
        .iter()
        .map(|c| c.project.clone().unwrap_or_else(|| c.name.clone()))
        .collect();
    projects.sort();
    projects.dedup();
    out.push(Finding {
        id: "docker:quiet-containers".into(),
        tier: Tier::Propose,
        title: format!("{} quiet containers keep a {} Docker VM", d.containers.len(), human_bytes(d.vm_bytes)),
        detail: format!(
            "Containers use {} and {:.0}% CPU together ({}). {} of them restart whenever Docker starts. Stopping them sets their restart policy to no.",
            human_bytes(used),
            cpu,
            projects.join(", "),
            always
        ),
        summary: format!(
            "{} quiet containers ({} projects, {} restart with Docker) use {} and {:.0}% CPU inside a {} Docker VM",
            d.containers.len(),
            projects.len(),
            always,
            human_bytes(used),
            cpu,
            human_bytes(d.vm_bytes)
        ),
        action: Some(Action::StopContainers { names: d.containers.iter().map(|c| c.name.clone()).collect() }),
        reclaim_bytes: d.vm_bytes.saturating_sub(used),
    });
}

fn available_ratio(s: &Snapshot) -> f64 {
    if s.mem_total == 0 {
        1.0
    } else {
        s.mem_available as f64 / s.mem_total as f64
    }
}

fn pressure(s: &Snapshot, cfg: &Config, out: &mut Vec<Finding>) {
    let cores = s.cores.max(1) as f64;
    if s.load[0] > cores * cfg.thresholds.load_per_core_info {
        let top: Vec<String> = top_by_cpu(s, 5, &cfg.classify)
            .iter()
            .map(|g| format!("{} {:.0}%", g.label, g.cpu_percent))
            .collect();
        out.push(Finding {
            id: "pressure:cpu".into(),
            tier: Tier::Info,
            title: format!("Load {:.0} on {} cores", s.load[0], s.cores),
            summary: format!("Load {:.0} on {} cores", s.load[0], s.cores),
            detail: format!("Largest CPU users: {}", top.join(", ")),
            action: None,
            reclaim_bytes: 0,
        });
    }
    if available_ratio(s) < cfg.thresholds.memory_available_info || s.mem_pressure >= 2 {
        let top: Vec<String> = top_by_memory(s, 5, &cfg.classify)
            .iter()
            .map(|g| format!("{} {}", g.label, human_bytes(g.memory_bytes)))
            .collect();
        out.push(Finding {
            id: "pressure:memory".into(),
            tier: Tier::Info,
            title: format!(
                "{} of {} memory available{}",
                human_bytes(s.mem_available),
                human_bytes(s.mem_total),
                match s.mem_pressure {
                    4 => ", kernel reports critical pressure",
                    2 => ", kernel reports memory pressure",
                    _ => "",
                }
            ),
            summary: format!(
                "{} of {} memory available, kernel pressure level {}",
                human_bytes(s.mem_available),
                human_bytes(s.mem_total),
                s.mem_pressure
            ),
            detail: format!("Largest memory users: {}", top.join(", ")),
            action: None,
            reclaim_bytes: 0,
        });
    }
}

pub fn is_anomalous(s: &Snapshot, cfg: &Config) -> bool {
    let cores = s.cores.max(1) as f64;
    s.load[0] > cores * cfg.thresholds.load_per_core_anomaly
        || available_ratio(s) < cfg.thresholds.memory_available_anomaly
        || s.mem_pressure >= 2
}

/// Integrations that failed, shown so a silent gap is visible.
pub fn problem_findings(s: &Snapshot) -> Vec<Finding> {
    s.problems
        .iter()
        .enumerate()
        .map(|(i, p)| Finding {
            id: format!("problem:{i}"),
            tier: Tier::Info,
            title: p.clone(),
            detail: "Check the command in the settings file, and that it is on the PATH swarmwatch runs with.".into(),
            summary:
                "An integration (heavy-run slots or Docker) could not be read; advice depending on it is held back"
                    .into(),
            action: None,
            reclaim_bytes: 0,
        })
        .collect()
}
