//! gmode driving a fake `claude` (examples/fake_claude.rs) over stream-json, with this test as the game.

mod common;

use common::*;
use gmode_protocol::{BeadGroup, BeadList, Entry, FromGame, GameInfo, Spend, ToGame, Usage};
use std::path::PathBuf;
use std::time::Duration;

fn fake_claude() -> PathBuf {
    let p = std::path::Path::new(gmode_bin())
        .parent()
        .unwrap()
        .join("examples")
        .join("fake_claude");
    assert!(
        p.is_file(),
        "{} is missing: `cargo test` builds it, or `cargo build -p gmode-console --example fake_claude`",
        p.display()
    );
    p
}

fn entries(msgs: &[ToGame]) -> Vec<Entry> {
    msgs.iter()
        .filter_map(|m| {
            if let ToGame::Entry(e) = m {
                Some(e.clone())
            } else {
                None
            }
        })
        .collect()
}

fn claude_texts(msgs: &[ToGame]) -> Vec<String> {
    entries(msgs)
        .into_iter()
        .filter_map(|e| {
            if let Entry::Claude { text } = e {
                Some(text)
            } else {
                None
            }
        })
        .collect()
}

fn is_claude_text(m: &ToGame, prefix: &str) -> bool {
    matches!(m, ToGame::Entry(Entry::Claude { text }) if text.starts_with(prefix))
}

fn idle(m: &ToGame) -> bool {
    matches!(m, ToGame::State(s) if !s.busy)
}

/// The prompt claude was given, as the fake echoes it for the prompt `prompt`: (permission mode, system prompt).
fn system_prompt(game: &mut GameClient) -> (String, String) {
    game.prompt("prompt");
    let msgs = game.until(|m| is_claude_text(m, "mode="));
    let text = claude_texts(&msgs).pop().unwrap();
    let (mode, prompt) = text.split_once('\n').unwrap();
    game.until(idle);
    (
        mode.trim_start_matches("mode=").to_string(),
        prompt.to_string(),
    )
}

