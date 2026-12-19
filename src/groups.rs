use crate::classify::{Kind, app_bundle, classify};
use crate::config::ClassifyConfig;
use crate::model::{Proc, Snapshot};
use serde::Serialize;
use std::collections::HashMap;

#[derive(Clone, Debug, Serialize)]
pub struct Group {
    pub label: String,
    pub cpu_percent: f32,
    pub memory_bytes: u64,
    pub processes: usize,
}

/// Who a process works for: the nearest AI agent above it, else the app or
/// top-level program it was started from.
pub fn owner_label(s: &Snapshot, p: &Proc, c: &ClassifyConfig) -> String {
    let chain: Vec<&Proc> = std::iter::once(p).chain(s.ancestors(p.pid)).collect();
    if let Some(agent) = chain.iter().find(|a| classify(a, c) == Kind::AgentCli) {
        let place = agent
            .cwd
            .as_deref()
            .and_then(|d| d.trim_end_matches('/').rsplit('/').next())
            .unwrap_or("?");
        return format!("{} @{} (pid {})", agent_name(agent, c), place, agent.pid);
    }
    if classify(p, c) == Kind::VirtualMachine {
        return "Virtual machine (Docker etc.)".into();
    }
    if let Some(app) = chain.iter().find_map(|a| app_bundle(a)) {
        return app;
    }
    let top = chain.iter().find(|a| a.ppid <= 1).copied().unwrap_or(p);
    let kind = classify(top, c);
    if top.ppid == 1 && kind.is_dev_tooling() {
        return format!("orphan {} (pid {})", kind.label(), top.pid);
    }
    short_name(top)
}

fn agent_name(p: &Proc, c: &ClassifyConfig) -> String {
    p.cmd
        .iter()
        .take(2)
        .chain(std::iter::once(&p.name))
        .filter_map(|a| a.rsplit('/').next())
        .find(|b| c.agent_names.iter().any(|n| n == b))
        .unwrap_or(&p.name)
        .to_string()
}

fn short_name(p: &Proc) -> String {
    p.name.rsplit('/').next().unwrap_or(&p.name).to_string()
}

pub fn groups(s: &Snapshot, c: &ClassifyConfig) -> Vec<Group> {
    let mut by_label: HashMap<String, Group> = HashMap::new();
    for p in &s.processes {
        let label = owner_label(s, p, c);
        let g = by_label.entry(label.clone()).or_insert(Group {
            label,
            cpu_percent: 0.0,
            memory_bytes: 0,
            processes: 0,
        });
        g.cpu_percent += p.cpu_percent;
        g.memory_bytes += p.memory_bytes();
        g.processes += 1;
    }
    let mut out: Vec<Group> = by_label.into_values().collect();
    out.sort_by(|a, b| b.memory_bytes.cmp(&a.memory_bytes));
    out
}

pub fn top_by_cpu(s: &Snapshot, n: usize, c: &ClassifyConfig) -> Vec<Group> {
    let mut g = groups(s, c);
    g.sort_by(|a, b| b.cpu_percent.total_cmp(&a.cpu_percent));
    g.truncate(n);
    g
}

pub fn top_by_memory(s: &Snapshot, n: usize, c: &ClassifyConfig) -> Vec<Group> {
    let mut g = groups(s, c);
    g.truncate(n);
    g
}
