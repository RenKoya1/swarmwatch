use crate::config::data_dir;
use crate::docker;
use crate::model::Snapshot;
use crate::rules::{Action, Finding};
use crate::util::now_secs;
use anyhow::{Result, bail};
use serde_json::json;
use std::io::Write;
use std::time::{Duration, Instant};

fn alive(pid: u32) -> bool {
    unsafe { libc::kill(pid as i32, 0) == 0 }
}

fn signal(pid: u32, sig: i32) {
    unsafe {
        libc::kill(pid as i32, sig);
    }
}

/// Stop a process tree: SIGTERM so each process can clean up, SIGKILL after a grace period.
/// Refuses when the pid now belongs to a different process than the one judged.
pub fn kill_tree(snapshot: &Snapshot, pid: u32, started_at: u64, grace: Duration) -> Result<usize> {
    let Some(root) = snapshot.process(pid) else {
        bail!("pid {pid} is gone")
    };
    if root.started_at != started_at {
        bail!("pid {pid} now belongs to another process");
    }
    let tree: Vec<u32> = snapshot.tree(pid).iter().map(|p| p.pid).collect();
    for &p in tree.iter().rev() {
        signal(p, libc::SIGTERM);
    }
    let deadline = Instant::now() + grace;
    while Instant::now() < deadline && tree.iter().any(|&p| alive(p)) {
        std::thread::sleep(Duration::from_millis(100));
    }
    for &p in &tree {
        if alive(p) {
            signal(p, libc::SIGKILL);
        }
    }
    Ok(tree.len())
}

/// Runs a finding's action against a fresh snapshot and records the outcome.
pub fn apply(finding: &Finding, fresh: &Snapshot) -> Result<String> {
    let result = match &finding.action {
        None => bail!("{} has no action", finding.id),
        Some(Action::KillTree { pid, started_at }) => {
            kill_tree(fresh, *pid, *started_at, Duration::from_secs(5)).map(|n| format!("stopped {n} process(es)"))
        }
        Some(Action::StopContainers { names }) => {
            docker::stop_containers(names).map(|_| format!("stopped {} container(s)", names.len()))
        }
        Some(Action::QuitDockerDesktop) => docker::quit_desktop().map(|_| "quit Docker Desktop".to_string()),
        Some(Action::RemoveWorktree { path, command }) => remove_worktree(fresh, path, command),
        Some(Action::PruneStore { path, run_in, command }) => {
            crate::util::run_in(command, Some(run_in), None, Duration::from_secs(1800))
                .map(|_| format!("pruned the store at {path}"))
        }
        Some(Action::OpenUrl { url }) => crate::util::run(&["open".into(), url.clone()], None, Duration::from_secs(20))
            .map(|_| "opened the settings".to_string()),
    };
    journal(finding, &result);
    result
}

/// Re-checks the worktree against this moment, then runs the configured removal command.
pub fn remove_worktree(fresh: &Snapshot, path: &str, command: &[String]) -> Result<String> {
    if command.iter().any(|a| a == "--force" || a == "-f") {
        bail!("refusing a worktree removal command with --force");
    }
    if let Err(why) = crate::disk::removable_now(fresh, path) {
        bail!("kept {path}: {why}");
    }
    crate::util::run(command, None, Duration::from_secs(1800))?;
    Ok(format!("removed worktree {path}"))
}

pub fn journal(finding: &Finding, result: &Result<String>) {
    let entry = json!({
        "at": now_secs(),
        "id": finding.id,
        "tier": finding.tier,
        "title": finding.title,
        "detail": finding.detail,
        "reclaim_bytes": finding.reclaim_bytes,
        "ok": result.is_ok(),
        "result": match result { Ok(s) => s.clone(), Err(e) => e.to_string() },
    });
    if let Ok(mut f) = private_file(&journal_path(), true) {
        let _ = writeln!(f, "{entry}");
    }
}

/// Opens a file only the owner can read: the journal holds full command lines.
pub fn private_file(path: &std::path::Path, append: bool) -> std::io::Result<std::fs::File> {
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    std::fs::create_dir_all(data_dir())?;
    let file = std::fs::OpenOptions::new()
        .create(true)
        .append(append)
        .write(true)
        .truncate(!append)
        .mode(0o600)
        .open(path)?;
    file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
    Ok(file)
}

pub fn journal_path() -> std::path::PathBuf {
    data_dir().join("journal.jsonl")
}
