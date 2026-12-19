//! A minimal MCP server over stdio (newline-delimited JSON-RPC 2.0) so agents
//! can ask before a heavy run. Read-only: it never changes anything.

use crate::agentapi::{current, should_run};
use crate::config::Config;
use serde_json::{Value, json};
use std::io::{BufRead, Write};

const FALLBACK_PROTOCOL: &str = "2025-06-18";

fn tools() -> Value {
    json!([
        {
            "name": "machine_status",
            "description": "Load, free memory, memory pressure, heavy-run slot use and current findings on this Mac. Read-only.",
            "inputSchema": {"type": "object", "properties": {}},
        },
        {
            "name": "should_run",
            "description": "Whether to start a heavy run (test suite, typecheck, build) now. Returns go=false with reasons when the machine is overloaded or the lane's slots are full; wait and ask again.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "lane": {"type": "string", "description": "Heavy-run lane the run would take, e.g. heavy or quick"},
                    "dir": {"type": "string", "description": "Absolute directory the test run would start in"},
                    "targets": {"type": "array", "items": {"type": "string"}, "description": "Test files or directories the run names; empty = whole suite"}
                },
            },
        }
    ])
}

pub fn handle(request: &Value, cfg: &Config) -> Option<Value> {
    let id = request.get("id").cloned()?;
    let method = request.get("method").and_then(Value::as_str).unwrap_or_default();
    let params = request.get("params").cloned().unwrap_or(Value::Null);
    let result = match method {
        "initialize" => json!({
            "protocolVersion": params.get("protocolVersion").and_then(Value::as_str).unwrap_or(FALLBACK_PROTOCOL),
            "capabilities": {"tools": {}},
            "serverInfo": {"name": "swarmwatch", "version": env!("CARGO_PKG_VERSION")},
        }),
        "ping" => json!({}),
        "tools/list" => json!({"tools": tools()}),
        "tools/call" => {
            let name = params.get("name").and_then(Value::as_str).unwrap_or_default();
            let args = params.get("arguments").cloned().unwrap_or(Value::Null);
            let st = current(cfg);
            let payload = match name {
                "machine_status" => serde_json::to_value(&st).unwrap_or(Value::Null),
                "should_run" => {
                    let lane = args.get("lane").and_then(Value::as_str);
                    let targets: Vec<String> = args
                        .get("targets")
                        .and_then(Value::as_array)
                        .into_iter()
                        .flatten()
                        .filter_map(|t| t.as_str().map(str::to_string))
                        .collect();
                    let run = args
                        .get("dir")
                        .and_then(Value::as_str)
                        .and_then(|d| crate::agentapi::RunBrief::for_dir(d, targets));
                    serde_json::to_value(should_run(&st, lane, run.as_ref(), cfg)).unwrap_or(Value::Null)
                }
                _ => {
                    return Some(
                        json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32602, "message": format!("unknown tool {name}")}}),
                    );
                }
            };
            json!({"content": [{"type": "text", "text": payload.to_string()}], "isError": false})
        }
        _ => {
            return Some(
                json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32601, "message": format!("unknown method {method}")}}),
            );
        }
    };
    Some(json!({"jsonrpc": "2.0", "id": id, "result": result}))
}

pub fn serve(cfg: &Config) -> anyhow::Result<()> {
    let stdin = std::io::stdin();
    let mut stdout = std::io::stdout();
    for line in stdin.lock().lines() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let reply = match serde_json::from_str::<Value>(&line) {
            Ok(request) => handle(&request, cfg),
            Err(e) => Some(json!({"jsonrpc": "2.0", "id": null, "error": {"code": -32700, "message": e.to_string()}})),
        };
        if let Some(reply) = reply {
            writeln!(stdout, "{reply}")?;
            stdout.flush()?;
        }
    }
    Ok(())
}
