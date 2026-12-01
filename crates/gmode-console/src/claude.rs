//! The `claude` process over stream-json: the command line, the lines gmode writes on its stdin, and what each
//! line it prints on stdout means for the console ([`map`]). The same protocol the Agent SDK speaks to Claude Code;
//! it isn't a documented stable API.

use crate::{spend, usage};
use base64::Engine;
use gmode_protocol::Entry;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use tokio::process::Command;

/// What a `claude` gmode starts is given.
pub struct Launch<'a> {
    pub bin: &'a str,
    pub model: &'a str,
    pub mode: &'a str,
    /// Appended to Claude Code's system prompt.
    pub prompt: &'a str,
    /// The session to go on with.
    pub resume: Option<&'a str>,
    /// The workspace root: claude's working directory.
    pub root: &'a Path,
    /// More directories Claude may edit without asking (`--add-dir`): crates the game builds from outside the root.
    pub add_dirs: &'a [PathBuf],
    /// Where gmode listens, for the `gmode` commands Claude runs.
    pub addr: &'a str,
}

impl Launch<'_> {
    /// The arguments after the binary.
    pub fn args(&self) -> Vec<String> {
        let mut args: Vec<String> = [
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
            "--verbose",
            "--permission-prompt-tool=stdio",
            "--model",
            self.model,
            "--permission-mode",
            self.mode,
            "--append-system-prompt",
            self.prompt,
        ]
        .map(String::from)
        .into();
        if !self.add_dirs.is_empty() {
            args.push("--add-dir".into());
            args.extend(self.add_dirs.iter().map(|d| d.display().to_string()));
        }
        args.extend(
            [
                "--allowedTools",
                "Bash(cargo:*)",
                "Bash(gmode:*)",
                "Bash(bd:*)",
                "--disallowedTools",
                "AskUserQuestion",
            ]
            .map(String::from),
        );
        if let Some(id) = self.resume {
            args.extend(["--resume".to_string(), id.to_string()]);
        }
        args
    }
}

/// The `claude` command line gmode runs in the workspace root, with `prompt` appended to Claude Code's system
/// prompt, resuming `resume` when there's a session to go on with.
pub fn command(launch: &Launch) -> Command {
    let (root, addr) = (launch.root, launch.addr);
    let mut cmd = Command::new(launch.bin);
    cmd.args(launch.args());
    // gmode may itself run inside a Claude Code session: don't let its settings leak into this one
    for (k, _) in std::env::vars() {
        if k == "CLAUDECODE" || k.starts_with("CLAUDE_CODE_") || k == "ANTHROPIC_MODEL" {
            cmd.env_remove(k);
        }
    }
    // so `gmode restart` finds this very binary
    if let Some(dir) = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf))
    {
        let path = std::env::var("PATH").unwrap_or_default();
        cmd.env("PATH", format!("{}:{path}", dir.display()));
    }
    cmd.env("GMODE_ADDR", addr)
        .current_dir(root)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0)
        .kill_on_drop(true);
    cmd
}

/// A control request gmode sends (`initialize`, `interrupt`).
pub fn control(subtype: &str) -> Value {
    json!({
        "type": "control_request",
        "request_id": uuid::Uuid::new_v4().to_string(),
        "request": { "subtype": subtype },
    })
}

/// Asks how full the conversation is; the answer maps to [`Action::ContextUsage`]. `summary` is Claude Code's cheap
/// answer, from the last response's usage and local estimates.
pub fn context_usage() -> Value {
    let mut request = control("get_context_usage");
    request["request"]["detail"] = json!("summary");
    request
}

/// A user message with content `blocks`.
pub fn user_message(blocks: Vec<Value>) -> Value {
    json!({
        "type": "user",
        "session_id": "",
        "message": { "role": "user", "content": blocks },
        "parent_tool_use_id": null,
    })
}

/// The text of a [`user_message`].
pub fn prompt_text(msg: &Value) -> Option<String> {
    msg["message"]["content"]
        .as_array()?
        .iter()
        .find_map(|b| b["text"].as_str())
        .map(str::to_string)
}

