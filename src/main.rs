mod bar;

use anyhow::{Result, bail};
use clap::{Parser, Subcommand};
use swarmwatch::actions::apply;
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
        Cmd::Snapshot { json } => {
            let s = Collector::new().snapshot(&cfg);
            if json {
                println!("{}", serde_json::to_string_pretty(&s)?);
            } else {
                print_snapshot(&s, &cfg);
            }
            Ok(())
        }
        Cmd::Check { json } => {
            let s = Collector::new().snapshot(&cfg);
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
            let s = Collector::new().snapshot(&cfg);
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
