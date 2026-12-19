//! Situations seen on a machine running many agents at once, replayed against the rules.

use swarmwatch::config::Config;
use swarmwatch::model::{Container, DockerState, Proc, SlotHold, Snapshot};
use swarmwatch::rules::{Action, Tier, evaluate, runs_whole_suite};

const NOW: u64 = 10_000_000;
const MIN: u64 = 60;
const HOUR: u64 = 3600;
const DAY: u64 = 86_400;
const GIB: u64 = 1024 * 1024 * 1024;

fn p(pid: u32, ppid: u32, name: &str, cmd: &[&str], age: u64) -> Proc {
    Proc {
        pid,
        ppid,
        name: name.into(),
        cmd: cmd.iter().map(|s| s.to_string()).collect(),
        started_at: NOW - age,
        rss_bytes: 50 * 1024 * 1024,
        ..Default::default()
    }
}

fn with_cwd(mut proc: Proc, cwd: &str) -> Proc {
    proc.cwd = Some(cwd.into());
    proc
}

fn machine() -> Snapshot {
    let processes = vec![
        p(1, 0, "launchd", &["/sbin/launchd"], 30 * DAY),
        p(
            100,
            1,
            "Google Chrome",
            &["/Applications/Google Chrome.app/Contents/MacOS/Google Chrome"],
            2 * DAY,
        ),
        p(
            110,
            1,
            "node",
            &[
                "node",
                "/opt/node/lib/node_modules/@playwright/mcp/cli.js",
                "--port",
                "8931",
            ],
            25 * DAY,
        ),
        // A host bridge was SIGKILLed by a failing test; its sandbox bridge and child stayed.
        p(
            200,
            1,
            "node",
            &[
                "node",
                "--import",
                "/w/node_modules/tsx/dist/loader.mjs",
                "/w/server/bridge.ts",
                "0",
                "node",
                "-e",
                "x",
            ],
            4 * DAY,
        ),
        p(201, 200, "node", &["node", "-e", "process.stdin.resume()"], 4 * DAY),
        // A benchmark left its site server running in a scratch directory.
        with_cwd(
            p(300, 1, "next-server (v16.5.0)", &[], 10 * DAY),
            "/private/tmp/scratch/bench/site",
        ),
        p(
            400,
            1,
            "java",
            &[
                "/usr/bin/java",
                "-jar",
                "/h/.cache/firebase/emulators/cloud-firestore-emulator-v1.22.0.jar",
            ],
            6 * DAY,
        ),
        with_cwd(
            p(500, 1, "node", &["node", "-e", "setInterval(() => {}, 1000)"], 13 * DAY),
            "/private/tmp/t/run",
        ),
        with_cwd(
            p(510, 1, "node", &["node", "-e", "require('./server')"], 13 * DAY),
            "/Users/dev/project",
        ),
        p(
            600,
            1,
            "node",
            &["node", "/w/node_modules/vitest/vitest.mjs", "run"],
            10 * MIN,
        ),
        p(650, 1, "claude", &["claude"], 3 * HOUR),
        p(
            700,
            650,
            "node",
            &["node", "/w/node_modules/vitest/vitest.mjs", "run"],
            30 * MIN,
        ),
        p(
            710,
            1,
            "node",
            &["node", "/w/node_modules/vitest/vitest.mjs", "run", "a.test.ts"],
            2 * HOUR,
        ),
        p(
            800,
            1,
            "chrome-headless-shell",
            &["/Users/dev/my/videos/node_modules/.remotion/chrome-headless-shell/mac-arm64/chrome-headless-shell"],
            4 * HOUR,
        ),
        p(
            900,
            1,
            "com.apple.Virtualization.VirtualMachine",
            &[
                "/System/Library/Frameworks/Virtualization.framework/Versions/A/XPCServices/com.apple.Virtualization.VirtualMachine.xpc/Contents/MacOS/com.apple.Virtualization.VirtualMachine",
            ],
            3 * HOUR,
        ),
    ];
    let containers = ["db", "cache", "web"]
        .iter()
        .map(|n| Container {
            name: n.to_string(),
            project: Some("stack".into()),
            mem_bytes: 2 * GIB,
            cpu_percent: 1.0,
            restart_policy: "always".into(),
        })
        .collect();
    Snapshot {
        taken_at: NOW,
        cores: 28,
        load: [35.0, 30.0, 29.0],
        mem_total: 256 * GIB,
        mem_used: 200 * GIB,
        mem_available: 56 * GIB,
        swap_used: 0,
        processes,
        slot_holds: vec![
            SlotHold {
                lane: "heavy".into(),
                pid: 700,
                command: "pnpm exec vitest run".into(),
                cwd: "/w/pkg".into(),
                granted_at: (NOW - 30 * MIN) as f64,
            },
            SlotHold {
                lane: "quick".into(),
                pid: 710,
                command: "pnpm exec vitest run a.test.ts".into(),
                cwd: "/w/pkg".into(),
                granted_at: (NOW - 5 * MIN) as f64,
            },
        ],
        docker: Some(DockerState {
            vm_pid: Some(900),
            vm_bytes: 42 * GIB,
            containers,
            containers_known: true,
        }),
        mem_pressure: 1,
        ..Default::default()
    }
}

