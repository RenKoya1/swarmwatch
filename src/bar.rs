use anyhow::{Context, Result};
use std::collections::{HashMap, HashSet};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::time::{Duration, Instant};
use swarmwatch::actions::{apply, journal_path};
use swarmwatch::collect::Collector;
use swarmwatch::config::{Config, config_path};
use swarmwatch::diagnose::{diagnose, diagnosis_path};
use swarmwatch::disk::{self, DiskState};
use swarmwatch::groups::{Group, top_by_cpu, top_by_memory};
use swarmwatch::history;
use swarmwatch::model::{Snapshot, human_bytes};
use swarmwatch::rules::Action;
use swarmwatch::rules::{
    Finding, Observed, Tier, docker_is_quiet, evaluate_observed, is_anomalous, spotlight_cpu, watched_roots,
};
use swarmwatch::tracker::Tracker;
use swarmwatch::util::{now_secs, run as run_command};
use tao::event::{Event, StartCause};
use tao::event_loop::{ControlFlow, EventLoopBuilder};
use tray_icon::menu::{Menu, MenuEvent, MenuId, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, TrayIcon, TrayIconBuilder};

/// What the worker thread reports to the menu.
struct View {
    title: String,
    summary: String,
    cpu: Vec<Group>,
    memory: Vec<Group>,
    findings: Vec<Finding>,
    cleaned: Vec<String>,
    diagnosis: Option<String>,
    paused: bool,
    /// Today's busiest owners by CPU-hours.
    today: Vec<(String, f64)>,
}

enum UiEvent {
    View(Box<View>),
    Menu(MenuEvent),
}

enum Request {
    Refresh,
    Apply(String),
    Diagnose,
    TogglePause,
}

#[derive(Clone)]
enum Click {
    Apply(String),
    Diagnose,
    OpenDiagnosis,
    OpenJournal,
    OpenConfig,
    Refresh,
    TogglePause,
    Quit,
}

pub fn run(cfg: Config) -> Result<()> {
    let mut event_loop = EventLoopBuilder::<UiEvent>::with_user_event().build();
    #[cfg(target_os = "macos")]
    {
        use tao::platform::macos::{ActivationPolicy, EventLoopExtMacOS};
        event_loop.set_activation_policy(ActivationPolicy::Accessory);
    }
    let proxy = event_loop.create_proxy();
    let menu_proxy = proxy.clone();
    MenuEvent::set_event_handler(Some(move |e| {
        let _ = menu_proxy.send_event(UiEvent::Menu(e));
    }));
    let (tx, rx) = channel::<Request>();
    std::thread::spawn(move || {
        worker(cfg, rx, move |v| {
            let _ = proxy.send_event(UiEvent::View(Box::new(v)));
        })
    });

    let mut tray: Option<TrayIcon> = None;
    let mut clicks: HashMap<MenuId, Click> = HashMap::new();
    // Every menu or title update makes the system's MenuBarAgent re-render; skip unchanged ones.
    let mut shown_title = String::new();
    let mut shown_menu = String::new();
    event_loop.run(move |event, _, control_flow| {
        *control_flow = ControlFlow::Wait;
        match event {
            Event::NewEvents(StartCause::Init) => {
                let menu = Menu::new();
                let _ = menu.append(&MenuItem::new("Collecting…", false, None));
                tray = TrayIconBuilder::new()
                    .with_menu(Box::new(menu))
                    .with_icon(icon())
                    .with_icon_as_template(true)
                    .with_title("…")
                    .with_tooltip("swarmwatch")
                    .build()
                    .ok();
            }
            Event::UserEvent(UiEvent::View(view)) => {
                if let Some(t) = &tray {
                    let fingerprint = menu_text(&view);
                    if fingerprint != shown_menu {
                        let (menu, map) = build_menu(&view);
                        clicks = map;
                        t.set_menu(Some(Box::new(menu)));
                        shown_menu = fingerprint;
                    }
                    if view.title != shown_title {
                        t.set_title(Some(view.title.as_str()));
                        shown_title = view.title.clone();
                    }
                }
            }
            Event::UserEvent(UiEvent::Menu(e)) => match clicks.get(&e.id).cloned() {
                Some(Click::Apply(id)) => send(&tx, Request::Apply(id)),
                Some(Click::Diagnose) => send(&tx, Request::Diagnose),
                Some(Click::Refresh) => send(&tx, Request::Refresh),
                Some(Click::TogglePause) => send(&tx, Request::TogglePause),
                Some(Click::OpenDiagnosis) => open(&diagnosis_path()),
                Some(Click::OpenJournal) => open(&journal_path()),
                Some(Click::OpenConfig) => {
                    if Config::write_default_if_missing().is_ok() {
                        open(&config_path());
                    }
                }
                Some(Click::Quit) => *control_flow = ControlFlow::Exit,
                None => {}
            },
            _ => {}
        }
    });
}

