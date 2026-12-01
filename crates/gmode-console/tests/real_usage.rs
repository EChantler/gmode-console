//! One real read of the plan's usage endpoint through gmode, with Claude Code's token. Ignored by default; prints
//! only the parsed percentages and reset times (never the token or the answer):
//! `cargo test -p gmode-console --test real_usage -- --ignored --nocapture`.

mod common;

use common::*;
use gmode_protocol::{FromGame, ToGame, Usage};
use std::time::Duration;

#[test]
#[ignore = "reads api.anthropic.com/api/oauth/usage once"]
fn real_usage_read() {
    let root = scratch("real-usage");
    cargo_project(&root, "0.1.0", "");
    let mut dh = Gmode::start(&root, &["--no-game"], &[("GMODE_USAGE", "on")]);
    let mut game = dh.game();
    // the snapshot on connect, then the first read's numbers (or why there are none) when it lands
    let msgs = game.until(|m| {
        matches!(m, ToGame::Usage(Usage { session, weekly, note, .. })
            if session.is_some() || weekly.is_some() || note.is_some())
    });
    let Some(ToGame::Usage(u)) = msgs.last() else {
        unreachable!()
    };
    for (name, w) in [("session (5h)", &u.session), ("weekly", &u.weekly)] {
        match w {
            Some(w) => println!(
                "{name}: {}% used, resets {} ({} local)",
                w.percent,
                w.resets_at.as_deref().unwrap_or("?"),
                w.resets.as_deref().unwrap_or("?")
            ),
            None => println!("{name}: none"),
        }
    }
    println!("stale: {}, note: {:?}", u.stale, u.note);
    game.send(&FromGame::Quit);
    assert!(dh.wait_exit(Duration::from_secs(10)), "{}", dh.output());
    let _ = std::fs::remove_dir_all(&root);
}
