use crate::config::ClassifyConfig;
use crate::model::Proc;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    TestRunner,
    ScriptRunner,
    DevServer,
    Emulator,
    TestBrowser,
    Typecheck,
    PackageManager,
    AgentCli,
    InlineScript,
    VirtualMachine,
    /// Matched one of the user's `dev_tool_patterns`.
    Custom,
    Other,
}

impl Kind {
    pub fn label(self) -> &'static str {
        match self {
            Kind::TestRunner => "test runner",
            Kind::ScriptRunner => "script (tsx/ts-node)",
            Kind::DevServer => "dev server",
            Kind::Emulator => "emulator",
            Kind::TestBrowser => "test browser",
            Kind::Typecheck => "typecheck",
            Kind::PackageManager => "package install",
            Kind::AgentCli => "AI agent",
            Kind::InlineScript => "inline script",
            Kind::VirtualMachine => "virtual machine",
            Kind::Custom => "dev tool",
            Kind::Other => "other",
        }
    }

    /// Kinds a development session starts and is expected to stop again.
    pub fn is_dev_tooling(self) -> bool {
        matches!(
            self,
            Kind::TestRunner
                | Kind::ScriptRunner
                | Kind::DevServer
                | Kind::Emulator
                | Kind::TestBrowser
                | Kind::Typecheck
                | Kind::InlineScript
                | Kind::Custom
        )
    }
}

fn basename(s: &str) -> &str {
    s.rsplit('/').next().unwrap_or(s)
}

pub fn classify(p: &Proc, c: &ClassifyConfig) -> Kind {
    let name = p.name.to_lowercase();
    let line = p.command_line();
    let lower = line.to_lowercase();
    let has = |needle: &str| lower.contains(needle);

    if has("com.apple.virtualization.virtualmachine") {
        return Kind::VirtualMachine;
    }
    // A shell running `-c "… vitest …"` only wraps the real runner, which is its child.
    if matches!(
        basename(&name),
        "zsh" | "bash" | "sh" | "fish" | "dash" | "ksh" | "tcsh" | "-zsh" | "-bash"
    ) {
        return Kind::Other;
    }
    if has("chrome for testing") || has("chrome-headless-shell") || has(".cache/puppeteer") || has("ms-playwright") {
        return Kind::TestBrowser;
    }
    if has("cloud-firestore-emulator")
        || has("pubsub-emulator")
        || has("datastore-emulator")
        || has("cloud-storage-rules-runtime")
        || has("firebase emulators:start")
    {
        return Kind::Emulator;
    }
    if has("vitest") || has("/jest") || has("jest-worker") || has("playwright test") || has("/mocha") {
        return Kind::TestRunner;
    }
    if name == "tsc" || has("typescript/lib/tsc") || has("/lib/tsc ") || lower.ends_with("/lib/tsc") || has("vue-tsc") {
        return Kind::Typecheck;
    }
    if name.starts_with("next-server")
        || has("next dev")
        || has("next start")
        || has("/vite/bin")
        || has("webpack-dev-server")
        || has("webpack serve")
        || has("hyperframes preview")
        || has("remotion studio")
        || has("astro dev")
    {
        return Kind::DevServer;
    }
    if has("tsx/dist/loader") || has("tsx/dist/cli") || has("--import tsx") || has("ts-node") {
        return Kind::ScriptRunner;
    }
    if matches!(basename(&name), "pnpm" | "npm" | "yarn" | "bun") && (has(" install") || has(" add ") || has(" fetch"))
    {
        return Kind::PackageManager;
    }
    let is_agent = |s: &str| c.agent_names.iter().any(|a| a == basename(s));
    if is_agent(&name) || p.cmd.iter().take(2).any(|a| is_agent(a)) {
        return Kind::AgentCli;
    }
    if c.dev_tool_patterns
        .iter()
        .any(|pat| !pat.is_empty() && line.contains(pat.as_str()))
    {
        return Kind::Custom;
    }
    if matches!(basename(&name), "node" | "bun" | "deno") && p.cmd.iter().skip(1).any(|a| a == "-e" || a == "--eval") {
        return Kind::InlineScript;
    }
    Kind::Other
}