fn auto_pids(s: &Snapshot, cfg: &Config) -> Vec<u32> {
    let mut pids: Vec<u32> = evaluate(s, cfg)
        .into_iter()
        .filter(|f| f.tier == Tier::Auto)
        .filter_map(|f| match f.action {
            Some(Action::KillTree { pid, .. }) => Some(pid),
            _ => None,
        })
        .collect();
    pids.sort();
    pids
}

#[test]
fn stops_only_leftover_dev_tooling_automatically() {
    assert_eq!(auto_pids(&machine(), &Config::default()), vec![200, 300, 400, 500, 800]);
}

#[test]
fn a_leftover_tree_includes_its_children() {
    let s = machine();
    let f = evaluate(&s, &Config::default())
        .into_iter()
        .find(|f| f.id.starts_with("orphan:200:"))
        .unwrap();
    assert!(f.detail.contains("2 process(es)"), "{}", f.detail);
}

#[test]
fn never_touch_patterns_protect_a_project() {
    let mut cfg = Config::default();
    cfg.never_touch.push("my/videos".into());
    assert_eq!(auto_pids(&machine(), &cfg), vec![200, 300, 400, 500]);
}

#[test]
fn young_orphans_and_slot_holders_are_left_alone() {
    let pids = auto_pids(&machine(), &Config::default());
    assert!(!pids.contains(&600), "a 10 minute old orphan may still be finishing");
    assert!(!pids.contains(&710), "a process holding a heavy-run slot is live work");
    assert!(!pids.contains(&110), "MCP servers are protected");
    assert!(
        !pids.contains(&510),
        "an inline script outside a temp dir is not known to be a leftover"
    );
}

#[test]
fn a_long_slot_hold_is_proposed_with_its_scope() {
    let findings = evaluate(&machine(), &Config::default());
    let hold = findings
        .iter()
        .find(|f| f.id.starts_with("slot:700:"))
        .expect("slot finding");
    assert_eq!(hold.tier, Tier::Propose);
    assert!(hold.detail.contains("whole suite"), "{}", hold.detail);
    assert!(
        !findings.iter().any(|f| f.id.starts_with("test:700:")),
        "the same run is reported once"
    );
}

#[test]
fn quiet_containers_in_a_large_vm_are_proposed() {
    let findings = evaluate(&machine(), &Config::default());
    let docker = findings
        .iter()
        .find(|f| f.id == "docker:quiet-containers")
        .expect("docker finding");
    assert_eq!(docker.tier, Tier::Propose);
    assert_eq!(docker.reclaim_bytes, 36 * GIB);
    assert!(docker.detail.contains("3 of them restart"), "{}", docker.detail);
}

