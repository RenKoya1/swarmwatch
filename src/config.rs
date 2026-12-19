use crate::classify::Kind;
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// Seconds between checks in the menu bar app.
    pub interval_secs: u64,
    /// Run the automatic tier without asking.
    pub auto_apply: bool,
    /// An orphan (parent exited) must be at least this old before it is stopped automatically.
    pub orphan_min_age_secs: u64,
    /// A test run older than this is proposed for review.
    pub long_test_secs: u64,
    /// A heavy-slot hold older than this is proposed for review.
    pub long_slot_secs: u64,
    /// The Docker VM is reported when it holds at least this many bytes.
    pub docker_vm_min_bytes: u64,
    /// Substrings of a command line that are never stopped automatically or proposed.
    pub never_touch: Vec<String>,
    pub classify: ClassifyConfig,
    pub thresholds: Thresholds,
    pub menu: MenuConfig,
    pub agent: AgentQueryConfig,
    pub history: HistoryConfig,
    pub docker: DockerConfig,
    pub disk: DiskConfig,
    pub spotlight: SpotlightConfig,
    /// A run that spins one core alone, or uses no CPU and no disk, this long is called stuck.
    pub stuck_secs: u64,
    pub heavy_slot: HeavySlotConfig,
    pub ai: AiConfig,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct ClassifyConfig {
    /// Executable names counted as AI agents; their descendants are grouped under them.
    pub agent_names: Vec<String>,
    /// Extra command-line substrings to treat as development tooling ("custom" kind).
    pub dev_tool_patterns: Vec<String>,
    /// Path prefixes that count as temporary directories.
    pub temp_dirs: Vec<String>,
    /// Kinds an orphan may be stopped automatically as. Remove one to only report it.
    pub auto_kinds: Vec<Kind>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Thresholds {
    /// 1-minute load per core above which the load is explained.
    pub load_per_core_info: f64,
    /// 1-minute load per core that counts toward an automatic AI diagnosis.
    pub load_per_core_anomaly: f64,
    /// Available/total memory below which memory use is explained.
    pub memory_available_info: f64,
    /// Available/total memory that counts toward an automatic AI diagnosis.
    pub memory_available_anomaly: f64,
    /// Total container CPU percent above which quiet-container advice is skipped.
    pub docker_busy_cpu_percent: f32,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct MenuConfig {
    /// Owners listed under CPU and under memory.
    pub top_owners: usize,
    pub notifications: bool,
}

impl Default for ClassifyConfig {
    fn default() -> Self {
        ClassifyConfig {
            agent_names: [
                "claude",
                "codex",
                "gemini",
                "cursor-agent",
                "agy",
                "opencode",
                "aider",
                "amp",
            ]
            .map(String::from)
            .to_vec(),
            dev_tool_patterns: Vec::new(),
            temp_dirs: ["/tmp/", "/private/tmp/", "/var/folders/", "/private/var/folders/"]
                .map(String::from)
                .to_vec(),
            auto_kinds: vec![
                Kind::TestRunner,
                Kind::ScriptRunner,
                Kind::DevServer,
                Kind::Emulator,
                Kind::TestBrowser,
                Kind::Typecheck,
                Kind::InlineScript,
                Kind::Custom,
            ],
        }
    }
}

impl Default for Thresholds {
    fn default() -> Self {
        Thresholds {
            load_per_core_info: 1.1,
            load_per_core_anomaly: 1.2,
            memory_available_info: 0.10,
            memory_available_anomaly: 0.08,
            docker_busy_cpu_percent: 20.0,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct SpotlightConfig {
    pub enabled: bool,
    /// Spotlight's processes (mds, mds_stores, mdworker) together above this CPU percent count as busy.
    pub busy_cpu_percent: f32,
    /// Busy this long (seconds) before suggesting exclusions.
    pub busy_secs: u64,
    /// Indexed folders are grouped at this many path components (e.g. 4 = /Users/me/dev/repo).
    pub folder_depth: usize,
    /// Only folders with at least this many indexed package.json files are listed.
    pub min_package_files: u64,
    /// Opened by the finding's button. macOS has no command to edit Spotlight's privacy list.
    pub settings_url: String,
}

impl Default for SpotlightConfig {
    fn default() -> Self {
        SpotlightConfig {
            enabled: true,
            busy_cpu_percent: 80.0,
            busy_secs: 10 * 60,
            folder_depth: 5,
            min_package_files: 20,
            settings_url: "x-apple.systempreferences:com.apple.Spotlight-Settings.extension".into(),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct DiskConfig {
    /// Seconds between worktree and store scans (git and du are slow).
    pub scan_interval_secs: u64,
    /// Repositories to look at, besides those agents are working in.
    pub repos: Vec<String>,
    /// Also look at the repositories running processes work in.
    pub discover_repos: bool,
    /// A worktree counts as landed when all its commits are in one of these refs.
    pub base_refs: Vec<String>,
    /// Worktrees git has not touched for this long are candidates.
    pub worktree_min_idle_secs: u64,
    /// Also propose detached-HEAD worktrees (often release or deploy trees kept on purpose).
    pub include_detached: bool,
    /// `{repo}` and `{path}` are replaced; never add --force.
    pub worktree_remove_command: Vec<String>,
    /// Extra package stores to measure.
    pub stores: Vec<String>,
    /// Also measure pnpm's store in the home folder.
    pub home_store: bool,
    /// Stores above this size are proposed for pruning.
    pub store_max_bytes: u64,
    /// Runs in the store's project directory.
    pub store_prune_command: Vec<String>,
    pub du_timeout_secs: u64,
    /// Filesystem to report free space for.
    pub volume: String,
    /// Report when less than this share of the disk is free.
    pub min_free_ratio: f64,
}

impl Default for DiskConfig {
    fn default() -> Self {
        DiskConfig {
            scan_interval_secs: 30 * 60,
            repos: Vec::new(),
            discover_repos: true,
            base_refs: vec!["origin/main".into(), "origin/HEAD".into()],
            worktree_min_idle_secs: 3600,
            include_detached: false,
            worktree_remove_command: ["git", "-C", "{repo}", "worktree", "remove", "{path}"]
                .map(String::from)
                .to_vec(),
            stores: Vec::new(),
            home_store: true,
            store_max_bytes: 20 * 1024 * 1024 * 1024,
            store_prune_command: vec!["pnpm".into(), "store".into(), "prune".into()],
            du_timeout_secs: 120,
            volume: "/System/Volumes/Data".into(),
            min_free_ratio: 0.15,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct DockerConfig {
    /// Quit Docker Desktop after it has been quiet (no container, low VM CPU, no
    /// docker client) this long, in seconds. 0 only proposes it.
    pub auto_quit_idle_secs: u64,
    /// VM CPU percent below which Docker counts as quiet.
    pub idle_vm_cpu_percent: f32,
    /// After an automatic quit, wait this long before quitting automatically again.
    pub auto_quit_cooldown_secs: u64,
}

impl Default for DockerConfig {
    fn default() -> Self {
        DockerConfig {
            auto_quit_idle_secs: 30 * 60,
            idle_vm_cpu_percent: 15.0,
            auto_quit_cooldown_secs: 6 * 3600,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct HistoryConfig {
    pub enabled: bool,
    /// Day files older than this are deleted.
    pub retention_days: u64,
    /// Owners kept per record, busiest first.
    pub owners_per_record: usize,
}

impl Default for HistoryConfig {
    fn default() -> Self {
        HistoryConfig {
            enabled: true,
            retention_days: 14,
            owners_per_record: 15,
        }
    }
}

/// What `swarmwatch should-run` and the MCP tool tell other agents.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct AgentQueryConfig {
    /// 1-minute load per core above which agents are told to wait.
    pub busy_load_per_core: f64,
    /// The menu bar app's state is used when at most this old; else a fresh scan runs.
    pub state_max_age_secs: u64,
}

impl Default for AgentQueryConfig {
    fn default() -> Self {
        AgentQueryConfig {
            busy_load_per_core: 1.5,
            state_max_age_secs: 120,
        }
    }
}

impl Default for MenuConfig {
    fn default() -> Self {
        MenuConfig {
            top_owners: 6,
            notifications: true,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct HeavySlotConfig {
    /// Command that prints `heavy_slot.py status --json`. Empty disables the integration.
    pub status_command: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct AiConfig {
    pub enabled: bool,
    /// Command that reads a prompt on stdin and prints the answer.
    pub command: Vec<String>,
    pub timeout_secs: u64,
    /// Minimum seconds between automatic diagnoses.
    pub cooldown_secs: u64,
    /// Consecutive anomalous checks before an automatic diagnosis.
    pub trigger_after_checks: u32,
    /// Language of the diagnosis, e.g. "Japanese" or "English".
    pub language: String,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            interval_secs: 30,
            auto_apply: true,
            orphan_min_age_secs: 3600,
            long_test_secs: 20 * 60,
            long_slot_secs: 20 * 60,
            docker_vm_min_bytes: 8 * 1024 * 1024 * 1024,
            never_touch: [
                "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
                "/Applications/Safari.app",
                "/Applications/Orca.app",
                "herdr",
                "mcp",
                "Visual Studio Code.app",
                "Cursor.app",
                "Ghostty.app",
                "iTerm.app",
                "Terminal.app",
            ]
            .iter()
            .map(|s| s.to_string())
            .collect(),
            classify: ClassifyConfig::default(),
            thresholds: Thresholds::default(),
            menu: MenuConfig::default(),
            agent: AgentQueryConfig::default(),
            history: HistoryConfig::default(),
            docker: DockerConfig::default(),
            disk: DiskConfig::default(),
            spotlight: SpotlightConfig::default(),
            stuck_secs: 15 * 60,
            heavy_slot: HeavySlotConfig::default(),
            ai: AiConfig::default(),
        }
    }
}

impl Default for HeavySlotConfig {
    fn default() -> Self {
        let script = dirs::home_dir().map(|h| h.join(".agent-heavy-slot/heavy_slot.py"));
        let status_command = match script {
            Some(path) if path.exists() => vec![
                "python3".into(),
                path.to_string_lossy().into_owned(),
                "status".into(),
                "--json".into(),
            ],
            _ => Vec::new(),
        };
        HeavySlotConfig { status_command }
    }
}

impl Default for AiConfig {
    fn default() -> Self {
        AiConfig {
            enabled: true,
            command: vec!["claude".into(), "-p".into()],
            timeout_secs: 180,
            cooldown_secs: 30 * 60,
            trigger_after_checks: 10,
            language: "English".into(),
        }
    }
}

pub fn data_dir() -> PathBuf {
    dirs::data_dir().unwrap_or_else(std::env::temp_dir).join("swarmwatch")
}

/// `$SWARMWATCH_CONFIG` when set, else `config.toml` in the data directory.
pub fn config_path() -> PathBuf {
    std::env::var_os("SWARMWATCH_CONFIG")
        .map(PathBuf::from)
        .unwrap_or_else(|| data_dir().join("config.toml"))
}

impl Config {
    pub fn load() -> Result<Config> {
        let path = config_path();
        if !path.exists() {
            return Ok(Config::default());
        }
        let text = std::fs::read_to_string(&path).with_context(|| format!("reading {}", path.display()))?;
        toml::from_str(&text).with_context(|| format!("parsing {}", path.display()))
    }

    pub fn write_default_if_missing() -> Result<PathBuf> {
        let path = config_path();
        if !path.exists() {
            std::fs::create_dir_all(data_dir())?;
            std::fs::write(&path, toml::to_string_pretty(&Config::default())?)?;
        }
        Ok(path)
    }

    pub fn is_protected(&self, command_line: &str) -> bool {
        self.never_touch
            .iter()
            .any(|needle| !needle.is_empty() && command_line.contains(needle.as_str()))
    }
}
