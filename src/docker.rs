use crate::classify::{Kind, classify};
use crate::config::ClassifyConfig;
use crate::model::{Container, DockerState, Proc};
use crate::util::run;
use serde_json::Value;
use std::collections::HashMap;
use std::time::Duration;

fn docker(args: &[&str]) -> Option<String> {
    let mut argv = vec!["docker".to_string()];
    argv.extend(args.iter().map(|s| s.to_string()));
    run(&argv, None, Duration::from_secs(15)).ok()
}

/// Docker state when a Linux VM is running; `None` when no VM process exists.
pub fn read(processes: &[Proc], c: &ClassifyConfig) -> Option<DockerState> {
    let vm = processes
        .iter()
        .filter(|p| classify(p, c) == Kind::VirtualMachine)
        .max_by_key(|p| p.memory_bytes())?;
    let mut state = DockerState {
        vm_pid: Some(vm.pid),
        vm_bytes: vm.memory_bytes(),
        containers: Vec::new(),
        containers_known: false,
    };
    let Some(ps) = docker(&["ps", "--format", "{{json .}}"]) else {
        return Some(state);
    };
    state.containers_known = true;
    let ids: Vec<(String, String)> = ps
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .filter_map(|v| {
            Some((
                v.get("ID")?.as_str()?.to_string(),
                v.get("Names")?.as_str()?.to_string(),
            ))
        })
        .collect();
    if ids.is_empty() {
        return Some(state);
    }
    let stats: HashMap<String, (u64, f32)> = docker(&["stats", "--no-stream", "--format", "{{json .}}"])
        .unwrap_or_default()
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .filter_map(|v| {
            let name = v.get("Name")?.as_str()?.to_string();
            let mem = v
                .get("MemUsage")?
                .as_str()?
                .split('/')
                .next()
                .map(parse_size)
                .unwrap_or(0);
            let cpu = v.get("CPUPerc")?.as_str()?.trim_end_matches('%').parse().unwrap_or(0.0);
            Some((name, (mem, cpu)))
        })
        .collect();
    let mut inspect_args = vec![
        "inspect",
        "--format",
        "{{.Name}}\t{{.HostConfig.RestartPolicy.Name}}\t{{index .Config.Labels \"com.docker.compose.project\"}}",
    ];
    inspect_args.extend(ids.iter().map(|(id, _)| id.as_str()));
    let meta: HashMap<String, (String, Option<String>)> = docker(&inspect_args)
        .unwrap_or_default()
        .lines()
        .filter_map(|l| {
            let mut f = l.split('\t');
            let name = f.next()?.trim_start_matches('/').to_string();
            let policy = f.next().unwrap_or_default().to_string();
            let project = f
                .next()
                .filter(|s| !s.is_empty() && *s != "<no value>")
                .map(str::to_string);
            Some((name, (policy, project)))
        })
        .collect();
    for (_, name) in ids {
        let (mem_bytes, cpu_percent) = stats.get(&name).copied().unwrap_or((0, 0.0));
        let (restart_policy, project) = meta.get(&name).cloned().unwrap_or_default();
        state.containers.push(Container {
            name,
            project,
            mem_bytes,
            cpu_percent,
            restart_policy,
        });
    }
    Some(state)
}

/// "2.142GiB", "460MiB", "512kB" → bytes.
pub fn parse_size(text: &str) -> u64 {
    let t = text.trim();
    let split = t.find(|c: char| c.is_ascii_alphabetic()).unwrap_or(t.len());
    let (num, unit) = t.split_at(split);
    let value: f64 = num.trim().parse().unwrap_or(0.0);
    let mult = match unit.trim() {
        "KiB" => 1024.0,
        "MiB" => 1024.0 * 1024.0,
        "GiB" => 1024.0 * 1024.0 * 1024.0,
        "TiB" => 1024.0_f64.powi(4),
        "kB" | "KB" => 1e3,
        "MB" => 1e6,
        "GB" => 1e9,
        _ => 1.0,
    };
    (value * mult) as u64
}

pub fn stop_containers(names: &[String]) -> anyhow::Result<()> {
    let mut update = vec!["docker".to_string(), "update".into(), "--restart=no".into()];
    update.extend(names.iter().cloned());
    run(&update, None, Duration::from_secs(60))?;
    let mut stop = vec!["docker".to_string(), "stop".into(), "-t".into(), "20".into()];
    stop.extend(names.iter().cloned());
    run(&stop, None, Duration::from_secs(300))?;
    Ok(())
}

pub fn quit_desktop() -> anyhow::Result<()> {
    run(
        &["osascript".into(), "-e".into(), "quit app \"Docker Desktop\"".into()],
        None,
        Duration::from_secs(60),
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::parse_size;

    #[test]
    fn parses_docker_sizes() {
        assert_eq!(parse_size("2GiB"), 2 * 1024 * 1024 * 1024);
        assert_eq!(parse_size("460MiB "), 460 * 1024 * 1024);
        assert_eq!(parse_size("1.5kB"), 1500);
    }
}