#[test]
fn an_empty_vm_is_proposed_for_quitting() {
    let mut s = machine();
    s.docker.as_mut().unwrap().containers.clear();
    let findings = evaluate(&s, &Config::default());
    let f = findings
        .iter()
        .find(|f| f.id.starts_with("docker:idle-vm:900:"))
        .expect("idle vm finding");
    assert_eq!(f.action, Some(Action::QuitDockerDesktop));
    assert_eq!(f.tier, Tier::Propose, "one check cannot know how long it was idle");
}

fn idle_docker(quiet_secs: u64, allowed: bool) -> Vec<swarmwatch::rules::Finding> {
    let mut s = machine();
    s.docker.as_mut().unwrap().containers.clear();
    let obs = swarmwatch::rules::Observed {
        docker_quiet_secs: Some(quiet_secs),
        docker_auto_quit_allowed: allowed,
        ..Default::default()
    };
    swarmwatch::rules::evaluate_observed(&s, &Config::default(), &obs)
}

fn docker_tier(findings: &[swarmwatch::rules::Finding]) -> Tier {
    findings
        .iter()
        .find(|f| f.id.starts_with("docker:idle-vm"))
        .map(|f| f.tier)
        .unwrap()
}

#[test]
fn docker_quiet_long_enough_is_quit_automatically_once_per_cooldown() {
    assert_eq!(docker_tier(&idle_docker(31 * MIN, true)), Tier::Auto);
    assert_eq!(
        docker_tier(&idle_docker(10 * MIN, true)),
        Tier::Propose,
        "not quiet long enough"
    );
    assert_eq!(
        docker_tier(&idle_docker(31 * MIN, false)),
        Tier::Propose,
        "within the cooldown"
    );
}

#[test]
fn docker_is_not_quiet_while_its_vm_or_a_client_works() {
    use swarmwatch::rules::docker_is_quiet;
    let cfg = Config::default();
    let mut s = machine();
    s.docker.as_mut().unwrap().containers.clear();
    assert!(docker_is_quiet(&s, &cfg));
    s.processes.iter_mut().find(|p| p.pid == 900).unwrap().cpu_percent = 80.0;
    assert!(!docker_is_quiet(&s, &cfg), "a busy VM may be building");
    s.processes.iter_mut().find(|p| p.pid == 900).unwrap().cpu_percent = 1.0;
    s.processes
        .push(p(4000, 650, "docker", &["/usr/local/bin/docker", "build", "."], MIN));
    assert!(!docker_is_quiet(&s, &cfg), "a docker client is working");
}

#[test]
fn high_load_is_explained() {
    let findings = evaluate(&machine(), &Config::default());
    assert!(findings.iter().any(|f| f.id == "pressure:cpu" && f.tier == Tier::Info));
}

#[test]
fn detects_whole_suite_runs() {
    assert!(runs_whole_suite("pnpm exec vitest run"));
    assert!(runs_whole_suite("vitest run --config vitest.config.ts 2>&1 | tail -5"));
    assert!(runs_whole_suite("npx vitest run -t 'earlier revision'"));
    assert!(!runs_whole_suite("pnpm exec vitest run src/a.test.ts"));
    assert!(!runs_whole_suite("vitest run --config ../vitest.config.mts --dir ."));
    assert!(!runs_whole_suite("pnpm exec tsc --noEmit"));
}

#[test]
fn a_kind_removed_from_auto_kinds_is_only_proposed() {
    let mut cfg = Config::default();
    cfg.classify
        .auto_kinds
        .retain(|k| *k != swarmwatch::classify::Kind::Emulator);
    assert_eq!(auto_pids(&machine(), &cfg), vec![200, 300, 500, 800]);
    let emulator = evaluate(&machine(), &cfg)
        .into_iter()
        .find(|f| f.id.starts_with("orphan:400:"))
        .unwrap();
    assert_eq!(emulator.tier, Tier::Propose);
}

