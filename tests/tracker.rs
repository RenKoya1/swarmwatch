use swarmwatch::config::Config;
use swarmwatch::model::{Proc, Snapshot};
use swarmwatch::rules::{Observed, Tier, evaluate_observed};
use swarmwatch::tracker::{Activity, Tracker};

const T0: u64 = 1_000_000;
const STEP: u64 = 30;
const STUCK: u64 = 600;

/// One test run: `node vitest` (pid 10) with a worker (pid 11), under an agent (pid 5).
fn snap(t: u64, root_cpu_ms: u64, worker_cpu_ms: u64, io: u64, extra_worker: bool) -> Snapshot {
    let mk = |pid, ppid, name: &str, cmd: &[&str], cpu, io| Proc {
        pid,
        ppid,
        name: name.into(),
        cmd: cmd.iter().map(|s| s.to_string()).collect(),
        started_at: T0 - 60,
        cpu_time_ms: cpu,
        disk_io_bytes: io,
        ..Default::default()
    };
    let mut processes = vec![
        mk(5, 1, "claude", &["claude"], 0, 0),
        mk(
            10,
            5,
            "node",
            &["node", "/w/node_modules/vitest/vitest.mjs", "run", "src/a"],
            root_cpu_ms,
            io,
        ),
        mk(
            11,
            10,
            "node",
            &["node", "/w/node_modules/tinypool/worker.js"],
            worker_cpu_ms,
            0,
        ),
    ];
    if extra_worker {
        processes.push(mk(
            12,
            10,
            "node",
            &["node", "/w/node_modules/tinypool/worker.js"],
            worker_cpu_ms,
            0,
        ));
    }
    Snapshot {
        taken_at: t,
        cores: 8,
        load: [1.0; 3],
        processes,
        ..Default::default()
    }
}

/// Feeds `steps` checks where each call returns (root cpu, worker cpu, io, extra worker) at step i.
fn run(steps: u64, f: impl Fn(u64) -> (u64, u64, u64, bool)) -> (Tracker, Snapshot) {
    let mut tracker = Tracker::default();
    let mut last = snap(T0, 0, 0, 0, false);
    for i in 0..=steps {
        let (r, w, io, extra) = f(i);
        last = snap(T0 + i * STEP, r, w, io, extra);
        tracker.update(&last, &[(10, T0 - 60)]);
    }
    (tracker, last)
}

fn verdict(steps: u64, f: impl Fn(u64) -> (u64, u64, u64, bool)) -> Activity {
    let (tracker, last) = run(steps, f);
    tracker.activity((10, T0 - 60), last.taken_at, STUCK)
}

#[test]
fn one_worker_at_a_full_core_with_nothing_else_moving_is_spinning() {
    let v = verdict(25, |i| (0, i * STEP * 1000, 0, false));
    assert!(matches!(v, Activity::Spinning { secs } if secs >= STUCK), "{v:?}");
}

#[test]
fn no_cpu_and_no_io_is_stalled() {
    let v = verdict(25, |_| (500, 500, 4096, false));
    assert!(matches!(v, Activity::Stalled { .. }), "{v:?}");
}

#[test]
fn a_busy_worker_that_also_does_disk_io_is_working() {
    let v = verdict(25, |i| (0, i * STEP * 1000, i * 1_000_000, false));
    assert!(matches!(v, Activity::Working { .. }), "{v:?}");
}

#[test]
fn several_busy_workers_are_working() {
    let v = verdict(25, |i| (0, i * STEP * 700, 0, true));
    assert!(matches!(v, Activity::Working { .. }), "{v:?}");
}

#[test]
fn nothing_is_judged_before_the_stuck_period() {
    let v = verdict(5, |i| (0, i * STEP * 1000, 0, false));
    assert_eq!(v, Activity::Unknown);
}

#[test]
fn a_young_stuck_run_is_proposed_early_with_the_reason() {
    let (tracker, last) = run(25, |i| (0, i * STEP * 1000, 0, false));
    let cfg = Config {
        stuck_secs: STUCK,
        ..Config::default()
    };
    let obs = Observed {
        activity: tracker.activities(last.taken_at, STUCK),
        ..Observed::default()
    };
    let findings = evaluate_observed(&last, &cfg, &obs);
    let f = findings
        .iter()
        .find(|f| f.id.starts_with("test:10:"))
        .expect("stuck run reported");
    assert_eq!(f.tier, Tier::Propose);
    assert!(f.title.contains("may be stuck"), "{}", f.title);
    assert!(f.summary.contains("spun at a full core"), "{}", f.summary);
}