fn send(tx: &Sender<Request>, r: Request) {
    let _ = tx.send(r);
}

fn open(path: &std::path::Path) {
    let _ = std::process::Command::new("open").arg(path).spawn();
}

fn notify(text: &str) {
    let escaped = text.replace('\\', "\\\\").replace('"', "\\\"");
    let script = format!("display notification \"{escaped}\" with title \"swarmwatch\"");
    let _ = run_command(
        &["osascript".into(), "-e".into(), script],
        None,
        Duration::from_secs(10),
    );
}

fn worker(cfg: Config, rx: Receiver<Request>, publish: impl Fn(View)) {
    let notify = |text: &str| {
        if cfg.menu.notifications {
            notify(text);
        }
    };
    let mut collector = Collector::new();
    let mut attempted: HashSet<String> = HashSet::new();
    let mut announced: HashSet<String> = HashSet::new();
    let mut cleaned: Vec<String> = Vec::new();
    let mut anomalous_checks = 0u32;
    let mut last_diagnosis_at: Option<Instant> = None;
    let mut diagnosis: Option<String> = None;
    let mut paused = false;
    let (diag_tx, diag_rx) = channel::<Result<String>>();
    let mut diagnosing = false;
    let mut tracker = Tracker::default();
    let mut today = TodayUsage::load(now_secs());
    let mut last_tick: Option<u64> = None;
    let mut last_docker_quit: Option<u64> = None;
    let (disk_tx, disk_rx) = channel::<DiskState>();
    let mut disk_state: Option<DiskState> = None;
    let mut disk_scanning = false;
    let mut last_disk_scan: Option<Instant> = None;
    loop {
        let mut s = collector.snapshot(&cfg);
        if let Ok(d) = disk_rx.try_recv() {
            disk_state = Some(d);
            disk_scanning = false;
        }
        let scan_due = last_disk_scan.is_none_or(|t| t.elapsed() >= Duration::from_secs(cfg.disk.scan_interval_secs));
        if scan_due && !disk_scanning {
            disk_scanning = true;
            last_disk_scan = Some(Instant::now());
            let (s2, c2, tx) = (s.clone(), cfg.clone(), disk_tx.clone());
            std::thread::spawn(move || {
                let _ = tx.send(disk::scan(&s2, &c2));
            });
        }
        s.disk = disk_state.clone();
        tracker.update(&s, &watched_roots(&s, &cfg));
        tracker.docker_quiet_since = if docker_is_quiet(&s, &cfg) {
            tracker.docker_quiet_since.or(Some(s.taken_at))
        } else {
            None
        };
        tracker.spotlight_busy_since = if spotlight_cpu(&s) >= cfg.spotlight.busy_cpu_percent {
            tracker.spotlight_busy_since.or(Some(s.taken_at))
        } else {
            None
        };
        let findings = evaluate_observed(&s, &cfg, &observed(&tracker, &s, &cfg, last_docker_quit));
        if cfg.history.enabled {
            let dt = last_tick.map_or(cfg.interval_secs, |t| {
                s.taken_at.saturating_sub(t).min(2 * cfg.interval_secs)
            });
            let record = history::record(&s, &cfg, dt);
            let _ = history::append(&record);
            today.add(&record);
            if last_tick.is_none() {
                history::prune(cfg.history.retention_days, s.taken_at);
            }
        }
        last_tick = Some(s.taken_at);
        let _ = swarmwatch::agentapi::write_state(&swarmwatch::agentapi::status_from(&s, &findings, &cfg));
        for f in findings.iter().filter(|f| f.id.starts_with("dup:")) {
            if announced.insert(f.id.clone()) {
                notify(&f.title);
            }
        }

        if cfg.auto_apply && !paused {
            let mut freed = 0u64;
            let mut count = 0usize;
            let due: Vec<&Finding> = findings
                .iter()
                .filter(|f| f.tier == Tier::Auto && !attempted.contains(&f.id))
                .collect();
            for f in due {
                attempted.insert(f.id.clone());
                if apply(f, &s).is_ok() {
                    if f.id.starts_with("docker:idle-vm") {
                        last_docker_quit = Some(s.taken_at);
                    }
                    freed += f.reclaim_bytes;
                    count += 1;
                    cleaned.insert(0, f.title.clone());
                }
            }
            cleaned.truncate(8);
            if count > 0 {
                notify(&format!(
                    "Stopped {count} leftover process tree(s), {} freed",
                    human_bytes(freed)
                ));
            }
        }

        if let Ok(result) = diag_rx.try_recv() {
            diagnosing = false;
            match result {
                Ok(text) => {
                    let first = text.lines().find(|l| !l.trim().is_empty()).unwrap_or("").to_string();
                    notify(&format!("AI diagnosis: {first}"));
                    diagnosis = Some(first);
                }
                Err(e) => diagnosis = Some(format!("AI diagnosis failed: {e}")),
            }
        }
        anomalous_checks = if is_anomalous(&s, &cfg) {
            anomalous_checks + 1
        } else {
            0
        };
        let cooled = last_diagnosis_at.is_none_or(|t| t.elapsed() >= Duration::from_secs(cfg.ai.cooldown_secs));
        let want_auto = cfg.ai.enabled && anomalous_checks >= cfg.ai.trigger_after_checks && cooled;

        let mut v = view(&s, &findings, &cleaned, diagnosis.clone(), paused, diagnosing, &cfg);
        v.today = today.top(3);
        publish(v);

        let mut start_diagnosis = want_auto && !diagnosing;
        match rx.recv_timeout(Duration::from_secs(cfg.interval_secs)) {
            Ok(Request::Refresh) | Err(RecvTimeoutError::Timeout) => {}
            Ok(Request::TogglePause) => paused = !paused,
            Ok(Request::Diagnose) => start_diagnosis = !diagnosing,
            Ok(Request::Apply(id)) => {
                let mut fresh = collector.snapshot(&cfg);
                fresh.disk = disk_state.clone();
                let obs = observed(&tracker, &fresh, &cfg, last_docker_quit);
                match evaluate_observed(&fresh, &cfg, &obs).into_iter().find(|f| f.id == id) {
                    Some(f) => {
                        if let (Some(d), Some(Action::RemoveWorktree { path, .. })) = (disk_state.as_mut(), &f.action) {
                            d.worktrees.retain(|w| &w.path != path);
                        }
                        // Removing a worktree or pruning a store can take minutes: keep the menu live.
                        let notifications = cfg.menu.notifications;
                        std::thread::spawn(move || {
                            let text = match apply(&f, &fresh) {
                                Ok(msg) => format!("{} — {msg}", f.title),
                                Err(e) => format!("Could not apply: {e}"),
                            };
                            if notifications {
                                crate::bar::notify(&text);
                            }
                        });
                    }
                    None => notify("That finding no longer applies."),
                }
            }
            Err(RecvTimeoutError::Disconnected) => return,
        }
        if start_diagnosis {
            diagnosing = true;
            last_diagnosis_at = Some(Instant::now());
            anomalous_checks = 0;
            let (s2, f2, c2, tx2) = (s.clone(), findings.clone(), cfg.clone(), diag_tx.clone());
            std::thread::spawn(move || {
                let _ = tx2.send(diagnose(&s2, &f2, &c2));
            });
        }
    }
}

