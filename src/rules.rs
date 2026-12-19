use crate::classify::{Kind, classify, in_temp_dir};
use crate::config::Config;
use crate::groups::{top_by_cpu, top_by_memory};
use crate::model::{Snapshot, human_bytes, human_duration};
use crate::privacy::{plain_label, summarize_command};
use crate::testruns::{self, test_targets};
use crate::tracker::{Activity, Key};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};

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
    /// Run the configured removal command, after re-checking the worktree is clean and unused.
    RemoveWorktree {
        path: String,
        /// The configured removal command with `{repo}` and `{path}` filled in.
        command: Vec<String>,
    },
    /// Run the configured prune command in the store's project directory.
    PruneStore {
        path: String,
        run_in: String,
        command: Vec<String>,
    },
    OpenUrl {
        url: String,
    },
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

/// What only a series of checks can tell (the menu bar app tracks it; one-shot commands do not).
#[derive(Default)]
pub struct Observed {
    pub activity: HashMap<Key, Activity>,
    /// How long Docker's VM has been quiet with no container.
    pub docker_quiet_secs: Option<u64>,
    /// False within `docker.auto_quit_cooldown_secs` of the last automatic quit, so a
    /// Docker that something keeps relaunching is proposed instead of fought.
    pub docker_auto_quit_allowed: bool,
    /// How long Spotlight's indexers have been busy.
    pub spotlight_busy_secs: Option<u64>,
}

pub fn evaluate(s: &Snapshot, cfg: &Config) -> Vec<Finding> {
    evaluate_observed(s, cfg, &Observed::default())
}

/// Runs whose activity the tracker should judge: slot holders and test runs.
pub fn watched_roots(s: &Snapshot, cfg: &Config) -> Vec<Key> {
    let mut keys: Vec<Key> = s
        .slot_holds
        .iter()
        .filter_map(|h| s.process(h.pid).map(|p| (p.pid, p.started_at)))
        .collect();
    keys.extend(test_run_roots(s, cfg).iter().map(|p| (p.pid, p.started_at)));
    keys.sort();
    keys.dedup();
    keys
}

fn test_run_roots<'a>(s: &'a Snapshot, cfg: &Config) -> Vec<&'a crate::model::Proc> {
    s.processes
        .iter()
        .filter(|p| classify(p, &cfg.classify) == Kind::TestRunner && p.ppid != 1)
        .filter(|p| {
            !s.process(p.ppid)
                .is_some_and(|pp| classify(pp, &cfg.classify) == Kind::TestRunner)
        })
        .collect()
}