#[test]
fn thresholds_come_from_the_config() {
    let mut cfg = Config::default();
    cfg.thresholds.load_per_core_info = 2.0;
    assert!(!evaluate(&machine(), &cfg).iter().any(|f| f.id == "pressure:cpu"));
}

#[test]
fn a_partial_config_file_keeps_every_other_default() {
    let cfg: Config = toml::from_str("never_touch = [\"keep-me\"]\n[thresholds]\nload_per_core_info = 3.0\n").unwrap();
    assert_eq!(cfg.never_touch, vec!["keep-me".to_string()]);
    assert_eq!(cfg.thresholds.load_per_core_info, 3.0);
    assert_eq!(cfg.thresholds.load_per_core_anomaly, 1.2);
    assert_eq!(cfg.orphan_min_age_secs, 3600);
    assert!(cfg.classify.agent_names.iter().any(|n| n == "claude"));
}

#[test]
fn the_example_config_matches_the_defaults() {
    let example: Config = toml::from_str(include_str!("../config.example.toml")).unwrap();
    let defaults = Config::default();
    use serde_json::to_value as json;
    assert_eq!(
        json(&example.never_touch).unwrap(),
        json(&defaults.never_touch).unwrap()
    );
    assert_eq!(json(&example.classify).unwrap(), json(&defaults.classify).unwrap());
    assert_eq!(json(&example.thresholds).unwrap(), json(&defaults.thresholds).unwrap());
    assert_eq!(json(&example.menu).unwrap(), json(&defaults.menu).unwrap());
    assert_eq!(example.ai.language, defaults.ai.language);
    assert_eq!(example.orphan_min_age_secs, defaults.orphan_min_age_secs);
}

#[test]
fn nothing_is_stopped_while_the_slot_list_is_unreadable() {
    let mut s = machine();
    s.slots_unreadable = true;
    s.problems.push("Heavy-slot status unreadable".into());
    assert!(auto_pids(&s, &Config::default()).is_empty());
    assert!(
        evaluate(&s, &Config::default())
            .iter()
            .any(|f| f.id.starts_with("problem:"))
    );
}

#[test]
fn launchd_jobs_are_not_leftovers() {
    let mut s = machine();
    s.launchd_jobs = vec![400];
    assert!(!auto_pids(&s, &Config::default()).contains(&400));
}

#[test]
fn unknown_containers_give_no_docker_advice() {
    let mut s = machine();
    let d = s.docker.as_mut().unwrap();
    d.containers.clear();
    d.containers_known = false;
    assert!(
        !evaluate(&s, &Config::default())
            .iter()
            .any(|f| f.id.starts_with("docker:"))
    );
}

#[test]
fn kernel_memory_pressure_is_reported_even_with_free_memory() {
    let mut s = machine();
    s.mem_pressure = 2;
    let cfg = Config::default();
    assert!(evaluate(&s, &cfg).iter().any(|f| f.id == "pressure:memory"));
    assert!(swarmwatch::rules::is_anomalous(&s, &cfg));
}

