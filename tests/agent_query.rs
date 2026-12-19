use serde_json::json;
use swarmwatch::agentapi::{LaneStatus, MachineStatus, RunBrief, should_run};
use swarmwatch::config::Config;
use swarmwatch::mcp::handle;
use swarmwatch::util::now_secs;

fn status(load: f64, pressure: u8, heavy_held: u32) -> MachineStatus {
    MachineStatus {
        taken_at: now_secs(),
        cores: 28,
        load: [load, load, load],
        mem_total: 256 << 30,
        mem_available: 100 << 30,
        mem_pressure: pressure,
        lanes: [(
            "heavy".to_string(),
            LaneStatus {
                slots: Some(4),
                held: heavy_held,
            },
        )]
        .into(),
        findings: Vec::new(),
        test_runs: Vec::new(),
    }
}

fn run(checkout: u64, rel_dir: &str, targets: &[&str]) -> RunBrief {
    RunBrief {
        rel_dir: rel_dir.into(),
        checkout,
        targets: targets.iter().map(|t| t.to_string()).collect(),
    }
}

#[test]
fn a_calm_machine_says_go() {
    let v = should_run(&status(20.0, 1, 2), Some("heavy"), None, &Config::default());
    assert!(v.go, "{:?}", v.reasons);
}

#[test]
fn overload_pressure_and_full_lanes_each_say_wait() {
    let cfg = Config::default();
    let overloaded = should_run(&status(60.0, 1, 0), None, None, &cfg);
    assert!(!overloaded.go && overloaded.reasons[0].contains("load 60"));
    assert!(!should_run(&status(10.0, 2, 0), None, None, &cfg).go);
    let full = should_run(&status(10.0, 1, 4), Some("heavy"), None, &cfg);
    assert!(!full.go && full.reasons[0].contains("4 heavy slots"));
    assert!(
        should_run(&status(10.0, 1, 4), Some("quick"), None, &cfg).go,
        "an unknown lane is not full"
    );
}

#[test]
fn an_overlapping_run_in_the_same_checkout_says_wait() {
    let cfg = Config::default();
    let mut st = status(10.0, 1, 0);
    st.test_runs = vec![run(7, "functions-main", &["src/studio"])];
    let same = should_run(
        &st,
        None,
        Some(&run(7, "functions-main", &["src/studio/a.test.ts"])),
        &cfg,
    );
    assert!(
        !same.go && same.reasons[0].contains("overlapping"),
        "{:?}",
        same.reasons
    );
    let other_checkout = should_run(&st, None, Some(&run(8, "functions-main", &["src/studio"])), &cfg);
    assert!(other_checkout.go, "a different checkout tests different code");
    let other_dir = should_run(&st, None, Some(&run(7, "frontend", &[])), &cfg);
    assert!(other_dir.go);
    let disjoint = should_run(&st, None, Some(&run(7, "functions-main", &["src/billing"])), &cfg);
    assert!(disjoint.go);
}

#[test]
fn mcp_answers_the_handshake_and_lists_read_only_tools() {
    let cfg = Config::default();
    let init = handle(
        &json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-03-26"}}),
        &cfg,
    )
    .unwrap();
    assert_eq!(init["result"]["protocolVersion"], "2025-03-26");
    assert!(handle(&json!({"jsonrpc": "2.0", "method": "notifications/initialized"}), &cfg).is_none());
    let list = handle(&json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}), &cfg).unwrap();
    let names: Vec<&str> = list["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["machine_status", "should_run"]);
    let unknown = handle(&json!({"jsonrpc": "2.0", "id": 3, "method": "resources/list"}), &cfg).unwrap();
    assert_eq!(unknown["error"]["code"], -32601);
}
