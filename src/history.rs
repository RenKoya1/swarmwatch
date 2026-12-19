//! Per-owner CPU and memory over time: which agent session spent how many
//! CPU-hours today, and when the machine peaked. Owners and numbers only,
//! one 0600 file per local day, deleted after `retention_days`.

use crate::config::{Config, data_dir};
use crate::groups::groups;
use crate::model::Snapshot;
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::io::Write;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Record {
    pub t: u64,
    /// Seconds this record stands for.
    pub dt: u64,
    pub load: f64,
    pub mem_used: u64,
    /// (owner, CPU percent, memory bytes) for the busiest owners.
    pub owners: Vec<(String, f32, u64)>,
}

#[derive(Clone, Debug, Default, Serialize, PartialEq)]
pub struct DaySummary {
    pub date: String,
    /// Owner and CPU-hours, largest first.
    pub cpu_hours: Vec<(String, f64)>,
    /// Peak 1-minute load per local hour (index = hour).
    pub peak_load: Vec<f64>,
    pub samples: usize,
}

/// "claude @repo (pid 123)" and "claude @repo (pid 456)" are the same owner over a day.
pub fn owner_key(label: &str) -> String {
    match label.rfind(" (pid ") {
        Some(i) if label.ends_with(')') => label[..i].to_string(),
        _ => label.to_string(),
    }
}

pub fn record(s: &Snapshot, cfg: &Config, dt: u64) -> Record {
    let mut by_owner: HashMap<String, (f32, u64)> = HashMap::new();
    for g in groups(s, &cfg.classify) {
        let e = by_owner.entry(owner_key(&g.label)).or_default();
        e.0 += g.cpu_percent;
        e.1 += g.memory_bytes;
    }
    let mut owners: Vec<(String, f32, u64)> = by_owner.into_iter().map(|(k, (c, m))| (k, c, m)).collect();
    owners.sort_by(|a, b| b.1.total_cmp(&a.1));
    owners.truncate(cfg.history.owners_per_record);
    Record {
        t: s.taken_at,
        dt,
        load: s.load[0],
        mem_used: s.mem_used,
        owners,
    }
}

/// Local date (YYYY-MM-DD) and hour of a Unix time.
pub fn local_date_hour(t: u64) -> (String, usize) {
    let secs = t as libc::time_t;
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    unsafe {
        libc::localtime_r(&secs, &mut tm);
    }
    (
        format!("{:04}-{:02}-{:02}", tm.tm_year + 1900, tm.tm_mon + 1, tm.tm_mday),
        tm.tm_hour.clamp(0, 23) as usize,
    )
}

pub fn dir() -> std::path::PathBuf {
    data_dir().join("history")
}

pub fn append(r: &Record) -> Result<()> {
    let (date, _) = local_date_hour(r.t);
    std::fs::create_dir_all(dir())?;
    let mut f = crate::actions::private_file(&dir().join(format!("{date}.jsonl")), true)?;
    writeln!(f, "{}", serde_json::to_string(r)?)?;
    Ok(())
}

/// Deletes day files older than `days` days.
pub fn prune(days: u64, now: u64) {
    let cutoff = local_date_hour(now.saturating_sub(days * 86_400)).0;
    let Ok(entries) = std::fs::read_dir(dir()) else { return };
    for e in entries.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        if let Some(date) = name.strip_suffix(".jsonl")
            && date < cutoff.as_str()
        {
            let _ = std::fs::remove_file(e.path());
        }
    }
}

pub fn read_day(date: &str) -> Vec<Record> {
    std::fs::read_to_string(dir().join(format!("{date}.jsonl")))
        .unwrap_or_default()
        .lines()
        .filter_map(|l| serde_json::from_str(l).ok())
        .collect()
}

pub fn summarize(date: &str, records: &[Record]) -> DaySummary {
    let mut cpu: HashMap<String, f64> = HashMap::new();
    let mut peak = vec![0.0f64; 24];
    for r in records {
        for (owner, pct, _) in &r.owners {
            *cpu.entry(owner.clone()).or_default() += *pct as f64 / 100.0 * r.dt as f64 / 3600.0;
        }
        let (_, hour) = local_date_hour(r.t);
        peak[hour] = peak[hour].max(r.load);
    }
    let mut cpu_hours: Vec<(String, f64)> = cpu.into_iter().collect();
    cpu_hours.sort_by(|a, b| b.1.total_cmp(&a.1));
    DaySummary {
        date: date.to_string(),
        cpu_hours,
        peak_load: peak,
        samples: records.len(),
    }
}

/// One character per hour, scaled to the day's highest peak.
pub fn sparkline(values: &[f64]) -> String {
    const BARS: [char; 8] = ['▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];
    let max = values.iter().cloned().fold(0.0, f64::max);
    values
        .iter()
        .map(|&v| {
            if v <= 0.0 || max <= 0.0 {
                ' '
            } else {
                BARS[((v / max) * 7.0).round().clamp(0.0, 7.0) as usize]
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn owners_merge_across_pids() {
        assert_eq!(owner_key("claude @seo (pid 123)"), "claude @seo");
        assert_eq!(owner_key("Google Chrome"), "Google Chrome");
    }

    #[test]
    fn cpu_hours_integrate_percent_over_time() {
        let r = |t: u64, pct: f32| Record {
            t,
            dt: 1800,
            load: 10.0,
            mem_used: 0,
            owners: vec![("claude @a".into(), pct, 0)],
        };
        let s = summarize("d", &[r(1_000_000, 200.0), r(1_001_800, 100.0)]);
        assert_eq!(s.cpu_hours[0].0, "claude @a");
        assert!((s.cpu_hours[0].1 - 1.5).abs() < 1e-9, "{}", s.cpu_hours[0].1);
    }

    #[test]
    fn sparkline_scales_to_the_peak() {
        assert_eq!(sparkline(&[0.0, 5.0, 10.0]), " ▅█");
    }
}
