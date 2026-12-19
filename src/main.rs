mod bar;

use anyhow::{Result, bail};
use clap::{Parser, Subcommand};
use swarmwatch::actions::apply;
use swarmwatch::agentapi;
use swarmwatch::collect::Collector;
use swarmwatch::config::Config;
use swarmwatch::diagnose::diagnose;
use swarmwatch::groups::{top_by_cpu, top_by_memory};
use swarmwatch::model::{Snapshot, human_bytes};
use swarmwatch::rules::{Finding, Tier, evaluate};

#[derive(Parser)]
#[command(
    version,
    about = "See where a Mac running many AI agents spends its CPU and memory, and clean up what they leave behind"
)]
struct Cli {
    #[command(subcommand)]
    command: Option<Cmd>,
}

#[derive(Subcommand)]
enum Cmd {
    /// Menu bar app (default).
    Bar,
    /// Print load, memory and the largest owners.
    Snapshot {
        #[arg(long)]
        json: bool,
    },
    /// List findings: automatic, proposed and informational.
    Check {
        #[arg(long)]
        json: bool,
        /// Also scan worktrees, package stores and free disk (slow: git and du).
        #[arg(long)]
        disk: bool,
    },
    /// Stop leftovers in the automatic tier. Dry run unless --apply.
    Reap {
        #[arg(long)]
        apply: bool,
    },
    /// Run one finding's action by id (as `check` prints it).
    Apply { id: String },
    /// Ask the configured AI command for a diagnosis.
    Diagnose,
    /// Write the default config file if missing and print its path.
    Config,
    /// Install a LaunchAgent that starts the menu bar app at login.
    InstallAgent,
    /// For agents: load, memory, slot use and findings (from the menu bar app's state when fresh).
    Status {
        #[arg(long)]
        json: bool,
    },
    /// For agents: exit 0 to start a heavy run now, exit 3 to wait (reasons on stdout).
    ShouldRun {
        /// Heavy-run lane the run would take, e.g. heavy or quick.
        #[arg(long)]
        lane: Option<String>,
        #[arg(long)]
        json: bool,
        /// Directory the test run would start in (default: the current one).
        #[arg(long)]
        dir: Option<String>,
        /// Test files or directories the run would name, to check overlap with runs already going.
        #[arg(last = true)]
        targets: Vec<String>,
    },
    /// For agents: serve `machine_status` and `should_run` as an MCP server on stdio.
    Mcp,
    /// CPU-hours per owner and peak load per hour for a day (recorded by the menu bar app).
    History {
        /// Local date, YYYY-MM-DD (default: today).
        #[arg(long)]
        date: Option<String>,
        #[arg(long)]
        json: bool,
    },
}