#[test]
fn the_ai_prompt_carries_no_argument_values() {
    let mut s = machine();
    let secret_cmds: [&[&str]; 4] = [
        &["node", "/w/node_modules/vitest/vitest.mjs", "run", "--token=hunter2"],
        &["psql", "postgresql://admin:hunter2@db.internal:5432/app"],
        &["node", "-e", "const key='plainsecretvalue'"],
        &["git", "clone", "https://user:ghtoken123@github.com/x/y"],
    ];
    for (i, cmd) in secret_cmds.iter().enumerate() {
        let mut leftover = p(2000 + i as u32, 1, cmd[0], cmd, 2 * DAY);
        leftover.cwd = Some("/private/tmp/secret-project-hunter2".into());
        s.processes.push(leftover);
    }
    s.slot_holds.push(SlotHold {
        lane: "heavy".into(),
        pid: 700,
        command: "pnpm exec vitest run --password hunter2 https://x:ghtoken123@h".into(),
        cwd: "/Users/someone/secret-project-hunter2".into(),
        granted_at: (NOW - 40 * MIN) as f64,
    });
    s.problems
        .push("docker exited: Authorization: Bearer abc.def.ghi".into());
    let cfg = Config::default();
    let prompt = swarmwatch::diagnose::prompt(&s, &evaluate(&s, &cfg), &cfg);
    for secret in [
        "hunter2",
        "ghtoken123",
        "plainsecretvalue",
        "abc.def.ghi",
        "admin:",
        "/Users/",
        "/private/tmp",
    ] {
        assert!(!prompt.contains(secret), "prompt leaked {secret:?}:\n{prompt}");
    }
    assert!(
        prompt.contains("vitest run"),
        "the prompt should still say what ran:\n{prompt}"
    );
}

fn runner(pid: u32, ppid: u32, root: &str, cwd: &str, args: &[&str], age: u64) -> Proc {
    let mut cmd = vec!["node", "/w/node_modules/vitest/vitest.mjs"];
    cmd.extend_from_slice(args);
    let mut proc = p(pid, ppid, "node", &cmd, age);
    proc.cwd = Some(cwd.into());
    proc.repo_root = Some(root.into());
    proc
}

#[test]
fn overlapping_test_runs_are_reported_with_their_checkout() {
    let mut s = machine();
    s.processes.extend([
        runner(
            3001,
            650,
            "/w/a",
            "/w/a/functions-main",
            &["run", "src/studio"],
            5 * MIN,
        ),
        runner(
            3002,
            650,
            "/w/a",
            "/w/a/functions-main",
            &["run", "src/studio/x.test.ts"],
            2 * MIN,
        ),
        runner(3003, 650, "/w/b", "/w/b/functions-main", &["run"], 3 * MIN),
        runner(3004, 650, "/w/a", "/w/a/frontend", &["run", "src/studio"], 3 * MIN),
    ]);
    let findings = evaluate(&s, &Config::default());
    let dups: Vec<_> = findings.iter().filter(|f| f.id.starts_with("dup:")).collect();
    assert_eq!(dups.len(), 1, "{dups:?}");
    assert_eq!(dups[0].id, "dup:3001-3002-3003");
    assert!(dups[0].summary.contains("different checkouts"), "{}", dups[0].summary);
    assert!(!dups[0].summary.contains("/w/"), "no paths in the summary");
}

#[test]
fn sustained_spotlight_load_lists_indexed_folders_and_opens_settings() {
    let mut s = machine();
    s.processes.push(Proc {
        cpu_percent: 120.0,
        ..p(5000, 1, "mds_stores", &["/System/.../mds_stores"], DAY)
    });
    s.disk = Some(swarmwatch::disk::DiskState {
        spotlight_indexed: vec![("/Users/me/dev/repo".into(), 340)],
        ..Default::default()
    });
    let cfg = Config::default();
    let busy = |secs| swarmwatch::rules::Observed {
        spotlight_busy_secs: Some(secs),
        ..Default::default()
    };
    let none = swarmwatch::rules::evaluate_observed(&s, &cfg, &busy(5 * MIN));
    assert!(!none.iter().any(|f| f.id == "spotlight:busy"), "not busy long enough");
    let findings = swarmwatch::rules::evaluate_observed(&s, &cfg, &busy(12 * MIN));
    let f = findings.iter().find(|f| f.id == "spotlight:busy").unwrap();
    assert!(f.detail.contains("/Users/me/dev/repo (340)"), "{}", f.detail);
    assert!(!f.summary.contains("/Users/"), "no paths to the AI: {}", f.summary);
    assert!(matches!(f.action, Some(Action::OpenUrl { .. })));
}