#[test]
fn claude_over_stream_json() {
    let root = scratch("claude");
    // the game depends on an adapter outside the project, which ships its paragraph of the system prompt
    let adapter = scratch("claude-adapter");
    cargo_project(&adapter, "0.3.0", "[lib]\npath = \"src/main.rs\"\n");
    std::fs::write(
        adapter.join("Cargo.toml"),
        "[package]\nname = \"gmode-fake\"\nversion = \"0.3.0\"\nedition = \"2021\"\n[lib]\npath = \"src/main.rs\"\n",
    )
    .unwrap();
    std::fs::write(
        adapter.join("gmode-prompt.md"),
        "The game draws with FakeEngine.\n",
    )
    .unwrap();
    cargo_project(
        &root,
        "0.1.4",
        &format!(
            "[dependencies]\ngmode-fake = {{ path = \"{}\" }}\n\n[package.metadata.gmode]\nmodel = \"meta-model\"\npermission-mode = \"acceptEdits\"\nprompt = \"The gems live in src/main.rs.\"\n",
            adapter.display()
        ),
    );
    let fake = fake_claude();
    let envs = [
        ("GMODE_CLAUDE_BIN", fake.to_str().unwrap()),
        // as if gmode itself ran inside a Claude Code session: none of these may reach claude
        ("CLAUDECODE", "1"),
        ("CLAUDE_CODE_ENTRYPOINT", "cli"),
        ("ANTHROPIC_MODEL", "opus"),
    ];
    let mut dh = Gmode::start(&root, &["--no-game", "--model", "test-model"], &envs);
    let mut game = dh.game();
    // first what gmode knows about the game: its version comes over the protocol; then an empty transcript
    // replays as just the state
    assert_eq!(
        game.recv(),
        ToGame::Info(GameInfo {
            package: "game".into(),
            version: Some("0.1.4".into()),
            gmode: Some(env!("CARGO_PKG_VERSION").into()),
        })
    );
    assert!(matches!(game.recv(), ToGame::State(s) if !s.busy && s.permission.is_none()));
    assert_eq!(
        std::fs::read_to_string(root.join(".gmode/.gitignore")).unwrap(),
        "*\n",
        "gmode's files ignore themselves"
    );

    // 0. the system prompt: gmode's part, the adapter's, the project's; no bd without a beads database. The
    // permission mode comes from the metadata, the model from the flag (which beats the metadata's)
    let (mode, prompt) = system_prompt(&mut game);
    assert_eq!(mode, "acceptEdits");
    assert!(
        prompt.starts_with("You are editing a game written in Rust that is running right now: the `game` package, in the workspace root.")
            && prompt.contains("`gmode restart`")
            && prompt.ends_with("\n\nThe game draws with FakeEngine.\n\nThe gems live in src/main.rs."),
        "{prompt}"
    );
    assert!(!prompt.contains("bd"), "{prompt}");

    // 1. a prompt with a screenshot: Claude's text, tool one-liners, the turn's cost, the session id
    let png = root.join("shot.png");
    std::fs::write(&png, b"\x89PNG").unwrap();
    game.send(&FromGame::Prompt {
        text: "hello".into(),
        screenshot: Some(png.display().to_string()),
    });
    let turn = game.until_idle();
    let es = entries(&turn);
    assert!(
        es.contains(&Entry::User {
            text: "hello".into(),
            image: true
        }),
        "{es:#?}"
    );
    assert!(
        entries(&game.seen).contains(&Entry::Status {
            text: "Started claude (test-model, new conversation).".into()
        }),
        "{:#?}",
        game.seen
    );
    let echo = &claude_texts(&turn)[0];
    assert_eq!(
        echo,
        "echo: hello images=1 media=image/png data=iVBORw== model=test-model resume=none leaked=[] gmode_on_path=true addr_set=true"
    );
    assert!(
        es.contains(&Entry::Tool {
            summary: "Edit crates/game/src/main.rs".into()
        }),
        "{es:#?}"
    );
    assert!(
        es.contains(&Entry::Tool {
            summary: "Bash: gmode restart".into()
        }),
        "{es:#?}"
    );
    assert!(
        es.contains(&Entry::Status {
            text: "Done ($0.0123).".into()
        }),
        "{es:#?}"
    );
    assert!(matches!(turn.last(), Some(ToGame::State(s)) if s.cost_usd == Some(0.0123)));
    // claude's own context count, asked for and passed on to the game
    let counted = |m: &ToGame| matches!(m, ToGame::Context(c) if c.tokens == Some(4200) && c.window == Some(200_000));
    if !game.seen.iter().any(counted) {
        game.until(counted);
    }
    assert_eq!(
        std::fs::read_to_string(root.join(".gmode/session")).unwrap(),
        "fake-session-1\n"
    );

    // 2. a permission prompt answered y, with another prompt queued behind the turn
    game.prompt("perm");
    let msgs = game.until(|m| matches!(m, ToGame::State(s) if s.permission.is_some()));
    let Some(ToGame::State(s)) = msgs.last() else {
        unreachable!()
    };
    let perm = s.permission.clone().unwrap();
    assert_eq!(
        (
            perm.request_id.as_str(),
            perm.tool.as_str(),
            perm.summary.as_str()
        ),
        ("perm-1", "Bash", "rm -rf /tmp/nothing-here")
    );
    game.prompt("queued one");
    game.until(|m| matches!(m, ToGame::State(s) if s.queued == 1 && s.busy));
    game.send(&FromGame::Answer {
        request_id: "perm-1".into(),
        allow: true,
    });
    let msgs = game.until(|m| is_claude_text(m, "echo: queued one"));
    assert!(
        claude_texts(&msgs)
            .contains(&"permission: control_response allow id=perm-1 kept=true".to_string()),
        "{msgs:#?}"
    );
    assert!(entries(&msgs).contains(&Entry::Status {
        text: "Allowed Bash: rm -rf /tmp/nothing-here".into()
    }));
    game.until(idle);

    // 3. answered n
    game.prompt("perm");
    game.until(|m| matches!(m, ToGame::State(s) if s.permission.is_some()));
    game.send(&FromGame::Answer {
        request_id: "perm-1".into(),
        allow: false,
    });
    let msgs = game.until(|m| is_claude_text(m, "permission:"));
    assert_eq!(
        claude_texts(&msgs).last().unwrap(),
        "permission: control_response deny id=perm-1 kept=false"
    );
    game.until(idle);

    // 4. a control request gmode doesn't support gets an error response
    game.prompt("hook");
    let msgs = game.until(|m| is_claude_text(m, "hook reply"));
    assert_eq!(
        claude_texts(&msgs).last().unwrap(),
        "hook reply: error hook-1 not supported by gmode"
    );
    game.until(idle);

    // 5. Esc while busy interrupts the turn and drops the queue
    game.prompt("slow");
    game.until(|m| is_claude_text(m, "working"));
    game.prompt("dropped");
    game.until(|m| matches!(m, ToGame::State(s) if s.queued == 1));
    game.send(&FromGame::Interrupt);
    let msgs = game.until(idle);
    let es = entries(&msgs);
    assert!(
        es.contains(&Entry::Status {
            text: "Interrupting (and dropping 1 queued prompt(s))...".into()
        }),
        "{es:#?}"
    );
    assert!(
        es.contains(&Entry::Error {
            text: "The turn ended with error_during_execution.".into()
        }),
        "{es:#?}"
    );

    // 6. claude exits: the console gets its status and stderr, and the next prompt resumes the session
    game.prompt("crash");
    let msgs = game.until(
        |m| matches!(m, ToGame::Entry(Entry::Error { text }) if text.starts_with("claude exited")),
    );
    let Some(ToGame::Entry(Entry::Error { text })) = msgs.last() else {
        unreachable!()
    };
    assert!(
        text.contains("exit status: 3") && text.contains("fake claude: crashing on purpose"),
        "{text}"
    );
    game.prompt("hello");
    let msgs = game.until(|m| is_claude_text(m, "echo: hello"));
    assert!(
        claude_texts(&msgs)
            .last()
            .unwrap()
            .contains("resume=fake-session-1"),
        "{msgs:#?}"
    );
    assert!(entries(&msgs).contains(&Entry::Status {
        text: "Started claude (test-model, resuming fake-session-1).".into()
    }));
    game.until(idle);
    assert!(
        !claude_texts(&game.seen)
            .iter()
            .any(|t| t == "echo: dropped"),
        "the dropped prompt ran"
    );

    // 7. a game that connects gets the transcript replayed, then the state (the newest game wins)
    let mut game2 = dh.game();
    let replay = game2.until(|m| matches!(m, ToGame::State(_)));
    assert_eq!(
        entries(&replay),
        entries(&game.seen),
        "the replay differs from what the first game saw"
    );
    drop(game);

    // 8. the game's Quit shuts gmode down cleanly
    game2.send(&FromGame::Quit);
    assert!(
        dh.wait_exit(Duration::from_secs(10)),
        "gmode exited with an error:\n{}",
        dh.output()
    );
    assert!(!root.join(".gmode/port").exists());

    // 9. a new gmode resumes the saved conversation
    let mut dh = Gmode::start(&root, &["--no-game", "--model", "test-model"], &envs);
    let mut game = dh.game();
    game.prompt("hello");
    let msgs = game.until(|m| is_claude_text(m, "echo: hello"));
    assert!(
        claude_texts(&msgs)
            .last()
            .unwrap()
            .contains("resume=fake-session-1"),
        "{msgs:#?}"
    );
    game.until(idle);
    game.send(&FromGame::Quit);
    assert!(dh.wait_exit(Duration::from_secs(10)));

    // 10. a conversation claude can't resume is dropped, and the next prompt starts a new one
    std::fs::write(root.join(".gmode/session"), "bogus\n").unwrap();
    let mut dh = Gmode::start(&root, &["--no-game", "--model", "test-model"], &envs);
    let mut game = dh.game();
    game.prompt("hello");
    let msgs = game.until(
        |m| matches!(m, ToGame::Entry(Entry::Error { text }) if text.starts_with("claude exited")),
    );
    let es = entries(&msgs);
    assert!(
        es.contains(&Entry::Error {
            text: "claude couldn't resume bogus; the next prompt starts a new conversation.".into()
        }),
        "{es:#?}"
    );
    assert!(
        matches!(es.last(), Some(Entry::Error { text }) if text.contains("No conversation found with session ID: bogus"))
    );
    assert!(!root.join(".gmode/session").exists());
    game.prompt("hello");
    let msgs = game.until(|m| is_claude_text(m, "echo: hello"));
    assert!(
        claude_texts(&msgs).last().unwrap().contains("resume=none"),
        "{msgs:#?}"
    );
    game.until(idle);
    game.send(&FromGame::Quit);
    assert!(dh.wait_exit(Duration::from_secs(10)));

    let _ = std::fs::remove_dir_all(&root);
}