/// True when the command or cwd lives in a temporary directory.
pub fn in_temp_dir(p: &Proc, c: &ClassifyConfig) -> bool {
    let temp = |s: &str| c.temp_dirs.iter().any(|t| !t.is_empty() && s.starts_with(t.as_str()));
    p.cwd.as_deref().is_some_and(temp) || p.cmd.iter().any(|a| temp(a))
}

/// Name of the `.app` bundle the executable belongs to, if any. Command-line
/// tools shipped inside a bundle (Xcode's `git`, `clang`) are not the app.
pub fn app_bundle(p: &Proc) -> Option<String> {
    let exe = p.cmd.first().map(String::as_str).unwrap_or(&p.name);
    if exe.contains(".app/Contents/Developer/") {
        return None;
    }
    let idx = exe.find(".app/")?;
    let start = exe[..idx].rfind('/').map(|i| i + 1).unwrap_or(0);
    Some(exe[start..idx].to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn proc(name: &str, cmd: &[&str]) -> Proc {
        Proc {
            name: name.into(),
            cmd: cmd.iter().map(|s| s.to_string()).collect(),
            ..Default::default()
        }
    }

    #[test]
    fn classifies_common_dev_tooling() {
        let c = ClassifyConfig::default();
        let k = |name: &str, cmd: &[&str]| classify(&proc(name, cmd), &c);
        assert_eq!(
            k(
                "node",
                &[
                    "node",
                    "--import",
                    "/w/node_modules/tsx/dist/loader.mjs",
                    "/w/bridge.ts"
                ]
            ),
            Kind::ScriptRunner
        );
        assert_eq!(k("next-server (v16.5.0)", &[]), Kind::DevServer);
        assert_eq!(
            k(
                "java",
                &[
                    "/usr/bin/java",
                    "-jar",
                    "/h/.cache/firebase/emulators/cloud-firestore-emulator-v1.22.0.jar"
                ]
            ),
            Kind::Emulator
        );
        assert_eq!(
            k("node", &["node", "/w/node_modules/vitest/vitest.mjs", "run"]),
            Kind::TestRunner
        );
        assert_eq!(
            k(
                "tsc",
                &[
                    "/w/node_modules/@typescript/typescript-darwin-arm64/lib/tsc",
                    "--noEmit"
                ]
            ),
            Kind::Typecheck
        );
        assert_eq!(
            k(
                "Google Chrome for Testing",
                &["/h/.cache/puppeteer/chrome/Google Chrome for Testing.app/Contents/MacOS/Google Chrome for Testing"]
            ),
            Kind::TestBrowser
        );
        assert_eq!(
            k("node", &["node", "-e", "setInterval(() => {}, 1000)"]),
            Kind::InlineScript
        );
        assert_eq!(k("claude", &["claude", "--model", "x"]), Kind::AgentCli);
        assert_eq!(k("node", &["node", "/usr/local/bin/codex"]), Kind::AgentCli);
        assert_eq!(
            k(
                "Google Chrome",
                &["/Applications/Google Chrome.app/Contents/MacOS/Google Chrome"]
            ),
            Kind::Other
        );
        assert_eq!(
            k(
                "zsh",
                &["/bin/zsh", "-c", "source snap.sh && eval 'pnpm exec vitest run'"]
            ),
            Kind::Other
        );
    }

    #[test]
    fn user_patterns_and_agent_names_extend_the_defaults() {
        let mut c = ClassifyConfig::default();
        c.dev_tool_patterns.push("my-dev-daemon".into());
        c.agent_names.push("my-agent".into());
        assert_eq!(
            classify(&proc("my-dev-daemon", &["/opt/bin/my-dev-daemon", "--watch"]), &c),
            Kind::Custom
        );
        assert_eq!(classify(&proc("my-agent", &["/opt/bin/my-agent"]), &c), Kind::AgentCli);
    }

    #[test]
    fn finds_app_bundle_names() {
        let p = proc("Orca", &["/Applications/Orca.app/Contents/MacOS/Orca"]);
        assert_eq!(app_bundle(&p).as_deref(), Some("Orca"));
        assert_eq!(app_bundle(&proc("node", &["node"])), None);
        let git = proc(
            "git",
            &["/Applications/Xcode.app/Contents/Developer/usr/bin/git", "status"],
        );
        assert_eq!(app_bundle(&git), None);
    }
}