fn observed(tracker: &Tracker, s: &Snapshot, cfg: &Config, last_docker_quit: Option<u64>) -> Observed {
    Observed {
        activity: tracker.activities(s.taken_at, cfg.stuck_secs),
        docker_quiet_secs: tracker.docker_quiet_since.map(|t| s.taken_at.saturating_sub(t)),
        spotlight_busy_secs: tracker.spotlight_busy_since.map(|t| s.taken_at.saturating_sub(t)),
        docker_auto_quit_allowed: last_docker_quit
            .is_none_or(|t| s.taken_at.saturating_sub(t) >= cfg.docker.auto_quit_cooldown_secs),
    }
}

/// CPU-hours per owner for the current local day, kept in memory between checks.
struct TodayUsage {
    date: String,
    cpu_hours: HashMap<String, f64>,
}

impl TodayUsage {
    fn load(now: u64) -> TodayUsage {
        let date = history::local_date_hour(now).0;
        let summary = history::summarize(&date, &history::read_day(&date));
        TodayUsage {
            date,
            cpu_hours: summary.cpu_hours.into_iter().collect(),
        }
    }

    fn add(&mut self, r: &history::Record) {
        let date = history::local_date_hour(r.t).0;
        if date != self.date {
            self.date = date;
            self.cpu_hours.clear();
        }
        for (owner, pct, _) in &r.owners {
            *self.cpu_hours.entry(owner.clone()).or_default() += *pct as f64 / 100.0 * r.dt as f64 / 3600.0;
        }
    }

