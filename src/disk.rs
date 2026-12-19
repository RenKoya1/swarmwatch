//! Disk the agents leave behind: worktrees whose work has landed, package
//! stores that only grow, and how full the disk is. Scans run on a slow
//! timer with timeouts; every removal is a proposal, re-checked before it runs.

use crate::config::{Config, DiskConfig};
use crate::model::Snapshot;
use crate::util::run;
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::time::{Duration, SystemTime};

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct WorktreeCandidate {
    pub repo: String,
    pub path: String,
    pub branch: String,
    /// The base ref its commits were found in.
    pub merged_into: String,
    pub idle_secs: u64,
    pub has_node_modules: bool,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct StoreUsage {
    pub path: String,
    pub bytes: u64,
    /// Where the prune command runs.
    pub run_in: String,
    pub prune_command: Vec<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct DiskState {
    pub scanned_at: u64,
    pub free_bytes: u64,
    pub total_bytes: u64,
    pub worktrees: Vec<WorktreeCandidate>,
    pub stores: Vec<StoreUsage>,
    /// Development folders Spotlight indexes, with how many `package.json` files it holds for each.
    #[serde(default)]
    pub spotlight_indexed: Vec<(String, u64)>,
    pub errors: Vec<String>,
}

/// Folders (first `depth` path components) holding at least `min` indexed `package.json`
/// files: a project's sources and node_modules that Spotlight re-indexes on every change.
pub fn spotlight_indexed(depth: usize, min: u64) -> Vec<(String, u64)> {
    let Ok(out) = run(
        &["mdfind".into(), "-name".into(), "package.json".into()],
        None,
        Duration::from_secs(90),
    ) else {
        return Vec::new();
    };
    let mut counts: std::collections::HashMap<String, u64> = std::collections::HashMap::new();
    for line in out
        .lines()
        .filter(|l| l.ends_with("/package.json") && l.starts_with("/Users/"))
    {
        let parts: Vec<&str> = line.split('/').take(depth + 1).collect();
        if parts.len() == depth + 1 {
            *counts.entry(parts.join("/")).or_default() += 1;
        }
    }
    let mut v: Vec<(String, u64)> = counts.into_iter().filter(|(_, n)| *n >= min).collect();
    v.sort_by(|a, b| b.1.cmp(&a.1));
    v.truncate(8);
    v
}

fn git(args: &[&str], secs: u64) -> Option<String> {
    let mut argv = vec!["env".to_string(), "GIT_OPTIONAL_LOCKS=0".into(), "git".into()];
    argv.extend(args.iter().map(|a| a.to_string()));
    run(&argv, None, Duration::from_secs(secs)).ok()
}

/// Free and total bytes of the filesystem holding `path`.
pub fn free_space(path: &str) -> Option<(u64, u64)> {
    let c = std::ffi::CString::new(path).ok()?;
    let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statvfs(c.as_ptr(), &mut st) } != 0 {
        return None;
    }
    let frag = st.f_frsize as u64;
    Some((st.f_bavail as u64 * frag, st.f_blocks as u64 * frag))
}

/// Main worktrees of the repositories to look at: configured ones plus those agents work in.
pub fn repos(s: &Snapshot, cfg: &DiskConfig) -> Vec<String> {
    let mut roots: Vec<String> = cfg.repos.clone();
    if cfg.discover_repos {
        roots.extend(s.processes.iter().filter_map(|p| p.repo_root.clone()));
    }
    roots.sort();
    roots.dedup();
    let mut mains: Vec<String> = roots
        .iter()
        .filter_map(|r| {
            let common = git(
                &["-C", r, "rev-parse", "--path-format=absolute", "--git-common-dir"],
                10,
            )?;
            let common = common.trim();
            Some(common.strip_suffix("/.git").unwrap_or(common).to_string())
        })
        .filter(|m| Path::new(m).is_dir())
        .collect();
    mains.sort();
    mains.dedup();
    mains
}

fn in_use(s: &Snapshot, path: &str) -> bool {
    let prefix = format!("{}/", path.trim_end_matches('/'));
    s.processes
        .iter()
        .filter_map(|p| p.cwd.as_deref())
        .any(|cwd| cwd == path || cwd.starts_with(&prefix))
}

/// Seconds since git last touched the worktree (its index, else the directory).
fn idle_secs(path: &str, gitdir: Option<&str>) -> u64 {
    let touched = gitdir
        .map(|g| Path::new(g).join("index"))
        .filter(|i| i.exists())
        .unwrap_or_else(|| Path::new(path).to_path_buf());
    std::fs::metadata(touched)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| SystemTime::now().duration_since(t).ok())
        .map_or(0, |d| d.as_secs())
}

fn merged_into(path: &str, bases: &[String]) -> Option<String> {
    for base in bases {
        if git(&["-C", path, "rev-parse", "--verify", "--quiet", base], 10).is_none() {
            continue;
        }
        if git(&["-C", path, "merge-base", "--is-ancestor", "HEAD", base], 20).is_some() {
            return Some(base.clone());
        }
        // Cherry-picked or squashed: every commit of HEAD has an equivalent in base.
        if let Some(out) = git(&["-C", path, "cherry", base, "HEAD"], 30)
            && !out.lines().any(|l| l.starts_with('+'))
        {
            return Some(base.clone());
        }
    }
    None
}

