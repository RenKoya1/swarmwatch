//! Runs the stopping path on real processes.

use std::process::Command;
use std::time::{Duration, Instant};
use swarmwatch::actions::kill_tree;
use swarmwatch::collect::Collector;
use swarmwatch::config::{Config, HeavySlotConfig};

fn alive(pid: u32) -> bool {
    unsafe { libc::kill(pid as i32, 0) == 0 }
}

fn quiet_config() -> Config {
    Config {
        heavy_slot: HeavySlotConfig {
            status_command: Vec::new(),
        },
        ..Config::default()
    }
}

fn wait_for_child(collector: &mut Collector, cfg: &Config, parent: u32) -> swarmwatch::model::Snapshot {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let s = collector.snapshot(cfg);
        if s.processes.iter().any(|p| p.ppid == parent) || Instant::now() > deadline {
            return s;
        }
    }
}

#[test]
fn stops_a_whole_tree_and_refuses_a_reused_pid() {
    let mut root = Command::new("/bin/sh")
        .arg("-c")
        .arg("sleep 300 & sleep 300; wait")
        .spawn()
        .unwrap();
    let pid = root.id();
    let cfg = quiet_config();
    let mut collector = Collector::new();
    let s = wait_for_child(&mut collector, &cfg, pid);
    let started_at = s.process(pid).expect("root in snapshot").started_at;
    let children: Vec<u32> = s.tree(pid).iter().map(|p| p.pid).filter(|&p| p != pid).collect();
    assert!(!children.is_empty(), "the shell should have sleep children");

    assert!(
        kill_tree(&s, pid, started_at + 1, Duration::from_secs(1)).is_err(),
        "a different start time must be refused"
    );
    assert!(alive(pid));

    let stopped = kill_tree(&s, pid, started_at, Duration::from_secs(3)).unwrap();
    assert_eq!(stopped, children.len() + 1);
    let _ = root.wait();
    let deadline = Instant::now() + Duration::from_secs(5);
    while children.iter().any(|&c| alive(c)) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(children.iter().all(|&c| !alive(c)), "children must be gone");
}
