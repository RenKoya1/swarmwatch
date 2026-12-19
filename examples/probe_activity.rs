//! Follows the live test runs and slot holders for a few minutes and prints
//! how the tracker judges each one. Usage: cargo run --example probe_activity -- <secs> <stuck_secs>

use swarmwatch::collect::Collector;
use swarmwatch::config::Config;
use swarmwatch::privacy::summarize_command;
use swarmwatch::rules::watched_roots;
use swarmwatch::tracker::Tracker;

fn main() {
    let args: Vec<u64> = std::env::args().skip(1).filter_map(|a| a.parse().ok()).collect();
    let (total, stuck) = (
        args.first().copied().unwrap_or(180),
        args.get(1).copied().unwrap_or(120),
    );
    let cfg = Config::load().unwrap_or_default();
    let mut collector = Collector::new();
    let mut tracker = Tracker::default();
    let start = std::time::Instant::now();
    let mut last = collector.snapshot(&cfg);
    while start.elapsed().as_secs() < total {
        last = collector.snapshot(&cfg);
        tracker.update(&last, &watched_roots(&last, &cfg));
        std::thread::sleep(std::time::Duration::from_secs(15));
    }
    for (key, activity) in tracker.activities(last.taken_at, stuck) {
        let cmd = last
            .process(key.0)
            .map(|p| summarize_command(&p.command_line()))
            .unwrap_or_default();
        println!(
            "{:>7} age {:>5}s  {:?}  {}",
            key.0,
            last.taken_at.saturating_sub(key.1),
            activity,
            cmd
        );
    }
}
