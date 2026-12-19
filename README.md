# swarmwatch

A macOS menu bar app for people who run many AI coding agents at once (Claude Code, Codex, Gemini, Orca workers …). It shows which agent or app is using the CPU and memory, cleans up what the agents leave behind, and asks an AI to explain the bottleneck when the machine stays overloaded.

![menu bar](docs/menubar.png)

## What it does

- **Shows where the load comes from, by owner.** Every process is attributed to the nearest AI agent above it (`claude @my-repo (pid 123)`), else to its app. Per-process memory is the macOS physical footprint, the number Activity Monitor shows, not RSS. Machine memory "used" is Activity Monitor's Memory Used (app + wired + compressed); "available" is the rest, file cache included; the kernel's memory-pressure level is checked too.
- **Cleans up leftovers automatically, from facts only.** A process tree is stopped without asking only when all of these hold:
  - its parent has exited (it was re-parented to launchd);
  - it is development tooling (test runner, tsx script, dev server, emulator, test browser, typecheck, or an inline `node -e` from a temp dir);
  - it is older than `orphan_min_age_secs` (1 hour by default);
  - it is not a launchd job (those have parent pid 1 by design);
  - nothing in its tree holds a heavy-run slot or matches `never_touch`.

  When a configured heavy-slot command cannot be read, or the docker CLI cannot list containers, swarmwatch says so in the menu and holds back the advice that would depend on it.

  Stopping is SIGTERM first, SIGKILL after 5 seconds, and it is refused if the pid now belongs to another process.
- **Tells a long run from a stuck one.** Across checks, a working run moves CPU time, disk I/O or its set of processes. A run where one process has spun at a full core alone, with no disk I/O and no new processes, for `stuck_secs` (15 min), or that has used no CPU and no disk at all for that long, is reported as "may be stuck", even before it counts as long.
- **Flags overlapping test runs:** runs in the same package whose targets contain one another, saying whether they share a checkout (one result is enough) or not (different code, same cores).
- **Records history:** CPU-hours per agent session (or app) and peak load per hour, one 0600 file per day kept for `history.retention_days`. The menu shows today's top three; `swarmwatch history` shows a day.
- **Proposes, and acts only on your click:**
  - test runs and heavy-run slots held longer than 20 minutes or judged stuck, noting when a run names no test files and so runs the whole suite;
  - a Docker VM that holds a lot of memory for quiet containers (stopping them also sets their restart policy to `no`);
  - worktrees whose work has landed: every commit in a base ref (cherry-picks count), no uncommitted or untracked files, no process inside, untouched for an hour, not detached. Removal re-checks all of this first, runs your configured command (git or Orca), and never uses `--force`;
  - package stores above 20 GB (prune), and low free disk;
  - Spotlight indexing that stays busy for 10 minutes: lists the development folders it indexes (by indexed package.json count) and opens Spotlight's Search Privacy settings, the only way macOS offers to exclude a folder without sudo;
  - an empty Docker VM (quit Docker Desktop). After 30 quiet minutes (no container, VM CPU under 15%, no docker client running) it is quit automatically, at most once per 6 hours, so a Docker something keeps relaunching is proposed instead of fought.
- **Explains.** When load or memory stays above the thresholds for `trigger_after_checks` checks, it runs your AI CLI (`claude -p` by default) on a compact, redacted summary. The AI answers with the bottleneck, which proposals to approve, and how to work differently. The AI never runs actions itself.
- **Keeps a journal** of every action in `~/Library/Application Support/swarmwatch/journal.jsonl`.

## For agents: ask before a heavy run

The menu bar app writes its latest view to a 0600 state file every check, so these answer from a file read (a fresh scan runs only when the app is not running):

```sh
swarmwatch should-run --lane heavy && pnpm test   # exit 0 = go, exit 3 = wait (reasons printed)
swarmwatch status --json                           # load, memory, slot use, findings
swarmwatch mcp                                     # MCP server (stdio) with machine_status and should_run
```

Register the MCP server with Claude Code: `claude mcp add swarmwatch -- swarmwatch mcp`. Everything returned is numbers and value-free summaries; no command-line values.

## Install

```sh
cargo install --git https://github.com/RenKoya1/swarmwatch
swarmwatch install-agent        # starts the menu bar app at login
launchctl bootstrap gui/$(id -u) ~/Library/LaunchAgents/io.github.renkoya1.swarmwatch.plist
```

Requires macOS and Rust 1.88+. Homebrew (from source, once the tap exists): `brew install --HEAD RenKoya1/tap/swarmwatch && brew services start swarmwatch`. `scripts/bundle-app.sh` builds a `swarmwatch.app` menu bar bundle; see [RELEASING.md](RELEASING.md) for signing and notarizing it.

## Command line

```sh
swarmwatch snapshot          # load, memory, top owners
swarmwatch check             # findings: AUTO / PROPOSE / INFO with ids
swarmwatch reap              # what the automatic tier would stop (dry run)
swarmwatch reap --apply      # stop it
swarmwatch apply <id>        # run one finding's action
swarmwatch diagnose          # ask the AI now
swarmwatch history           # today's CPU-hours by owner and peak load per hour
swarmwatch config            # write the settings file and print its path
```

## Settings

`swarmwatch config` writes `~/Library/Application Support/swarmwatch/config.toml` (or the file `$SWARMWATCH_CONFIG` names). Any key you leave out keeps its default, so a settings file can be as short as one line. `install-agent` copies your current `PATH` into the LaunchAgent, so the AI and docker CLIs you use in a terminal are found at login too. See [config.example.toml](config.example.toml) for every option, including:

- `never_touch`: substrings of command lines that are never stopped or proposed (your own long-running tools, a project folder);
- `classify.agent_names` / `classify.dev_tool_patterns`: teach it your agents and your dev tools;
- `classify.auto_kinds`: which kinds may be stopped without asking (remove one to only get a proposal);
- `thresholds.*`: when load and memory count as high on your machine;
- `heavy_slot.status_command`: a command that prints which processes hold heavy-run slots (`{"lanes": {"<lane>": {"holding": [{"pid", "command", "cwd", "granted_at"}]}}}`), so live work is never touched;
- `ai.command`, `ai.language`: any CLI that reads a prompt on stdin and prints an answer.

## Similar tools

[agent-monitor](https://github.com/aryamantepal/agent-monitor), [membot](https://github.com/jimmymcjimbob/membot), [leftovers](https://github.com/arpwal/leftovers) and [orphan-reaper](https://www.pkgstats.com/pkg:orphan-reaper) cover per-agent usage and leftover cleanup. swarmwatch adds heavy-run slot awareness, test-scope and Docker VM findings, and an AI diagnosis on sustained overload.

## License

MIT