pub fn text_block(text: &str) -> Value {
    json!({ "type": "text", "text": text })
}

/// A PNG as an image content block.
pub fn image_block(png: &[u8]) -> Value {
    json!({
        "type": "image",
        "source": {
            "type": "base64",
            "media_type": "image/png",
            "data": base64::engine::general_purpose::STANDARD.encode(png),
        },
    })
}

/// The answer to a `can_use_tool` request: allow with the input unchanged, or deny.
pub fn permission_response(request_id: &str, allow: bool, input: &Value) -> Value {
    let inner = if allow {
        json!({ "behavior": "allow", "updatedInput": input })
    } else {
        json!({ "behavior": "deny", "message": "The user denied this." })
    };
    json!({
        "type": "control_response",
        "response": { "subtype": "success", "request_id": request_id, "response": inner },
    })
}

/// What one stdout line from claude asks gmode to do.
#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    /// `system`/`init`: the conversation to `--resume` next time.
    SessionId(String),
    /// A line for the console's transcript.
    Entry(Entry),
    /// An assistant message's usage, for the spend ledger (one per line: a message repeats per content block).
    Spent(spend::Seen),
    /// The tokens in context as of a message of the conversation itself, not a subagent's.
    Context {
        model: String,
        tokens: u64,
        /// The lifetime of what the message wrote to the prompt cache.
        cache_ttl: Option<u64>,
    },
    /// Claude Code's own count, answering [`context_usage`].
    ContextUsage {
        model: String,
        tokens: u64,
        window: u64,
    },
    /// Each model's context window, from a `result`'s `modelUsage`.
    Windows(Vec<(String, u64)>),
    /// `system`/`compact_boundary`: the conversation was compacted.
    Compacted,
    /// `rate_limit_event`: the plan's quota windows.
    RateLimit(usage::Event),
    /// `result`: the turn is over. `total_cost_usd` is cumulative for the claude process; `error` describes a turn
    /// that didn't end in success.
    TurnEnded {
        total_cost_usd: Option<f64>,
        session_id: Option<String>,
        error: Option<String>,
    },
    /// `can_use_tool`: the player's y/n is needed; `input` goes back as `updatedInput` on allow.
    Permission {
        request_id: String,
        tool: String,
        summary: String,
        input: Value,
    },
    /// Claude withdrew a control request it sent (`control_cancel_request`).
    Cancel(String),
    /// Write this to claude's stdin.
    Reply(Value),
}