    fn top(&self, n: usize) -> Vec<(String, f64)> {
        let mut v: Vec<(String, f64)> = self.cpu_hours.iter().map(|(k, h)| (k.clone(), *h)).collect();
        v.sort_by(|a, b| b.1.total_cmp(&a.1));
        v.truncate(n);
        v
    }
}

/// What the menu would show, with numbers rounded so small swings do not count as a change.
fn menu_text(v: &View) -> String {
    let gib = |b: u64| (b as f64 / (1u64 << 30) as f64).round() as u64;
    let mut out = format!("{}|{}|{:?}|", v.paused, v.cleaned.join(";"), v.diagnosis);
    for g in v.cpu.iter().chain(v.memory.iter()) {
        out.push_str(&format!(
            "{}:{}:{};",
            g.label,
            (g.cpu_percent / 25.0).round(),
            gib(g.memory_bytes)
        ));
    }
    for f in &v.findings {
        out.push_str(&format!("{}:{:?}:{}:{};", f.id, f.tier, f.title, gib(f.reclaim_bytes)));
    }
    out.push_str(&v.summary);
    for (owner, h) in &v.today {
        out.push_str(&format!("{owner}:{h:.1};"));
    }
    out
}

fn view(
    s: &Snapshot,
    findings: &[Finding],
    cleaned: &[String],
    diagnosis: Option<String>,
    paused: bool,
    diagnosing: bool,
    cfg: &Config,
) -> View {
    let proposals = findings.iter().filter(|f| f.tier == Tier::Propose).count();
    let mark = if proposals > 0 { "●" } else { "" };
    View {
        title: format!("{mark}{:.0}/{} {}", s.load[0], s.cores, human_bytes(s.mem_available)),
        summary: format!(
            "Load {:.0} on {} cores · {} free of {} · swap {}",
            s.load[0],
            s.cores,
            human_bytes(s.mem_available),
            human_bytes(s.mem_total),
            human_bytes(s.swap_used)
        ),
        cpu: top_by_cpu(s, cfg.menu.top_owners, &cfg.classify),
        memory: top_by_memory(s, cfg.menu.top_owners, &cfg.classify),
        findings: findings.to_vec(),
        cleaned: cleaned.to_vec(),
        diagnosis: if diagnosing {
            Some("AI diagnosis running…".into())
        } else {
            diagnosis
        },
        paused,
        today: Vec::new(),
    }
}