pub fn evaluate_observed(s: &Snapshot, cfg: &Config, obs: &Observed) -> Vec<Finding> {
    let mut out = Vec::new();
    let held = slot_held_pids(s);
    orphan_dev_processes(s, cfg, &held, &mut out);
    long_slot_holds(s, cfg, obs, &mut out);
    long_test_runs(s, cfg, obs, &held, &mut out);
    duplicate_test_runs(s, cfg, &mut out);
    docker_vm(s, cfg, obs, &mut out);
    disk_findings(s, cfg, &mut out);
    spotlight(s, cfg, obs, &mut out);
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

/// How the run looks across checks, as a phrase, and whether it looks stuck.
fn activity_phrase(obs: &Observed, key: Key, s: &Snapshot) -> (String, bool) {
    match obs.activity.get(&key).copied().unwrap_or(Activity::Unknown) {
        Activity::Spinning { secs } => (
            format!(
                "may be stuck: one process has spun at a full core for {} with no disk I/O and no new processes",
                human_duration(secs)
            ),
            true,
        ),
        Activity::Stalled { secs } => (
            format!(
                "may be stuck: no CPU and no disk I/O for {} (waiting on a lock, the network or input?)",
                human_duration(secs)
            ),
            true,
        ),
        Activity::Working { cores } => (format!("still working, {cores:.1} cores over the last check"), false),
        Activity::Unknown => (
            format!(
                "busiest process {:.0}% of one core on average",
                busy_ratio(s, key.0) * 100.0
            ),
            false,
        ),
    }
}

fn long_slot_holds(s: &Snapshot, cfg: &Config, obs: &Observed, out: &mut Vec<Finding>) {
    for h in &s.slot_holds {
        let held_for = (s.taken_at as f64 - h.granted_at).max(0.0) as u64;
        let Some(p) = s.process(h.pid) else { continue };
        let (activity, stuck) = activity_phrase(obs, (p.pid, p.started_at), s);
        if (held_for < cfg.long_slot_secs && !stuck) || cfg.is_protected(&p.command_line()) {
            continue;
        }
        let scope = if runs_whole_suite(&h.command) {
            " It names no test files, so it runs the whole suite."
        } else {
            ""
        };
        let title = if stuck {
            format!("{} slot run may be stuck ({})", h.lane, human_duration(held_for))
        } else {
            format!("{} slot held for {}", h.lane, human_duration(held_for))
        };
        out.push(Finding {
            id: format!("slot:{}:{}", h.pid, p.started_at),
            tier: Tier::Propose,
            title,
            detail: format!("{} in {}; {}.{}", short(&h.command, 140), h.cwd, activity, scope),
            summary: format!(
                "{} slot held for {} by `{}`; {}.{}",
                h.lane,
                human_duration(held_for),
                summarize_command(&h.command),
                activity,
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

fn long_test_runs(s: &Snapshot, cfg: &Config, obs: &Observed, held: &HashSet<u32>, out: &mut Vec<Finding>) {
    for p in test_run_roots(s, cfg) {
        if held.contains(&p.pid) {
            continue;
        }
        let age = p.age_secs(s.taken_at);
        let (activity, stuck) = activity_phrase(obs, (p.pid, p.started_at), s);
        if (age < cfg.long_test_secs && !stuck) || cfg.is_protected(&p.command_line()) {
            continue;
        }
        let line = p.command_line();
        let scope = if runs_whole_suite(&line) {
            " It names no test files, so it runs the whole suite."
        } else {
            ""
        };
        let title = if stuck {
            format!("Test run may be stuck ({})", human_duration(age))
        } else {
            format!("Test run going for {}", human_duration(age))
        };
        out.push(Finding {
            id: format!("test:{}:{}", p.pid, p.started_at),
            tier: Tier::Propose,
            title,
            detail: format!("{}; {}.{}", short(&line, 140), activity, scope),
            summary: format!(
                "Test run going for {}: `{}`; {}.{}",
                human_duration(age),
                summarize_command(&line),
                activity,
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

/// CPU percent of Spotlight's indexing processes together.
pub fn spotlight_cpu(s: &Snapshot) -> f32 {
    s.processes
        .iter()
        .filter(|p| {
            let base = p.name.rsplit('/').next().unwrap_or(&p.name);
            matches!(base, "mds" | "mds_stores" | "mdworker" | "mdworker_shared" | "mdsync")
        })
        .map(|p| p.cpu_percent)
        .sum()
}

fn spotlight(s: &Snapshot, cfg: &Config, obs: &Observed, out: &mut Vec<Finding>) {
    let Some(busy) = obs
        .spotlight_busy_secs
        .filter(|b| cfg.spotlight.enabled && *b >= cfg.spotlight.busy_secs)
    else {
        return;
    };
    let indexed = s.disk.as_ref().map(|d| d.spotlight_indexed.clone()).unwrap_or_default();
    let folders = if indexed.is_empty() {
        "No large development folder was found in its index on the last scan.".to_string()
    } else {
        format!(
            "Indexed development folders (package.json files): {}. Add them under System Settings > Spotlight > Search Privacy; macOS offers no command for it.",
            indexed
                .iter()
                .map(|(f, n)| format!("{f} ({n})"))
                .collect::<Vec<_>>()
                .join(", ")
        )
    };
    out.push(Finding {
        id: "spotlight:busy".into(),
        tier: Tier::Propose,
        title: format!(
            "Spotlight indexing has used {:.0}% CPU for {}",
            spotlight_cpu(s),
            human_duration(busy)
        ),
        detail: folders,
        summary: format!(
            "Spotlight indexing has used {:.0}% CPU for {}; {} development folders with many package.json files are indexed",
            spotlight_cpu(s),
            human_duration(busy),
            indexed.len()
        ),
        action: Some(Action::OpenUrl {
            url: cfg.spotlight.settings_url.clone(),
        }),
        reclaim_bytes: 0,
    });
}

fn disk_findings(s: &Snapshot, cfg: &Config, out: &mut Vec<Finding>) {
    let Some(d) = &s.disk else { return };
    for w in &d.worktrees {
        let name = w.path.rsplit('/').next().unwrap_or(&w.path);
        out.push(Finding {
            id: format!("worktree:{}", crate::testruns::checkout_id(&w.path)),
            tier: Tier::Propose,
            title: format!("Landed worktree {} is clean and unused", trim_to(name, 50)),
            detail: format!(
                "{} on {} has all its commits in {}, no uncommitted or untracked files, no process inside, untouched for {}{}.",
                w.path,
                w.branch,
                w.merged_into,
                human_duration(w.idle_secs),
                if w.has_node_modules { ", with its own node_modules" } else { "" }
            ),
            summary: format!(
                "A worktree whose commits have all landed is clean, unused and untouched for {}{}",
                human_duration(w.idle_secs),
                if w.has_node_modules { ", with its own node_modules" } else { "" }
            ),
            action: Some(Action::RemoveWorktree {
                path: w.path.clone(),
                command: crate::disk::removal_command(&cfg.disk.worktree_remove_command, &w.repo, &w.path),
            }),
            reclaim_bytes: 0,
        });
    }
    for st in d.stores.iter().filter(|st| st.bytes > cfg.disk.store_max_bytes) {
        out.push(Finding {
            id: format!("store:{}", crate::testruns::checkout_id(&st.path)),
            tier: Tier::Propose,
            title: format!("Package store holds {}", human_bytes(st.bytes)),
            detail: format!(
                "{} is {}. Pruning removes packages no project here references; another project may download some again.",
                st.path,
                human_bytes(st.bytes)
            ),
            summary: format!("A package store holds {}", human_bytes(st.bytes)),
            action: Some(Action::PruneStore {
                path: st.path.clone(),
                run_in: st.run_in.clone(),
                command: st.prune_command.clone(),
            }),
            reclaim_bytes: 0,
        });
    }
    if d.total_bytes > 0 && (d.free_bytes as f64 / d.total_bytes as f64) < cfg.disk.min_free_ratio {
        out.push(Finding {
            id: "disk:low".into(),
            tier: Tier::Info,
            title: format!(
                "Disk: {} free of {}",
                human_bytes(d.free_bytes),
                human_bytes(d.total_bytes)
            ),
            detail: format!(
                "{} landed worktrees and {} large stores are listed above.",
                d.worktrees.len(),
                d.stores.iter().filter(|st| st.bytes > cfg.disk.store_max_bytes).count()
            ),
            summary: format!(
                "Disk {} free of {}",
                human_bytes(d.free_bytes),
                human_bytes(d.total_bytes)
            ),
            action: None,
            reclaim_bytes: 0,
        });
    }
}

fn trim_to(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        format!("{}…", s.chars().take(max).collect::<String>())
    }
}

/// Docker with nothing to do: a VM with no container, little CPU, and no
/// docker client running (a build or pull may not show in `docker ps`).
pub fn docker_is_quiet(s: &Snapshot, cfg: &Config) -> bool {
    let Some(d) = &s.docker else { return false };
    if !d.containers_known || !d.containers.is_empty() {
        return false;
    }
    let vm_cpu: f32 = d
        .vm_pid
        .map(|pid| s.tree(pid).iter().map(|p| p.cpu_percent).sum())
        .unwrap_or(0.0);
    let client_running = s.processes.iter().any(|p| {
        let exe = p.cmd.first().map(String::as_str).unwrap_or(&p.name);
        let base = exe.rsplit('/').next().unwrap_or(exe);
        !exe.contains("Docker.app/Contents/MacOS/")
            && matches!(base, "docker" | "docker-compose" | "docker-buildx" | "com.docker.cli")
    });
    vm_cpu < cfg.docker.idle_vm_cpu_percent && !client_running
}

fn docker_vm(s: &Snapshot, cfg: &Config, obs: &Observed, out: &mut Vec<Finding>) {
    let Some(d) = &s.docker else { return };
    if d.vm_bytes < cfg.docker_vm_min_bytes || !d.containers_known {
        return;
    }
    let used: u64 = d.containers.iter().map(|c| c.mem_bytes).sum();
    let cpu: f32 = d.containers.iter().map(|c| c.cpu_percent).sum();
    if d.containers.is_empty() {
        let quiet = obs.docker_quiet_secs.unwrap_or(0);
        let auto = cfg.docker.auto_quit_idle_secs > 0
            && quiet >= cfg.docker.auto_quit_idle_secs
            && obs.docker_auto_quit_allowed;
        let vm_started = d.vm_pid.and_then(|pid| s.process(pid)).map_or(0, |p| p.started_at);
        let idle_note = if quiet > 0 {
            format!(", quiet for {}", human_duration(quiet))
        } else {
            String::new()
        };
        out.push(Finding {
            id: format!("docker:idle-vm:{}:{vm_started}", d.vm_pid.unwrap_or(0)),
            tier: if auto { Tier::Auto } else { Tier::Propose },
            title: format!(
                "Docker VM holds {} with no container running{idle_note}",
                human_bytes(d.vm_bytes)
            ),
            detail: "Quitting Docker Desktop returns the memory; open it again when a container is needed.".into(),
            summary: format!(
                "Docker VM holds {} with no container running{idle_note}",
                human_bytes(d.vm_bytes)
            ),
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
