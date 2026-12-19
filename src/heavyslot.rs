//! Reads holders from an agent-heavy-slot style queue (`status --json`):
//! `{"lanes": {"<lane>": {"holding": [{"pid", "command", "cwd", "granted_at"}]}}}`.

use crate::config::HeavySlotConfig;
use crate::model::SlotHold;
use crate::util::run;
use anyhow::Result;
use serde_json::Value;
use std::time::Duration;

pub fn read(cfg: &HeavySlotConfig) -> Result<Vec<SlotHold>> {
    if cfg.status_command.is_empty() {
        return Ok(Vec::new());
    }
    let text = run(&cfg.status_command, None, Duration::from_secs(10))?;
    Ok(parse(&serde_json::from_str(&text)?))
}

pub fn parse(status: &Value) -> Vec<SlotHold> {
    let Some(lanes) = status.get("lanes").and_then(Value::as_object) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for (lane, body) in lanes {
        for h in body.get("holding").and_then(Value::as_array).into_iter().flatten() {
            let Some(pid) = h.get("pid").and_then(Value::as_u64) else {
                continue;
            };
            out.push(SlotHold {
                lane: lane.clone(),
                pid: pid as u32,
                command: h.get("command").and_then(Value::as_str).unwrap_or_default().to_string(),
                cwd: h.get("cwd").and_then(Value::as_str).unwrap_or_default().to_string(),
                granted_at: h.get("granted_at").and_then(Value::as_f64).unwrap_or(0.0),
            });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_holders_of_every_lane() {
        let status = serde_json::json!({
            "lanes": {
                "heavy": {"slots": 4, "holding": [{"pid": 10, "command": "pnpm exec vitest run", "cwd": "/w", "granted_at": 100.5}]},
                "quick": {"slots": 4, "holding": []}
            }
        });
        let holds = parse(&status);
        assert_eq!(holds.len(), 1);
        assert_eq!(holds[0].lane, "heavy");
        assert_eq!(holds[0].pid, 10);
        assert_eq!(holds[0].granted_at, 100.5);
    }
}
