//! One real `claude` turn through gmode, to confirm the stream-json protocol against the real thing. Ignored by
//! default (it spends a haiku turn): `cargo test -p gmode-console --test real_claude -- --ignored --nocapture`.

mod common;

use common::*;
use gmode_protocol::{Entry, FromGame, ToGame};
use std::time::Duration;

#[test]
#[ignore = "runs one real claude turn on haiku"]
fn real_claude_replies_pong() {
    let root = scratch("real-claude");
    cargo_project(&root, "0.1.0", "");
    let mut dh = Gmode::start(&root, &["--no-game", "--model", "haiku"], &[]);
    let mut game = dh.game();
    game.hello();
    game.prompt("Reply with the word pong and nothing else.");
    let turn = game.until_idle();
    for msg in &turn {
        println!("{}", gmode_protocol::line(msg).trim_end());
    }
    let texts: Vec<&str> = turn
        .iter()
        .filter_map(|m| {
            if let ToGame::Entry(Entry::Claude { text }) = m {
                Some(text.as_str())
            } else {
                None
            }
        })
        .collect();
    assert!(
        texts.iter().any(|t| t.to_lowercase().contains("pong")),
        "no pong in {texts:?}"
    );
    assert!(
        !turn
            .iter()
            .any(|m| matches!(m, ToGame::Entry(Entry::Error { .. }))),
        "errors in the turn"
    );
    let session = std::fs::read_to_string(root.join(".gmode/session")).unwrap();
    println!("session id: {}", session.trim());
    assert!(!session.trim().is_empty());
    game.send(&FromGame::Quit);
    assert!(dh.wait_exit(Duration::from_secs(10)), "{}", dh.output());
    let _ = std::fs::remove_dir_all(&root);
}

/// Three real haiku turns: one, then a new gmode (so claude starts with `--resume`) and two more, to see what
/// `total_cost_usd` does across the resume. Prints gmode's `spend:` lines (claude's total, the turn's cost and how
/// it was read) and the ledger. `cargo test -p gmode-console --test real_claude real_resume -- --ignored --nocapture`.
#[test]
#[ignore = "runs three real claude turns on haiku"]
fn real_resume_cost() {
    let root = scratch("real-resume");
    cargo_project(&root, "0.1.0", "");
    let turn = |dh: &Gmode, game: &mut GameClient, word: &str| {
        game.prompt(&format!("Reply with the word {word} and nothing else."));
        let msgs = game.until_idle();
        assert!(
            !msgs
                .iter()
                .any(|m| matches!(m, ToGame::Entry(Entry::Error { .. }))),
            "errors in the turn: {msgs:#?}\n{}",
            dh.output()
        );
        // the quota from claude's rate_limit_event lines, as the footer gets it
        for m in &msgs {
            if let ToGame::Usage(u) = m {
                let show = |w: &Option<gmode_protocol::UsageWindow>| {
                    w.as_ref().map_or("none".to_string(), |w| {
                        format!(
                            "{}% resets {}",
                            w.percent,
                            w.resets.as_deref().unwrap_or("?")
                        )
                    })
                };
                println!(
                    "usage after '{word}': 5h {} / week {} (stale {})",
                    show(&u.session),
                    show(&u.weekly),
                    u.stale
                );
            }
        }
    };
    let mut dh = Gmode::start(&root, &["--no-game", "--model", "haiku"], &[]);
    let mut game = dh.game();
    turn(&dh, &mut game, "one");
    game.send(&FromGame::Quit);
    assert!(dh.wait_exit(Duration::from_secs(10)), "{}", dh.output());

    let mut dh = Gmode::start(&root, &["--no-game", "--model", "haiku"], &[]);
    let mut game = dh.game();
    turn(&dh, &mut game, "two");
    turn(&dh, &mut game, "three");
    game.send(&FromGame::Quit);
    assert!(dh.wait_exit(Duration::from_secs(10)), "{}", dh.output());

    for line in dh.output().lines() {
        if line.starts_with("spend:") || line.contains("Started claude") {
            println!("{line}");
        }
    }
    println!(
        "{}",
        std::fs::read_to_string(root.join(".gmode/spend.jsonl")).unwrap()
    );
    let _ = std::fs::remove_dir_all(&root);
}
