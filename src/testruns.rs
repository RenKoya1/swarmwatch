//! Test runs in progress and which of them overlap: the same package of the
//! same repository, with targets where one contains the other.

use crate::classify::{Kind, classify};
use crate::config::Config;
use crate::groups::owner_label;
use crate::model::Snapshot;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TestRun {
    pub pid: u32,
    pub owner: String,
    /// Directory of the run relative to its repository root ("." at the root).
    pub rel_dir: String,
    /// Identifies the checkout without exposing its path.
    pub checkout: u64,
    /// Test files or directories named on the command line; empty = whole suite.
    pub targets: Vec<String>,
    pub age_secs: u64,
}

/// Targets named after a vitest/jest runner: `None` when the command is not a
/// test run, empty when it names none (a `-t` pattern still loads every file).
pub fn test_targets(command: &str) -> Option<Vec<String>> {
    let words: Vec<&str> = command.split_whitespace().collect();
    let start = words
        .iter()
        .position(|w| w.ends_with("vitest") || w.ends_with("vitest.mjs") || *w == "jest" || w.ends_with("/jest"))?;
    let mut targets = Vec::new();
    let mut i = start + 1;
    while i < words.len() {
        let w = words[i];
        match w {
            "|" | "&&" | ";" | "||" => break,
            "run" | "related" => {}
            "--dir" | "--root" => {
                if let Some(dir) = words.get(i + 1) {
                    targets.push(dir.trim_start_matches("./").to_string());
                }
                i += 1;
            }
            "--config" | "-c" | "-t" | "--testNamePattern" | "--reporter" | "--project" | "--maxWorkers" => {
                i += 1;
                if let Some(quote) = words
                    .get(i)
                    .and_then(|v| v.chars().next())
                    .filter(|c| *c == '\'' || *c == '"')
                {
                    while i < words.len() && !(words[i].len() > 1 && words[i].ends_with(quote)) {
                        i += 1;
                    }
                }
            }
            _ if w.starts_with('-') || w.contains('>') => {}
            _ => targets.push(w.trim_start_matches("./").trim_end_matches('/').to_string()),
        }
        i += 1;
    }
    Some(targets)
}

fn contains(a: &str, b: &str) -> bool {
    a == b || a == "." || b.strip_prefix(a).is_some_and(|rest| rest.starts_with('/'))
}

/// Two target lists cover some of the same tests.
pub fn targets_overlap(a: &[String], b: &[String]) -> bool {
    a.is_empty() || b.is_empty() || a.iter().any(|x| b.iter().any(|y| contains(x, y) || contains(y, x)))
}

pub fn checkout_id(repo_root: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    repo_root.hash(&mut h);
    h.finish()
}

pub fn relative_dir(repo_root: &str, cwd: &str) -> String {
    match cwd.strip_prefix(repo_root) {
        Some(rest) if rest.trim_matches('/').is_empty() => ".".into(),
        Some(rest) => rest.trim_start_matches('/').to_string(),
        None => ".".into(),
    }
}

/// Outermost test-runner processes, one per run.
pub fn runs(s: &Snapshot, cfg: &Config) -> Vec<TestRun> {
    let c = &cfg.classify;
    s.processes
        .iter()
        .filter(|p| classify(p, c) == Kind::TestRunner)
        .filter(|p| !s.process(p.ppid).is_some_and(|pp| classify(pp, c) == Kind::TestRunner))
        .filter_map(|p| {
            let root = p.repo_root.as_deref()?;
            let cwd = p.cwd.as_deref()?;
            Some(TestRun {
                pid: p.pid,
                owner: owner_label(s, p, c),
                rel_dir: relative_dir(root, cwd),
                checkout: checkout_id(root),
                targets: test_targets(&p.command_line())?,
                age_secs: p.age_secs(s.taken_at),
            })
        })
        .collect()
}

/// Groups of two or more runs that overlap with a member of the group, per package.
pub fn overlapping_groups(runs: &[TestRun]) -> Vec<Vec<&TestRun>> {
    let mut groups: Vec<Vec<&TestRun>> = Vec::new();
    for run in runs {
        let joined = groups.iter_mut().find(|g| {
            g.iter()
                .any(|o| o.rel_dir == run.rel_dir && targets_overlap(&o.targets, &run.targets))
        });
        match joined {
            Some(g) => g.push(run),
            None => groups.push(vec![run]),
        }
    }
    groups.retain(|g| g.len() > 1);
    groups
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn reads_targets() {
        assert_eq!(test_targets("pnpm exec vitest run"), Some(vec![]));
        assert_eq!(
            test_targets("pnpm exec vitest run --config ../v.mts src/a src/b.test.ts -t 'x y'"),
            Some(v(&["src/a", "src/b.test.ts"]))
        );
        assert_eq!(test_targets("npx vitest run --dir ./src/x"), Some(v(&["src/x"])));
        assert_eq!(test_targets("tsc --noEmit"), None);
    }

    #[test]
    fn overlap_is_containment_or_whole_suite() {
        assert!(targets_overlap(&v(&["src/studio"]), &v(&["src/studio/a.test.ts"])));
        assert!(targets_overlap(&[], &v(&["src/a"])));
        assert!(!targets_overlap(&v(&["src/studio"]), &v(&["src/studios"])));
        assert!(!targets_overlap(&v(&["src/a"]), &v(&["src/b"])));
    }

    #[test]
    fn relative_dirs() {
        assert_eq!(relative_dir("/w/repo", "/w/repo/functions-main"), "functions-main");
        assert_eq!(relative_dir("/w/repo", "/w/repo"), ".");
    }
}