fn build_menu(v: &View) -> (Menu, HashMap<MenuId, Click>) {
    let menu = Menu::new();
    let mut map = HashMap::new();
    let text = |t: &str| MenuItem::new(t, false, None);
    let mut clickable = |menu: &Menu, label: &str, click: Click| {
        let item = MenuItem::new(label, true, None);
        map.insert(item.id().clone(), click);
        let _ = menu.append(&item);
    };
    let sep = || PredefinedMenuItem::separator();

    let _ = menu.append(&text(&v.summary));
    let _ = menu.append(&sep());
    let _ = menu.append(&text("CPU by owner"));
    for g in &v.cpu {
        let _ = menu.append(&text(&format!("    {:>4.0}%   {}", g.cpu_percent, trim(&g.label, 60))));
    }
    if !v.today.is_empty() {
        let line: Vec<String> = v
            .today
            .iter()
            .map(|(owner, h)| format!("{} {:.1}h", trim(owner, 28), h))
            .collect();
        let _ = menu.append(&text(&format!("Today (CPU-hours): {}", line.join(" · "))));
    }
    let _ = menu.append(&text("Memory by owner"));
    for g in &v.memory {
        let _ = menu.append(&text(&format!(
            "    {:>6}   {}",
            human_bytes(g.memory_bytes),
            trim(&g.label, 60)
        )));
    }

    let proposals: Vec<&Finding> = v.findings.iter().filter(|f| f.tier == Tier::Propose).collect();
    let infos: Vec<&Finding> = v.findings.iter().filter(|f| f.tier == Tier::Info).collect();
    let _ = menu.append(&sep());
    if proposals.is_empty() && infos.is_empty() {
        let _ = menu.append(&text("Nothing needs attention"));
    }
    for f in proposals {
        clickable(
            &menu,
            &format!("Fix: {}", trim(&f.title, 70)),
            Click::Apply(f.id.clone()),
        );
        let _ = menu.append(&text(&format!("    {}", trim(&f.detail, 90))));
    }
    for f in infos {
        let _ = menu.append(&text(&trim(&f.title, 80)));
        let _ = menu.append(&text(&format!("    {}", trim(&f.detail, 90))));
    }
    if !v.cleaned.is_empty() {
        let _ = menu.append(&sep());
        let _ = menu.append(&text("Cleaned up automatically"));
        for c in &v.cleaned {
            let _ = menu.append(&text(&format!("    {}", trim(c, 80))));
        }
    }

    let _ = menu.append(&sep());
    if let Some(d) = &v.diagnosis {
        clickable(&menu, &format!("AI: {}", trim(d, 80)), Click::OpenDiagnosis);
    }
    clickable(&menu, "Run AI diagnosis now", Click::Diagnose);
    clickable(&menu, "Refresh now", Click::Refresh);
    clickable(
        &menu,
        if v.paused {
            "Resume automatic cleanup"
        } else {
            "Pause automatic cleanup"
        },
        Click::TogglePause,
    );
    clickable(&menu, "Open journal", Click::OpenJournal);
    clickable(&menu, "Open settings", Click::OpenConfig);
    let _ = menu.append(&sep());
    clickable(&menu, "Quit swarmwatch", Click::Quit);
    (menu, map)
}

fn trim(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        format!("{}…", s.chars().take(max).collect::<String>())
    }
}

/// An 18 px ring, drawn as a template image so macOS tints it for the menu bar.
fn icon() -> Icon {
    const N: u32 = 18;
    let mut rgba = Vec::with_capacity((N * N * 4) as usize);
    let c = (N as f32 - 1.0) / 2.0;
    for y in 0..N {
        for x in 0..N {
            let d = ((x as f32 - c).powi(2) + (y as f32 - c).powi(2)).sqrt();
            let a = if (5.0..=8.0).contains(&d) || d <= 2.0 { 255 } else { 0 };
            rgba.extend_from_slice(&[0, 0, 0, a]);
        }
    }
    Icon::from_rgba(rgba, N, N).expect("valid icon")
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

pub fn install_launch_agent() -> Result<()> {
    let exe = std::env::current_exe()?;
    let home = dirs::home_dir().context("no home directory")?;
    let label = "io.github.renkoya1.swarmwatch";
    let plist = home.join("Library/LaunchAgents").join(format!("{label}.plist"));
    let log = swarmwatch::config::data_dir().join("swarmwatch.log");
    std::fs::create_dir_all(swarmwatch::config::data_dir())?;
    std::fs::create_dir_all(plist.parent().context("plist dir")?)?;
    let body = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key><string>{label}</string>
  <key>ProgramArguments</key><array><string>{exe}</string><string>bar</string></array>
  <key>RunAtLoad</key><true/>
  <key>KeepAlive</key><dict><key>SuccessfulExit</key><false/></dict>
  <key>ProcessType</key><string>Interactive</string>
  <key>EnvironmentVariables</key><dict><key>PATH</key><string>{path}</string></dict>
  <key>StandardOutPath</key><string>{log}</string>
  <key>StandardErrorPath</key><string>{log}</string>
</dict>
</plist>
"#,
        exe = exe.display(),
        log = log.display(),
        // launchd starts jobs with a minimal PATH; keep the one the AI and docker CLIs were found on.
        path = xml_escape(&std::env::var("PATH").unwrap_or_default()),
    );
    std::fs::write(&plist, body)?;
    println!("Wrote {}", plist.display());
    println!(
        "Start it now with:\n  launchctl bootstrap gui/$(id -u) {}",
        plist.display()
    );
    Ok(())
}