/// Maps one parsed stdout line to what gmode does about it. Paths in tool summaries are shown relative to `root`.
pub fn map(msg: &Value, root: &Path) -> Vec<Action> {
    match msg["type"].as_str().unwrap_or_default() {
        "system" if msg["subtype"] == "init" => msg["session_id"]
            .as_str()
            .map(|s| Action::SessionId(s.to_string()))
            .into_iter()
            .collect(),
        "system" if msg["subtype"] == "compact_boundary" => vec![Action::Compacted],
        "assistant" => {
            let blocks = msg["message"]["content"]
                .as_array()
                .map(Vec::as_slice)
                .unwrap_or_default();
            let spent = spend::Seen::from_assistant(msg);
            let context = spent
                .as_ref()
                .filter(|_| msg["parent_tool_use_id"].is_null())
                .map(|seen| Action::Context {
                    model: seen.model.clone(),
                    tokens: seen.tokens.total(),
                    cache_ttl: seen.tokens.cache_ttl(),
                });
            spent
                .map(Action::Spent)
                .into_iter()
                .chain(context)
                .chain(blocks.iter().filter_map(|b| match b["type"].as_str()? {
                    "text" => {
                        let text = b["text"].as_str()?.trim();
                        (!text.is_empty()).then(|| {
                            Action::Entry(Entry::Claude {
                                text: text.to_string(),
                            })
                        })
                    }
                    "tool_use" => {
                        let tool = b["name"].as_str().unwrap_or("tool");
                        Some(Action::Entry(Entry::Tool {
                            summary: tool_line(tool, &b["input"], root),
                        }))
                    }
                    _ => None,
                }))
                .collect()
        }
        "rate_limit_event" => vec![Action::RateLimit(usage::parse_event(msg))],
        "result" => {
            let ok = msg["subtype"] == "success" && msg["is_error"] != true;
            let error = (!ok).then(|| {
                let subtype = msg["subtype"].as_str().unwrap_or("error");
                match msg["result"]
                    .as_str()
                    .map(str::trim)
                    .filter(|r| !r.is_empty())
                {
                    Some(r) => format!("The turn ended with {subtype}: {}", truncate(r, 300)),
                    None => format!("The turn ended with {subtype}."),
                }
            });
            let windows: Vec<(String, u64)> = msg["modelUsage"]
                .as_object()
                .into_iter()
                .flatten()
                .filter_map(|(model, u)| Some((model.clone(), u["contextWindow"].as_u64()?)))
                .filter(|(_, window)| *window > 0)
                .collect();
            let windows = (!windows.is_empty()).then_some(Action::Windows(windows));
            let ended = Action::TurnEnded {
                total_cost_usd: msg["total_cost_usd"].as_f64(),
                session_id: msg["session_id"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .map(str::to_string),
                error,
            };
            windows.into_iter().chain([ended]).collect()
        }
        "control_request" => {
            let rid = msg["request_id"].as_str().unwrap_or_default().to_string();
            let req = &msg["request"];
            if req["subtype"] == "can_use_tool" {
                let tool = req["tool_name"].as_str().unwrap_or("tool").to_string();
                let input = req["input"].clone();
                let target = tool_target(&tool, &input, root);
                let summary = if target.is_empty() {
                    truncate(&input.to_string(), 200)
                } else {
                    target
                };
                vec![Action::Permission {
                    request_id: rid,
                    tool,
                    summary,
                    input,
                }]
            } else {
                // hooks, MCP and the other host features gmode doesn't offer: say so rather than leave claude waiting
                vec![Action::Reply(json!({
                    "type": "control_response",
                    "response": { "subtype": "error", "request_id": rid, "error": "not supported by gmode" },
                }))]
            }
        }
        // the only answer gmode reads; a claude too old to know the request answers with an error, and the messages'
        // usage still counts
        "control_response" => {
            let usage = &msg["response"]["response"];
            usage["totalTokens"]
                .as_u64()
                .zip(usage["maxTokens"].as_u64())
                .filter(|(_, window)| *window > 0)
                .map(|(tokens, window)| Action::ContextUsage {
                    model: usage["model"].as_str().unwrap_or_default().to_string(),
                    tokens,
                    window,
                })
                .into_iter()
                .collect()
        }
        "control_cancel_request" => msg["request_id"]
            .as_str()
            .map(|r| Action::Cancel(r.to_string()))
            .into_iter()
            .collect(),
        _ => Vec::new(),
    }
}

/// A tool call as one line: `Edit crates/game/src/main.rs`, `Bash: cargo build`.
pub fn tool_line(tool: &str, input: &Value, root: &Path) -> String {
    let target = tool_target(tool, input, root);
    match (tool, target.is_empty()) {
        (_, true) => tool.to_string(),
        ("Bash", false) => format!("Bash: {target}"),
        _ => format!("{tool} {target}"),
    }
}

/// What a tool call acts on, as short as it gets: a path relative to `root`, a command's first line, a pattern.
pub fn tool_target(tool: &str, input: &Value, root: &Path) -> String {
    let s = |k: &str| input[k].as_str().unwrap_or_default();
    let target = match tool {
        "Bash" => {
            let cmd = s("command").trim();
            match cmd.split_once('\n') {
                Some((first, _)) => format!("{first} ..."),
                None => cmd.to_string(),
            }
        }
        "Read" | "Edit" | "MultiEdit" | "Write" => relative(s("file_path"), root),
        "NotebookEdit" => relative(s("notebook_path"), root),
        "Grep" | "Glob" => s("pattern").to_string(),
        "WebFetch" => s("url").to_string(),
        "WebSearch" => s("query").to_string(),
        "Task" | "Agent" => s("description").to_string(),
        _ => String::new(),
    };
    truncate(&target, 120)
}

fn relative(path: &str, root: &Path) -> String {
    Path::new(path)
        .strip_prefix(root)
        .map(|p| p.display().to_string())
        .unwrap_or_else(|_| path.to_string())
}

pub fn truncate(s: &str, max: usize) -> String {
    match s.char_indices().nth(max) {
        Some((i, _)) => format!("{}...", &s[..i]),
        None => s.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn root() -> &'static Path {
        Path::new("/work/gems")
    }

    #[test]
    fn the_command_line() {
        let dirs = [PathBuf::from("/src/gmode"), PathBuf::from("/src/shared")];
        let mut launch = Launch {
            bin: "claude",
            model: "haiku",
            mode: "auto",
            prompt: "Be brief.",
            resume: Some("s-1"),
            root: root(),
            add_dirs: &dirs,
            addr: "127.0.0.1:1",
        };
        assert_eq!(
            launch.args().join(" "),
            "--input-format stream-json --output-format stream-json --verbose --permission-prompt-tool=stdio \
             --model haiku --permission-mode auto --append-system-prompt Be brief. --add-dir /src/gmode /src/shared \
             --allowedTools Bash(cargo:*) Bash(gmode:*) Bash(bd:*) --disallowedTools AskUserQuestion --resume s-1"
        );
        launch.add_dirs = &[];
        launch.resume = None;
        let args = launch.args();
        assert!(
            !args.contains(&"--add-dir".to_string()) && !args.contains(&"--resume".to_string())
        );
    }

    #[test]
    fn init_gives_the_session_id() {
        let line = json!({"type": "system", "subtype": "init", "session_id": "abc-123", "tools": [], "model": "x"});
        assert_eq!(
            map(&line, root()),
            vec![Action::SessionId("abc-123".into())]
        );
        assert_eq!(
            map(
                &json!({"type": "system", "subtype": "compact_boundary"}),
                root()
            ),
            vec![Action::Compacted]
        );
        // other system lines are noise
        assert!(map(&json!({"type": "system", "subtype": "status"}), root()).is_empty());
    }

    #[test]
    fn assistant_text_and_tool_use() {
        let line = json!({"type": "assistant", "message": {"role": "assistant", "content": [
            {"type": "thinking", "thinking": "hmm"},
            {"type": "text", "text": "  Making the player faster.\n"},
            {"type": "text", "text": "   "},
            {"type": "tool_use", "id": "t1", "name": "Edit",
             "input": {"file_path": "/work/gems/crates/game/src/game.rs", "old_string": "a", "new_string": "b"}},
            {"type": "tool_use", "id": "t2", "name": "Bash", "input": {"command": "cargo build\necho done"}},
            {"type": "tool_use", "id": "t3", "name": "TodoWrite", "input": {"todos": []}},
        ]}});
        assert_eq!(
            map(&line, root()),
            vec![
                Action::Entry(Entry::Claude {
                    text: "Making the player faster.".into()
                }),
                Action::Entry(Entry::Tool {
                    summary: "Edit crates/game/src/game.rs".into()
                }),
                Action::Entry(Entry::Tool {
                    summary: "Bash: cargo build ...".into()
                }),
                Action::Entry(Entry::Tool {
                    summary: "TodoWrite".into()
                }),
            ]
        );
        assert_eq!(
            tool_line("Bash", &json!({"command": "cargo build"}), root()),
            "Bash: cargo build"
        );
        assert_eq!(
            tool_line("Read", &json!({"file_path": "/elsewhere/x.rs"}), root()),
            "Read /elsewhere/x.rs"
        );
    }

    #[test]
    fn result_ends_the_turn() {
        let ok = json!({"type": "result", "subtype": "success", "is_error": false, "result": "pong",
                        "total_cost_usd": 0.0123, "session_id": "s"});
        assert_eq!(
            map(&ok, root()),
            vec![Action::TurnEnded {
                total_cost_usd: Some(0.0123),
                session_id: Some("s".into()),
                error: None
            }]
        );
        let no_cost = json!({"type": "result", "subtype": "success", "is_error": false});
        assert_eq!(
            map(&no_cost, root()),
            vec![Action::TurnEnded {
                total_cost_usd: None,
                session_id: None,
                error: None
            }]
        );
        let failed =
            json!({"type": "result", "subtype": "error_during_execution", "is_error": true});
        assert_eq!(
            map(&failed, root()),
            vec![Action::TurnEnded {
                total_cost_usd: None,
                session_id: None,
                error: Some("The turn ended with error_during_execution.".into())
            }]
        );
        let api = json!({"type": "result", "subtype": "success", "is_error": true, "result": "Invalid API key"});
        assert_eq!(
            map(&api, root()),
            vec![Action::TurnEnded {
                total_cost_usd: None,
                session_id: None,
                error: Some("The turn ended with success: Invalid API key".into())
            }]
        );
    }

    #[test]
    fn claudes_own_context_count() {
        let request = context_usage();
        assert_eq!(request["request"]["subtype"], "get_context_usage");
        assert_eq!(request["request"]["detail"], "summary");
        let answer = |response: Value| {
            json!({"type": "control_response", "response": {"subtype": "success", "request_id": "r",
                "response": response}})
        };
        let usage = json!({"totalTokens": 82393, "maxTokens": 1000000, "percentage": 8, "model": "claude-a"});
        assert_eq!(
            map(&answer(usage), root()),
            vec![Action::ContextUsage {
                model: "claude-a".into(),
                tokens: 82393,
                window: 1000000
            }]
        );
        // the answer to `initialize`, and a claude that doesn't know the request
        assert!(map(&answer(json!({"commands": []})), root()).is_empty());
        let error = json!({"type": "control_response", "response": {"subtype": "error", "request_id": "r",
            "error": "Unsupported control request subtype"}});
        assert!(map(&error, root()).is_empty());
    }

    #[test]
    fn usage_and_rate_limit_events_for_spend_and_quota() {
        // a real assistant line's shape: Claude Code repeats the message's usage on each content block's line
        let line = json!({"type": "assistant", "message": {"id": "msg_01", "model": "claude-haiku-4-5-20251001",
            "role": "assistant", "content": [{"type": "text", "text": "pong"}],
            "usage": {"input_tokens": 3, "cache_creation_input_tokens": 2765, "cache_read_input_tokens": 649,
                      "output_tokens": 1, "cache_creation": {"ephemeral_1h_input_tokens": 2765, "ephemeral_5m_input_tokens": 0}}},
            "session_id": "s"});
        let actions = map(&line, root());
        let [
            Action::Spent(seen),
            Action::Context { tokens, .. },
            Action::Entry(Entry::Claude { text }),
        ] = &actions[..]
        else {
            panic!("{actions:?}")
        };
        assert_eq!(*tokens, 3 + 2765 + 649 + 1);
        assert!(matches!(
            actions[1],
            Action::Context {
                cache_ttl: Some(3600),
                ..
            }
        ));
        // a subagent's message costs money but isn't in this conversation's context
        let mut sub = line.clone();
        sub["parent_tool_use_id"] = json!("toolu_1");
        assert!(
            !map(&sub, root())
                .iter()
                .any(|a| matches!(a, Action::Context { .. }))
        );
        let done = json!({"type": "result", "subtype": "success", "modelUsage": {
            "claude-haiku-4-5-20251001": {"contextWindow": 200000, "maxOutputTokens": 32000}}});
        assert_eq!(
            map(&done, root())[0],
            Action::Windows(vec![("claude-haiku-4-5-20251001".into(), 200000)])
        );
        assert_eq!(
            (seen.msg_id.as_str(), seen.model.as_str(), seen.chars),
            ("msg_01", "claude-haiku-4-5-20251001", 4)
        );
        assert_eq!((seen.tokens.cache_1h, seen.tokens.cache_read), (2765, 649));
        assert_eq!(text, "pong");
        let ev = json!({"type": "rate_limit_event", "rate_limit_info": {"status": "allowed", "unifiedWindows": {
            "five_hour": {"utilization": 0.2, "resetsAt": 1793877000, "status": "allowed"}}}});
        assert!(matches!(&map(&ev, root())[..], [Action::RateLimit(_)]));
    }

    #[test]
    fn can_use_tool_is_a_permission_prompt() {
        let line = json!({"type": "control_request", "request_id": "req-1", "request": {
            "subtype": "can_use_tool", "tool_name": "Bash", "input": {"command": "rm -rf target"},
            "permission_suggestions": [{"type": "addRules"}],
        }});
        assert_eq!(
            map(&line, root()),
            vec![Action::Permission {
                request_id: "req-1".into(),
                tool: "Bash".into(),
                summary: "rm -rf target".into(),
                input: json!({"command": "rm -rf target"}),
            }]
        );
        // a tool gmode has no summary for shows its input
        let other = json!({"type": "control_request", "request_id": "req-2", "request": {
            "subtype": "can_use_tool", "tool_name": "mcp__x__y", "input": {"a": 1}}});
        let Action::Permission { summary, .. } = &map(&other, root())[0] else {
            panic!()
        };
        assert_eq!(summary, r#"{"a":1}"#);
        assert_eq!(
            map(
                &json!({"type": "control_cancel_request", "request_id": "req-1"}),
                root()
            ),
            vec![Action::Cancel("req-1".into())]
        );
    }

    #[test]
    fn other_control_requests_get_an_error() {
        let line = json!({"type": "control_request", "request_id": "req-9",
                          "request": {"subtype": "hook_callback", "callback_id": "x"}});
        assert_eq!(
            map(&line, root()),
            vec![Action::Reply(
                json!({"type": "control_response", "response": {
                "subtype": "error", "request_id": "req-9", "error": "not supported by gmode"}})
            )]
        );
    }

    #[test]
    fn other_lines_are_ignored() {
        for line in [
            json!({"type": "user", "message": {"content": [{"type": "tool_result"}]}}),
            json!({"type": "control_response", "response": {"subtype": "success"}}),
            json!({"type": "stream_event"}),
            json!("just a string"),
        ] {
            assert!(map(&line, root()).is_empty(), "{line}");
        }
    }

    #[test]
    fn stdin_messages() {
        let init = control("initialize");
        assert_eq!(init["type"], "control_request");
        assert_eq!(init["request"], json!({"subtype": "initialize"}));
        assert!(init["request_id"].as_str().is_some_and(|r| !r.is_empty()));
        assert_ne!(
            control("interrupt")["request_id"],
            control("interrupt")["request_id"]
        );

        let msg = user_message(vec![text_block("hi"), image_block(b"\x89PNG")]);
        assert_eq!(
            msg,
            json!({"type": "user", "session_id": "", "parent_tool_use_id": null, "message": {"role": "user", "content": [
                {"type": "text", "text": "hi"},
                {"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": "iVBORw=="}},
            ]}})
        );

        let input = json!({"command": "ls"});
        assert_eq!(
            permission_response("r1", true, &input),
            json!({"type": "control_response", "response": {"subtype": "success", "request_id": "r1",
                   "response": {"behavior": "allow", "updatedInput": {"command": "ls"}}}})
        );
        assert_eq!(
            permission_response("r2", false, &input)["response"]["response"],
            json!({"behavior": "deny", "message": "The user denied this."})
        );
    }

    #[test]
    fn truncates_on_char_boundaries() {
        assert_eq!(truncate("héllo", 2), "hé...");
        assert_eq!(truncate("hi", 5), "hi");
    }
}