fn last<T>(msgs: &[ToGame], f: impl Fn(&ToGame) -> Option<T>) -> Option<T> {
    msgs.iter().rev().find_map(f)
}

fn spend_of(m: &ToGame) -> Option<Spend> {
    if let ToGame::Spend(s) = m {
        Some(s.clone())
    } else {
        None
    }
}

fn usage_of(m: &ToGame) -> Option<Usage> {
    if let ToGame::Usage(u) = m {
        Some(u.clone())
    } else {
        None
    }
}

fn beads_of(m: &ToGame) -> Option<BeadList> {
    if let ToGame::Beads(b) = m {
        Some(b.clone())
    } else {
        None
    }
}

#[test]
fn spend_quota_and_beads_reach_the_game() {
    let root = scratch("footer");
    cargo_project(&root, "0.1.0", "");
    let fake = fake_claude();
    let bd = fake_bd(&root);
    std::fs::create_dir(root.join(".beads")).unwrap();
    let envs = [
        ("GMODE_CLAUDE_BIN", fake.to_str().unwrap()),
        ("GMODE_BD_BIN", bd.to_str().unwrap()),
    ];
    let mut dh = Gmode::start(&root, &["--no-game", "--model", "test-model"], &envs);
    let mut game = dh.game();

    // on connect: the game's info, the state, the quota (the endpoint is off in tests) and nothing spent yet
    let hello = game.until(|m| matches!(m, ToGame::Spend(_)));
    assert!(matches!(hello[0], ToGame::Info(_)), "{hello:#?}");
    assert!(matches!(hello[1], ToGame::State(_)), "{hello:#?}");
    assert_eq!(
        last(&hello, usage_of),
        Some(Usage {
            session: None,
            weekly: None,
            stale: true,
            note: Some("off".into())
        })
    );
    assert_eq!(last(&hello, spend_of), Some(Spend::default()));

    // the Beads view asks: bd's three lists, grouped
    game.send(&FromGame::Beads);
    let list = last(&game.until(|m| matches!(m, ToGame::Beads(_))), beads_of).unwrap();
    assert_eq!(list.error, None);
    let groups: Vec<(&str, BeadGroup)> = list
        .beads
        .iter()
        .map(|b| (b.id.as_str(), b.group))
        .collect();
    assert_eq!(
        groups,
        [
            ("demo-2f0", BeadGroup::InProgress),
            ("demo-0u7", BeadGroup::Ready),
            ("demo-09e", BeadGroup::Ready),
            ("demo-bjf", BeadGroup::Blocked),
            ("demo-29t", BeadGroup::Deferred),
            ("demo-4d6", BeadGroup::Closed),
        ]
    );
    // a bead's detail, and one bd doesn't know
    game.send(&FromGame::BeadDetail {
        id: "demo-2f0".into(),
    });
    let msgs = game.until(|m| matches!(m, ToGame::BeadDetail(_)));
    let Some(ToGame::BeadDetail(d)) = msgs.last() else {
        unreachable!()
    };
    assert_eq!(
        (d.title.as_str(), d.error.as_deref()),
        ("Gems sparkle when they spawn", None)
    );
    assert!(d.acceptance.contains("New gems sparkle once"));
    game.send(&FromGame::BeadDetail {
        id: "demo-nope".into(),
    });
    let msgs = game.until(|m| matches!(m, ToGame::BeadDetail(_)));
    let Some(ToGame::BeadDetail(d)) = msgs.last() else {
        unreachable!()
    };
    assert_eq!(
        (d.id.as_str(), d.error.as_deref()),
        (
            "demo-nope",
            Some("bd: no issues found matching the provided IDs")
        )
    );

    // a turn: the quota from claude's rate_limit_event, the turn's cost, then the beads read again
    game.prompt("spend");
    let turn = game.until(|m| matches!(m, ToGame::Beads(_)));
    let u = last(&turn, usage_of).expect("the event's numbers");
    assert!(!u.stale && u.note.is_none(), "{u:?}");
    let (s, w) = (u.session.unwrap(), u.weekly.unwrap());
    assert_eq!(
        (s.percent, s.resets_at.as_deref()),
        (20.0, Some("2026-11-05T11:10:00Z"))
    );
    assert_eq!(
        (w.percent, w.resets_at.as_deref()),
        (41.0, Some("2026-11-12T07:00:00Z"))
    );
    assert!(
        s.resets.is_some() && w.resets.as_deref().is_some_and(|r| r.len() == 9),
        "{w:?}"
    );
    let spend = last(&turn, spend_of).unwrap();
    assert_eq!((spend.session, spend.all), (0.25, 0.25));
    assert!(spend.today <= spend.all && spend.week <= spend.all);
    assert!(
        entries(&turn).contains(&Entry::Status {
            text: "Done ($0.2500).".into()
        }),
        "{turn:#?}"
    );
    assert_eq!(
        last(&turn, beads_of).unwrap().beads.len(),
        6,
        "refreshed after the turn"
    );

    // the next turn in the same process: the rise in its total
    game.prompt("spend");
    let turn = game.until(|m| matches!(m, ToGame::Beads(_)));
    assert_eq!(last(&turn, spend_of).unwrap().session, 0.5);
    let ledger = std::fs::read_to_string(root.join(".gmode/spend.jsonl")).unwrap();
    let rows: Vec<serde_json::Value> = ledger
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(rows.len(), 2, "{ledger}");
    assert_eq!(
        (
            &rows[1]["claude_session_id"],
            &rows[1]["model"],
            &rows[1]["cost_usd"]
        ),
        (
            &serde_json::json!("fake-session-1"),
            &serde_json::json!("claude-haiku-4-5-20251001"),
            &serde_json::json!(0.25)
        )
    );
    assert!(rows[1]["ts"].as_str().is_some_and(|t| t.ends_with('Z')));
    let totals: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(root.join(".gmode/spend-total.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(totals, serde_json::json!({"fake-session-1": 0.5}));

    // a game that connects gets the quota, the spend and the last beads list at once
    let mut game2 = dh.game();
    let replay = game2.until(|m| matches!(m, ToGame::Beads(_)));
    assert_eq!(
        last(&replay, usage_of).unwrap().session.unwrap().percent,
        20.0
    );
    assert_eq!(last(&replay, spend_of).unwrap().session, 0.5);
    drop(game);

    // a new gmode reads the ledger back, and its resumed claude (whose total starts from 0 again) adds to it
    game2.send(&FromGame::Quit);
    assert!(dh.wait_exit(Duration::from_secs(10)), "{}", dh.output());
    let mut dh = Gmode::start(&root, &["--no-game", "--model", "test-model"], &envs);
    let mut game = dh.game();
    let hello = game.until(|m| matches!(m, ToGame::Spend(_)));
    assert_eq!(last(&hello, spend_of).unwrap().all, 0.5);
    game.prompt("spend");
    let turn = game.until(|m| matches!(m, ToGame::Beads(_)));
    assert!(
        entries(&turn).contains(&Entry::Status {
            text: "Started claude (test-model, resuming fake-session-1).".into()
        }),
        "{turn:#?}"
    );
    let spend = last(&turn, spend_of).unwrap();
    assert_eq!((spend.session, spend.all), (0.75, 0.75));
    assert!(
        dh.output().contains("resumed: the total started from 0"),
        "{}",
        dh.output()
    );
    // with a beads database, Claude's prompt tells it about bd
    let (mode, prompt) = system_prompt(&mut game);
    assert_eq!(mode, "auto", "the default permission mode");
    assert!(prompt.contains("Track work with bd (beads)"), "{prompt}");
    game.send(&FromGame::Quit);
    assert!(dh.wait_exit(Duration::from_secs(10)));

    // no .beads: one line, and bd doesn't run
    std::fs::remove_dir_all(root.join(".beads")).unwrap();
    let calls = std::fs::read_to_string(root.join("bd-calls"))
        .unwrap()
        .lines()
        .count();
    let mut dh = Gmode::start(&root, &["--no-game"], &envs);
    let mut game = dh.game();
    game.send(&FromGame::Beads);
    let list = last(&game.until(|m| matches!(m, ToGame::Beads(_))), beads_of).unwrap();
    assert_eq!(
        (list.error.as_deref(), list.beads.len()),
        (Some(BeadList::NO_DATABASE), 0)
    );
    assert_eq!(
        std::fs::read_to_string(root.join("bd-calls"))
            .unwrap()
            .lines()
            .count(),
        calls
    );
    game.send(&FromGame::Quit);
    assert!(dh.wait_exit(Duration::from_secs(10)));

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn a_prompt_from_the_terminal() {
    // `gmode prompt`: as if typed in the console, for scripts and for smoke tests of a game that can't be typed into
    let root = scratch("cli-prompt");
    cargo_project(&root, "0.1.0", "");
    let fake = fake_claude();
    let mut dh = Gmode::start(
        &root,
        &["--no-game", "--model", "test-model"],
        &[("GMODE_CLAUDE_BIN", fake.to_str().unwrap())],
    );
    let mut game = dh.game();
    game.until(|m| matches!(m, ToGame::State(_)));
    assert_eq!(
        dh.cli(&["prompt", "hello", "from the", "terminal"]),
        (true, "sent".to_string(), String::new())
    );
    let turn = game.until_idle();
    assert!(
        entries(&turn).contains(&Entry::User {
            text: "hello from the terminal".into(),
            image: false
        }),
        "{turn:#?}"
    );
    assert!(
        claude_texts(&turn).contains(&"echo: hello from the terminal".to_string()),
        "{turn:#?}"
    );
    let (ok, _, err) = dh.cli(&["prompt", "  "]);
    assert!(!ok && err.contains("nothing to send"), "{err}");
    game.send(&FromGame::Quit);
    assert!(dh.wait_exit(Duration::from_secs(10)), "{}", dh.output());
    let _ = std::fs::remove_dir_all(&root);
}

/// A `.gmode/` left by a gmode whose conversation was last used `ago` seconds ago, with an hour's prompt cache.
fn idle_conversation(root: &std::path::Path, ago: u64) {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    std::fs::create_dir_all(root.join(".gmode")).unwrap();
    std::fs::write(root.join(".gmode/session"), "fake-session-1\n").unwrap();
    let meter = serde_json::json!({"tokens": 150_000, "model": "m",
        "cache": {"used": now - ago, "ttl": 3600}});
    std::fs::write(root.join(".gmode/context.json"), meter.to_string()).unwrap();
}

fn compacting(m: &ToGame) -> bool {
    matches!(m, ToGame::Entry(Entry::Status { text }) if text.starts_with("Compacting the idle conversation"))
}

#[test]
fn an_idle_conversation_is_compacted_before_its_cache_expires() {
    let root = scratch("autocompact");
    cargo_project(&root, "0.1.0", "");
    let fake = fake_claude();
    let envs = [("GMODE_CLAUDE_BIN", fake.to_str().unwrap())];
    idle_conversation(&root, 3400);
    let mut dh = Gmode::start(&root, &["--no-game"], &envs);
    let mut game = dh.game();
    let done = |m: &ToGame| is_claude_text(m, "echo: /compact");
    if !game.seen.iter().any(done) {
        game.until(done);
    }
    let said = entries(&game.seen).into_iter().find_map(|e| match e {
        Entry::Status { text } if text.starts_with("Compacting") => Some(text),
        _ => None,
    });
    assert_eq!(
        said.as_deref(),
        Some("Compacting the idle conversation (150k tokens): its prompt cache expires in 3 min.")
    );
    // noted at once, so no gmode does it again before the next prompt
    let kept = std::fs::read_to_string(root.join(".gmode/context.json")).unwrap();
    assert!(kept.contains(r#""spent":true"#), "{kept}");
    game.send(&FromGame::Quit);
    assert!(dh.wait_exit(Duration::from_secs(10)));

    // switched off
    idle_conversation(&root, 3400);
    let mut dh = Gmode::start(&root, &["--no-game", "--autocompact-above", "0"], &envs);
    let mut game = dh.game();
    // past the first look, which is at once
    std::thread::sleep(Duration::from_secs(1));
    game.prompt("hello");
    game.until(|m| is_claude_text(m, "echo: hello"));
    assert!(!game.seen.iter().any(compacting), "{:#?}", game.seen);
    game.send(&FromGame::Quit);
    assert!(dh.wait_exit(Duration::from_secs(10)));
}