fn main() -> Result<()> {
    // Exit quietly when stdout is closed early (`swarmwatch check | head`).
    unsafe {
        libc::signal(libc::SIGPIPE, libc::SIG_DFL);
    }
    let cli = Cli::parse();
    let cfg = Config::load()?;
    match cli.command.unwrap_or(Cmd::Bar) {
        Cmd::Bar => bar::run(cfg),
        Cmd::Status { json } => {
            let st = agentapi::current(&cfg);
            if json {
                println!("{}", serde_json::to_string_pretty(&st)?);
            } else {
                print!("{}", agentapi::render(&st));
            }
            Ok(())
        }
        Cmd::ShouldRun {
            lane,
            json,
            dir,
            targets,
        } => {
            let st = agentapi::current(&cfg);
            let dir = dir.or_else(|| std::env::current_dir().ok().map(|d| d.to_string_lossy().into_owned()));
            let run = dir.and_then(|d| agentapi::RunBrief::for_dir(&d, targets));
            let verdict = agentapi::should_run(&st, lane.as_deref(), run.as_ref(), &cfg);
            if json {
                println!("{}", serde_json::to_string(&verdict)?);
            } else if verdict.go {
                println!("go");
            } else {
                println!("wait: {}", verdict.reasons.join("; "));
            }
            std::process::exit(if verdict.go { 0 } else { 3 });
        }
        Cmd::Mcp => swarmwatch::mcp::serve(&cfg),
        Cmd::History { date, json } => {
            use swarmwatch::history;
            let date = date.unwrap_or_else(|| history::local_date_hour(swarmwatch::util::now_secs()).0);
            let summary = history::summarize(&date, &history::read_day(&date));
            if json {
                println!("{}", serde_json::to_string_pretty(&summary)?);
                return Ok(());
            }
            if summary.samples == 0 {
                println!("No history for {date}. The menu bar app records it while it runs.");
                return Ok(());
            }
            println!("{date} · {} samples", summary.samples);
            println!("peak load by hour  0h {} 23h", history::sparkline(&summary.peak_load));
            let max = summary.peak_load.iter().cloned().fold(0.0, f64::max);
            println!("highest peak       {max:.0}");
            println!("\nCPU-hours by owner");
            for (owner, hours) in summary.cpu_hours.iter().take(15) {
                println!("  {hours:>6.1}  {owner}");
            }
            Ok(())
        }
        Cmd::Snapshot { json } => {
            let s = Collector::new().snapshot(&cfg);
            if json {
                println!("{}", serde_json::to_string_pretty(&s)?);
            } else {
                print_snapshot(&s, &cfg);
            }
            Ok(())
        }
        Cmd::Check { json, disk } => {
            let mut s = Collector::new().snapshot(&cfg);
            if disk {
                s.disk = Some(swarmwatch::disk::scan(&s, &cfg));
            }
            let findings = evaluate(&s, &cfg);
            if json {
                println!("{}", serde_json::to_string_pretty(&findings)?);
            } else {
                print_snapshot(&s, &cfg);
                print_findings(&findings);
            }
            Ok(())
        }
        Cmd::Reap { apply: run } => {
            let mut collector = Collector::new();
            let s = collector.snapshot(&cfg);
            let auto: Vec<Finding> = evaluate(&s, &cfg)
                .into_iter()
                .filter(|f| f.tier == Tier::Auto)
                .collect();
            if auto.is_empty() {
                println!("Nothing to clean up.");
            }
            for f in &auto {
                if run {
                    let fresh = collector.snapshot(&cfg);
                    match apply(f, &fresh) {
                        Ok(msg) => println!("done  {} — {msg}", f.title),
                        Err(e) => println!("skip  {} — {e}", f.title),
                    }
                } else {
                    println!("would stop: {} — {}", f.title, f.detail);
                }
            }
            if !run && !auto.is_empty() {
                println!("\nDry run. Add --apply to stop them.");
            }
            Ok(())
        }
        Cmd::Apply { id } => {
            let mut s = Collector::new().snapshot(&cfg);
            if id.starts_with("worktree:") || id.starts_with("store:") {
                s.disk = Some(swarmwatch::disk::scan(&s, &cfg));
            }
            let Some(f) = evaluate(&s, &cfg).into_iter().find(|f| f.id == id) else {
                bail!("no current finding with id {id}");
            };
            println!("{}", apply(&f, &s)?);
            Ok(())
        }
        Cmd::Diagnose => {
            let s = Collector::new().snapshot(&cfg);
            let findings = evaluate(&s, &cfg);
            println!("{}", diagnose(&s, &findings, &cfg)?);
            Ok(())
        }
        Cmd::Config => {
            println!("{}", Config::write_default_if_missing()?.display());
            Ok(())
        }
        Cmd::InstallAgent => bar::install_launch_agent(),
    }
}

fn print_snapshot(s: &Snapshot, cfg: &Config) {
    println!(
        "load {:.1}/{:.1}/{:.1} on {} cores · memory {} used, {} available of {} · swap {}",
        s.load[0],
        s.load[1],
        s.load[2],
        s.cores,
        human_bytes(s.mem_used),
        human_bytes(s.mem_available),
        human_bytes(s.mem_total),
        human_bytes(s.swap_used)
    );
    println!("\nCPU by owner");
    for g in top_by_cpu(s, 8, &cfg.classify) {
        println!(
            "  {:>6.0}%  {:>6}  {}",
            g.cpu_percent,
            human_bytes(g.memory_bytes),
            g.label
        );
    }
    println!("\nMemory by owner");
    for g in top_by_memory(s, 8, &cfg.classify) {
        println!(
            "  {:>6}  {:>6.0}%  {}",
            human_bytes(g.memory_bytes),
            g.cpu_percent,
            g.label
        );
    }
}

fn print_findings(findings: &[Finding]) {
    println!();
    if findings.is_empty() {
        println!("No findings.");
    }
    for f in findings {
        let tier = match f.tier {
            Tier::Auto => "AUTO   ",
            Tier::Propose => "PROPOSE",
            Tier::Info => "INFO   ",
        };
        println!("{tier} {}\n        {}\n        id: {}", f.title, f.detail, f.id);
    }
}
