//! Worktree candidates in a real temporary repository.

use std::path::Path;
use std::process::Command;
use swarmwatch::config::Config;
use swarmwatch::disk::scan;
use swarmwatch::model::{Proc, Snapshot};
use swarmwatch::rules::{Action, evaluate};

fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args([
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@example.com",
            "-c",
            "core.hooksPath=/dev/null",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

struct Fixture {
    root: std::path::PathBuf,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn fixture(name: &str) -> Fixture {
    let root = std::env::temp_dir().join(format!("swarmwatch-disk-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let repo = root.join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    std::fs::write(repo.join("a.txt"), "a").unwrap();
    git(&repo, &["add", "a.txt"]);
    git(&repo, &["commit", "-q", "-m", "base"]);
    for name in ["feature-x", "dirty", "unmerged", "busy"] {
        git(
            &repo,
            &["worktree", "add", "-q", "-b", name, root.join(name).to_str().unwrap()],
        );
    }
    git(
        &repo,
        &[
            "worktree",
            "add",
            "-q",
            "--detach",
            root.join("detached").to_str().unwrap(),
        ],
    );
    // feature-x lands: a commit that main then fast-forwards to.
    std::fs::write(root.join("feature-x/b.txt"), "b").unwrap();
    git(&root.join("feature-x"), &["add", "b.txt"]);
    git(&root.join("feature-x"), &["commit", "-q", "-m", "feature"]);
    git(&repo, &["merge", "-q", "--ff-only", "feature-x"]);
    std::fs::write(root.join("dirty/scratch.txt"), "x").unwrap();
    std::fs::write(root.join("unmerged/c.txt"), "c").unwrap();
    git(&root.join("unmerged"), &["add", "c.txt"]);
    git(&root.join("unmerged"), &["commit", "-q", "-m", "not merged"]);
    Fixture { root }
}

fn config(repo: &Path) -> Config {
    let mut cfg = Config::default();
    cfg.disk.repos = vec![repo.to_string_lossy().into_owned()];
    cfg.disk.discover_repos = false;
    cfg.disk.base_refs = vec!["main".into()];
    cfg.disk.worktree_min_idle_secs = 0;
    cfg.disk.home_store = false;
    cfg.spotlight.enabled = false;
    cfg
}

fn snapshot_with_process_in(dir: &Path) -> Snapshot {
    Snapshot {
        taken_at: 1,
        processes: vec![Proc {
            pid: 42,
            ppid: 1,
            name: "zsh".into(),
            cwd: Some(dir.to_string_lossy().into_owned()),
            ..Default::default()
        }],
        ..Default::default()
    }
}

#[test]
fn only_a_landed_clean_unused_branch_worktree_is_proposed() {
    let f = fixture("landed");
    let repo = f.root.join("repo").canonicalize().unwrap();
    let busy = f.root.join("busy").canonicalize().unwrap();
    let cfg = config(&repo);
    let mut s = snapshot_with_process_in(&busy);
    let state = scan(&s, &cfg);
    let names: Vec<String> = state
        .worktrees
        .iter()
        .map(|w| w.path.rsplit('/').next().unwrap().to_string())
        .collect();
    assert_eq!(names, ["feature-x"], "errors: {:?}", state.errors);
    assert_eq!(state.worktrees[0].merged_into, "main");

    s.disk = Some(state);
    let finding = evaluate(&s, &cfg)
        .into_iter()
        .find(|f| f.id.starts_with("worktree:"))
        .unwrap();
    assert!(matches!(finding.action, Some(Action::RemoveWorktree { .. })));
    assert!(
        !finding.summary.contains("feature-x") && !finding.summary.contains('/'),
        "{}",
        finding.summary
    );
}

#[test]
fn detached_worktrees_are_included_only_when_asked() {
    let f = fixture("detached");
    let repo = f.root.join("repo").canonicalize().unwrap();
    let mut cfg = config(&repo);
    cfg.disk.include_detached = true;
    let names: Vec<String> = scan(&Snapshot::default(), &cfg)
        .worktrees
        .iter()
        .map(|w| w.path.rsplit('/').next().unwrap().to_string())
        .collect();
    assert!(names.contains(&"detached".to_string()), "{names:?}");
    assert!(
        names.contains(&"busy".to_string()),
        "nothing runs in it in this snapshot"
    );
}

#[test]
fn removal_rechecks_and_never_forces() {
    use swarmwatch::actions::remove_worktree;
    use swarmwatch::disk::removal_command;
    let f = fixture("remove");
    let repo = f.root.join("repo").canonicalize().unwrap();
    let path = |n: &str| f.root.join(n).canonicalize().unwrap().to_string_lossy().into_owned();
    let template = Config::default().disk.worktree_remove_command;
    let cmd = |p: &str| removal_command(&template, repo.to_str().unwrap(), p);
    let empty = Snapshot::default();

    let forced: Vec<String> = cmd(&path("feature-x"))
        .into_iter()
        .chain(["--force".to_string()])
        .collect();
    assert!(remove_worktree(&empty, &path("feature-x"), &forced).is_err());

    let dirty = remove_worktree(&empty, &path("dirty"), &cmd(&path("dirty")));
    assert!(dirty.unwrap_err().to_string().contains("uncommitted"));

    let busy = snapshot_with_process_in(Path::new(&path("busy")));
    let in_use = remove_worktree(&busy, &path("busy"), &cmd(&path("busy")));
    assert!(in_use.unwrap_err().to_string().contains("process"));

    let landed = path("feature-x");
    remove_worktree(&empty, &landed, &cmd(&landed)).unwrap();
    assert!(!Path::new(&landed).exists());
    assert!(
        Path::new(&path("dirty")).join("scratch.txt").exists(),
        "others untouched"
    );
}
