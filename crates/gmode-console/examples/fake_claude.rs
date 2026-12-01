//! A stand-in for `claude` in gmode's integration tests (`GMODE_CLAUDE_BIN`): it reads stream-json on stdin and
//! prints canned stream-json on stdout, the prompt's text choosing the scenario (`prompt` echoes the system prompt
//! gmode appended). Like Claude Code, its results'
//! `total_cost_usd` is cumulative for the process, from 0.

use serde_json::{Value, json};
use std::io::{BufRead, Write};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let arg = |name: &str| {
        args.iter()
            .position(|a| a == name)
            .and_then(|i| args.get(i + 1))
            .cloned()
    };
    let model = arg("--model").unwrap_or_default();
    let mode = arg("--permission-mode").unwrap_or_default();
    let system_prompt = arg("--append-system-prompt").unwrap_or_default();
    let resume = arg("--resume");
    if resume.as_deref() == Some("bogus") {
        eprintln!("No conversation found with session ID: bogus");
        std::process::exit(1);
    }
    let session = resume.clone().unwrap_or_else(|| "fake-session-1".into());
    let cwd = std::env::current_dir().unwrap();
    let leaked: Vec<String> = std::env::vars()
        .map(|(k, _)| k)
        .filter(|k| k == "CLAUDECODE" || k.starts_with("CLAUDE_CODE_") || k == "ANTHROPIC_MODEL")
        .collect();
    let path_first = std::env::var("PATH")
        .unwrap_or_default()
        .split(':')
        .next()
        .unwrap_or_default()
        .to_string();
    let gmode_on_path = std::path::Path::new(&path_first).join("gmode").is_file();
    let addr = std::env::var("GMODE_ADDR").unwrap_or_default();

    let stdin = std::io::stdin();
    let mut lines = stdin.lock().lines().map_while(Result::ok);
    let mut out = std::io::stdout();
    let mut send = |v: Value| {
        writeln!(out, "{v}").unwrap();
        out.flush().unwrap();
    };
    let mut read =
        || -> Value { serde_json::from_str(&lines.next().expect("stdin closed")).unwrap() };

    let first = read();
    if first["type"] != "control_request" || first["request"]["subtype"] != "initialize" {
        eprintln!("fake claude: expected initialize first, got {first}");
        std::process::exit(2);
    }
    send(
        json!({"type": "control_response", "response": {"subtype": "success", "request_id": first["request_id"], "response": {}}}),
    );

    let mut inited = false;
    let mut total = 0.0;
    let mut result = |cost: f64| {
        total += cost;
        json!({"type": "result", "subtype": "success", "is_error": false, "result": "ok", "total_cost_usd": total, "session_id": session})
    };
    let text = |t: String| json!({"type": "assistant", "message": {"role": "assistant", "content": [{"type": "text", "text": t}]}});
    loop {
        let msg = read();
        if msg["request"]["subtype"] == "get_context_usage" {
            send(
                json!({"type": "control_response", "response": {"subtype": "success", "request_id": msg["request_id"],
                    "response": {"totalTokens": 4200, "maxTokens": 200000, "model": "claude-haiku-4-5-20251001"}}}),
            );
        }
        if msg["type"] != "user" {
            continue;
        }
        if !inited {
            send(
                json!({"type": "system", "subtype": "init", "session_id": session, "model": model}),
            );
            inited = true;
        }
        let blocks = msg["message"]["content"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        let prompt = blocks
            .iter()
            .find(|b| b["type"] == "text")
            .and_then(|b| b["text"].as_str())
            .unwrap_or_default()
            .to_string();
        let images: Vec<&Value> = blocks.iter().filter(|b| b["type"] == "image").collect();
        match prompt.as_str() {
            "hello" => {
                let media = images
                    .first()
                    .map(|i| i["source"]["media_type"].as_str().unwrap_or_default())
                    .unwrap_or("none");
                let data = images
                    .first()
                    .map(|i| i["source"]["data"].as_str().unwrap_or_default())
                    .unwrap_or("none");
                send(text(format!(
                    "echo: hello images={} media={media} data={data} model={model} resume={} leaked={leaked:?} gmode_on_path={gmode_on_path} addr_set={}",
                    images.len(),
                    resume.as_deref().unwrap_or("none"),
                    !addr.is_empty(),
                )));
                send(
                    json!({"type": "assistant", "message": {"role": "assistant", "content": [
                        {"type": "tool_use", "id": "t1", "name": "Edit", "input": {"file_path": cwd.join("crates/game/src/main.rs"), "old_string": "a", "new_string": "b"}},
                        {"type": "tool_use", "id": "t2", "name": "Bash", "input": {"command": "gmode restart"}},
                    ]}}),
                );
                send(result(0.0123));
            }
            "perm" => {
                let input = json!({"command": "rm -rf /tmp/nothing-here"});
                send(
                    json!({"type": "control_request", "request_id": "perm-1", "request": {"subtype": "can_use_tool", "tool_name": "Bash", "input": input, "permission_suggestions": []}}),
                );
                let reply = read();
                let r = &reply["response"];
                send(text(format!(
                    "permission: {} {} id={} kept={}",
                    reply["type"].as_str().unwrap_or_default(),
                    r["response"]["behavior"].as_str().unwrap_or_default(),
                    r["request_id"].as_str().unwrap_or_default(),
                    r["response"]["updatedInput"] == input,
                )));
                send(result(0.01));
            }
            "hook" => {
                send(
                    json!({"type": "control_request", "request_id": "hook-1", "request": {"subtype": "hook_callback", "callback_id": "c"}}),
                );
                let reply = read();
                let r = &reply["response"];
                send(text(format!(
                    "hook reply: {} {} {}",
                    r["subtype"].as_str().unwrap_or_default(),
                    r["request_id"].as_str().unwrap_or_default(),
                    r["error"].as_str().unwrap_or_default(),
                )));
                send(result(0.01));
            }
            "slow" => {
                send(text("working".into()));
                loop {
                    let m = read();
                    if m["type"] == "control_request" && m["request"]["subtype"] == "interrupt" {
                        send(
                            json!({"type": "control_response", "response": {"subtype": "success", "request_id": m["request_id"]}}),
                        );
                        break;
                    }
                }
                send(
                    json!({"type": "result", "subtype": "error_during_execution", "is_error": true}),
                );
            }
            "spend" => {
                // one message printed once per content block, as Claude Code does, then the quota and the result
                let usage = json!({"input_tokens": 1000, "output_tokens": 10, "cache_read_input_tokens": 0});
                for block in [
                    json!({"type": "text", "text": "spending"}),
                    json!({"type": "tool_use", "id": "t9", "name": "Bash", "input": {"command": "bd ready"}}),
                ] {
                    send(
                        json!({"type": "assistant", "message": {"id": "msg_spend", "model": "claude-haiku-4-5-20251001", "role": "assistant", "content": [block], "usage": usage}}),
                    );
                }
                send(
                    json!({"type": "rate_limit_event", "rate_limit_info": {"status": "allowed", "resetsAt": 1793877000, "unifiedWindows": {
                    "five_hour": {"utilization": 0.2, "resetsAt": 1793877000, "status": "allowed"},
                    "seven_day": {"utilization": 0.41, "resetsAt": 1794466800, "status": "allowed"}}}, "uuid": "u", "session_id": session}),
                );
                send(result(0.25));
            }
            "prompt" => {
                send(text(format!("mode={mode}\n{system_prompt}")));
                send(result(0.0));
            }
            "upgrade" => {
                // what Claude does after changing the supervisor: run `gmode upgrade` (gmode's own, first on PATH)
                // and end the turn
                let said = match std::process::Command::new("gmode").arg("upgrade").output() {
                    Ok(o) => format!(
                        "ok={} {}{}",
                        o.status.success(),
                        String::from_utf8_lossy(&o.stdout).trim(),
                        String::from_utf8_lossy(&o.stderr).trim()
                    ),
                    Err(e) => format!("can't run gmode: {e}"),
                };
                send(text(format!("upgrade said: {said}")));
                send(result(0.0));
            }
            "crash" => {
                eprintln!("fake claude: crashing on purpose");
                std::process::exit(3);
            }
            other => {
                send(text(format!("echo: {other}")));
                send(result(0.0));
            }
        }
    }
}