/// Whether a worktree may be removed right now: clean, unused, unlocked.
pub fn removable_now(s: &Snapshot, path: &str) -> Result<(), String> {
    if in_use(s, path) {
        return Err("a process is working in it".into());
    }
    match git(&["-C", path, "status", "--porcelain", "--untracked-files=normal"], 60) {
        Some(out) if out.trim().is_empty() => Ok(()),
        Some(_) => Err("it has uncommitted or untracked files".into()),
        None => Err("git status did not answer".into()),
    }
}

fn worktrees(
    s: &Snapshot,
    repo: &str,
    cfg: &DiskConfig,
    protected: &dyn Fn(&str) -> bool,
    errors: &mut Vec<String>,
) -> Vec<WorktreeCandidate> {
    let Some(list) = git(&["-C", repo, "worktree", "list", "--porcelain"], 30) else {
        errors.push("git worktree list failed for a repository".into());
        return Vec::new();
    };
    let mut out = Vec::new();
    for (i, block) in list.split("\n\n").enumerate() {
        let field = |k: &str| block.lines().find_map(|l| l.strip_prefix(k).map(str::to_string));
        let Some(path) = field("worktree ") else { continue };
        let skip = i == 0
            || block
                .lines()
                .any(|l| l == "bare" || l.starts_with("locked") || l.starts_with("prunable"));
        // A detached checkout is usually a release or deploy tree kept on purpose.
        let detached = block.lines().any(|l| l == "detached");
        if skip
            || (detached && !cfg.include_detached)
            || protected(&path)
            || !Path::new(&path).is_dir()
            || in_use(s, &path)
        {
            continue;
        }
        let gitdir = std::fs::read_to_string(Path::new(&path).join(".git"))
            .ok()
            .and_then(|t| t.trim().strip_prefix("gitdir: ").map(str::to_string));
        let idle = idle_secs(&path, gitdir.as_deref());
        if idle < cfg.worktree_min_idle_secs {
            continue;
        }
        let Some(base) = merged_into(&path, &cfg.base_refs) else {
            continue;
        };
        if removable_now(s, &path).is_err() {
            continue;
        }
        out.push(WorktreeCandidate {
            repo: repo.to_string(),
            branch: field("branch refs/heads/").unwrap_or_else(|| "(detached)".into()),
            merged_into: base,
            idle_secs: idle,
            has_node_modules: Path::new(&path).join("node_modules").is_dir(),
            path,
        });
    }
    out
}

fn dir_bytes(path: &str, secs: u64) -> Option<u64> {
    let out = run(
        &["du".into(), "-sk".into(), path.into()],
        None,
        Duration::from_secs(secs),
    )
    .ok()?;
    out.split_whitespace().next()?.parse::<u64>().ok().map(|kb| kb * 1024)
}

fn stores(repos: &[String], cfg: &DiskConfig, errors: &mut Vec<String>) -> Vec<StoreUsage> {
    let mut candidates: Vec<(String, String)> = Vec::new();
    for repo in repos {
        candidates.push((format!("{repo}/node_modules/.pnpm-store"), repo.clone()));
    }
    if let Some(home) = dirs::home_dir().filter(|_| cfg.home_store) {
        let h = home.to_string_lossy().into_owned();
        candidates.push((format!("{h}/Library/pnpm/store"), h));
    }
    candidates.extend(cfg.stores.iter().map(|s| (s.clone(), s.clone())));
    candidates.sort();
    candidates.dedup();
    candidates
        .into_iter()
        .filter(|(p, _)| Path::new(p).is_dir())
        .filter_map(|(path, run_in)| match dir_bytes(&path, cfg.du_timeout_secs) {
            Some(bytes) => Some(StoreUsage {
                path,
                bytes,
                run_in,
                prune_command: cfg.store_prune_command.clone(),
            }),
            None => {
                errors.push("a package store was too large to measure within du_timeout_secs".into());
                None
            }
        })
        .collect()
}

/// The full scan: slow (git per worktree, du per store); run it off the UI thread.
pub fn scan(s: &Snapshot, cfg: &Config) -> DiskState {
    let mut errors = Vec::new();
    let repos = repos(s, &cfg.disk);
    let protected = |path: &str| cfg.is_protected(path);
    let worktrees = repos
        .iter()
        .flat_map(|r| worktrees(s, r, &cfg.disk, &protected, &mut errors))
        .collect();
    let stores = stores(&repos, &cfg.disk, &mut errors);
    let (free_bytes, total_bytes) = free_space(&cfg.disk.volume).unwrap_or((0, 0));
    DiskState {
        scanned_at: s.taken_at,
        free_bytes,
        total_bytes,
        worktrees,
        stores,
        spotlight_indexed: if cfg.spotlight.enabled {
            spotlight_indexed(cfg.spotlight.folder_depth, cfg.spotlight.min_package_files)
        } else {
            Vec::new()
        },
        errors,
    }
}

/// Substitutes `{repo}` and `{path}` in the configured removal command.
pub fn removal_command(template: &[String], repo: &str, path: &str) -> Vec<String> {
    template
        .iter()
        .map(|a| a.replace("{repo}", repo).replace("{path}", path))
        .collect()
}
