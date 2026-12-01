//! gmode's game supervision against a tiny std-only fake game crate in a scratch workspace: the startup build and
//! launch, `gmode restart` (state carried across, compiler errors returned, the old game kept, the patch version
//! bumped once per changed build and told to the game over the protocol), `gmode log`, `gmode screenshot`,
//! crashes, and a clean shutdown on SIGTERM.

mod common;

use common::*;
use std::path::Path;
use std::time::{Duration, Instant};

/// The fake game: loads a boot count from state.json, says hello (and its package version, and whether gmode set
/// CARGO_MANIFEST_DIR as `cargo run` would), prints the version gmode tells it, saves on `save_and_quit`, answers
/// screenshots.
fn fake_game(version: &str, panic_on_boot: bool, panic_on_screenshot: bool) -> String {
    format!(
        r#"use std::io::{{BufRead, BufReader, Write}};

const VERSION: &str = "{version}";

fn main() {{
    let dir = std::env::var("GMODE_DIR").unwrap();
    let state = format!("{{dir}}/state.json");
    let boots: u32 = std::fs::read_to_string(&state)
        .ok()
        .and_then(|s| s.trim().strip_prefix("{{\"boots\":")?.strip_suffix('}}')?.parse().ok())
        .unwrap_or(0)
        + 1;
    if {panic_on_boot} {{
        panic!("fake game {{VERSION}} refuses to boot");
    }}
    let manifest_dir = std::env::var("CARGO_MANIFEST_DIR").unwrap_or_default();
    println!("fake game {{VERSION}} boot {{boots}} pkg {{}} manifest_dir_ok={{}}", env!("CARGO_PKG_VERSION"), manifest_dir.ends_with("/crates/game"));
    let stream = std::net::TcpStream::connect(std::env::var("GMODE_ADDR").unwrap()).unwrap();
    let mut w = stream.try_clone().unwrap();
    w.write_all(b"{{\"hello\":\"game\"}}\n").unwrap();
    for line in BufReader::new(stream).lines() {{
        let line = line.unwrap();
        if line.starts_with("{{\"type\":\"info\"") {{
            println!("fake game {{VERSION}} boot {{boots}} told {{line}}");
        }}
        if line.starts_with("{{\"type\":\"save_and_quit\"") {{
            std::fs::write(&state, format!("{{{{\"boots\":{{boots}}}}}}")).unwrap();
            println!("fake game {{VERSION}} saved");
            return;
        }}
        if line.starts_with("{{\"type\":\"screenshot\"") {{
            if {panic_on_screenshot} {{
                panic!("fake game {{VERSION}} can't take screenshots");
            }}
            let id: String = line.split("\"id\":").nth(1).unwrap().chars().take_while(|c| c.is_ascii_digit()).collect();
            let path = line.split("\"path\":\"").nth(1).unwrap().split('"').next().unwrap();
            std::fs::write(path, b"\x89PNG fake").unwrap();
            w.write_all(format!("{{{{\"type\":\"screenshot_done\",\"id\":{{id}}}}}}\n").as_bytes()).unwrap();
        }}
    }}
}}
"#
    )
}

fn write_game(root: &Path, src: &str) {
    std::fs::write(root.join("crates/game/src/main.rs"), src).unwrap();
}

/// The fake game's version in its manifest and in Cargo.lock, and the one gmode recorded as built.
fn versions(root: &Path) -> (String, String, String) {
    let manifest = std::fs::read_to_string(root.join("crates/game/Cargo.toml")).unwrap();
    let lock = std::fs::read_to_string(root.join("Cargo.lock")).unwrap();
    let after = |text: &str, from: &str| {
        let rest = &text[text.find(from).unwrap() + from.len()..];
        rest[rest.find("version = \"").unwrap() + 11..]
            .split('"')
            .next()
            .unwrap()
            .to_string()
    };
    let record: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(root.join(".gmode/build.json")).unwrap())
            .unwrap();
    (
        after(&manifest, "[package]"),
        after(&lock, "name = \"game\""),
        record["homes"]
            .as_object()
            .unwrap()
            .values()
            .next()
            .unwrap()["version"]
            .as_str()
            .unwrap()
            .to_string(),
    )
}

fn v(m: &str, l: &str, r: &str) -> (String, String, String) {
    (m.into(), l.into(), r.into())
}

fn wait_for_log(dh: &Gmode, needle: &str) -> String {
    let deadline = Instant::now() + Duration::from_secs(120);
    loop {
        let (_, log, _) = dh.cli(&["log", "--lines", "200"]);
        if log.contains(needle) {
            return log;
        }
        assert!(
            Instant::now() < deadline,
            "the game log never showed {needle:?}:\n{log}\n--- gmode:\n{}",
            dh.output()
        );
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[test]
fn restart_log_screenshot_and_crashes() {
    let root = scratch("restart");
    std::fs::create_dir_all(root.join("crates/game/src")).unwrap();
    std::fs::write(
        root.join("Cargo.toml"),
        "[workspace]\nresolver = \"2\"\nmembers = [\"crates/game\"]\n",
    )
    .unwrap();
    std::fs::write(
        root.join("crates/game/Cargo.toml"),
        "[package]\nname = \"game\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    )
    .unwrap();
    write_game(&root, &fake_game("v1", false, false));

    // startup builds and launches the game, which connects; the first build is recorded at its version
    let mut dh = Gmode::start(&root, &[], &[("GMODE_CLAUDE_BIN", "/nonexistent/claude")]);
    wait_for_log(&dh, "fake game v1 boot 1 pkg 0.1.0 manifest_dir_ok=true");
    // the versions the console shows (the game's and gmode's own) come from gmode, over the protocol
    wait_for_log(
        &dh,
        &format!(
            r#"fake game v1 boot 1 told {{"type":"info","package":"game","version":"0.1.0","gmode":"{}"}}"#,
            env!("CARGO_PKG_VERSION")
        ),
    );
    assert_eq!(versions(&root), v("0.1.0", "0.1.0", "0.1.0"));

    // a screenshot: the game saves it where gmode says and gmode prints the absolute path
    let (ok, out, err) = dh.cli(&["screenshot"]);
    assert!(ok, "{err}");
    let shot = root.join(".gmode/screenshot.png");
    assert_eq!(out, shot.display().to_string());
    assert_eq!(std::fs::read(&shot).unwrap(), b"\x89PNG fake");

    // a good change: rebuilt as the next patch version, the old game saves and quits, the new one loads its state
    write_game(&root, &fake_game("v2", false, false));
    let (ok, out, err) = dh.cli(&["restart", "-m", "a second boot"]);
    assert!(ok, "{err}");
    assert_eq!(out, "restarted 0.1.0 → 0.1.1");
    let log = wait_for_log(&dh, "fake game v2 boot 2 pkg 0.1.1");
    assert!(log.contains("fake game v1 saved"), "{log}");
    wait_for_log(
        &dh,
        &format!(
            r#"fake game v2 boot 2 told {{"type":"info","package":"game","version":"0.1.1","gmode":"{}"}}"#,
            env!("CARGO_PKG_VERSION")
        ),
    );
    assert_eq!(versions(&root), v("0.1.1", "0.1.1", "0.1.1"));

    // no changes: restarted without a bump
    let (ok, out, err) = dh.cli(&["restart"]);
    assert!(ok, "{err}");
    assert_eq!(out, "restarted 0.1.1 (no changes)");
    wait_for_log(&dh, "fake game v2 boot 3 pkg 0.1.1");
    // a line in the changelog for each new version, none for a build that changed nothing
    let log = std::fs::read_to_string(root.join(".gmode/changelog.jsonl")).unwrap();
    let changes: Vec<serde_json::Value> = log
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    let said: Vec<(&str, &str)> = changes
        .iter()
        .map(|c| (c["version"].as_str().unwrap(), c["note"].as_str().unwrap()))
        .collect();
    assert_eq!(
        said,
        [
            ("0.1.0", "Built when gmode started"),
            ("0.1.1", "a second boot")
        ]
    );
    assert_eq!(versions(&root), v("0.1.1", "0.1.1", "0.1.1"));

    // a compiler error: the CLI fails with the errors, the old game keeps running, and the bump is undone so the
    // fix gets the next number
    write_game(&root, "fn main() { let x: u32 = \"nope\"; }\n");
    let (ok, out, err) = dh.cli(&["restart"]);
    assert!(!ok, "{out}");
    assert!(
        err.contains("error[E0308]") && err.contains("crates/game/src/main.rs:1:"),
        "{err}"
    );
    assert!(
        !err.contains("Compiling game"),
        "build noise should be filtered:\n{err}"
    );
    assert_eq!(versions(&root), v("0.1.1", "0.1.1", "0.1.1"));
    let (ok, _, err) = dh.cli(&["screenshot"]);
    assert!(ok, "the old game should still answer: {err}");
    assert_eq!(
        dh.cli(&["log", "--lines", "200"])
            .1
            .matches("fake game v2 saved")
            .count(),
        1,
        "the old game was stopped (it saved once, for the restart without changes)"
    );

    // a game that dies before connecting: the restart fails and says why
    write_game(&root, &fake_game("v3", true, false));
    let (ok, _, err) = dh.cli(&["restart"]);
    assert!(!ok);
    assert!(
        err.contains("exited before connecting") && err.contains("fake game v3 refuses to boot"),
        "{err}"
    );
    assert_eq!(
        versions(&root),
        v("0.1.2", "0.1.2", "0.1.2"),
        "it built, so it keeps its number"
    );

    // a game that crashes later: gmode records it and the next restart's caller hears about it
    write_game(&root, &fake_game("v4", false, true));
    let (ok, out, err) = dh.cli(&["restart"]);
    assert!(ok, "{err}");
    assert_eq!(out, "restarted 0.1.2 → 0.1.3");
    wait_for_log(&dh, "fake game v4 boot 4 pkg 0.1.3");
    let (ok, _, err) = dh.cli(&["screenshot"]);
    assert!(!ok);
    assert!(
        err.contains("went away") || err.contains("disconnected"),
        "{err}"
    );
    let log = wait_for_log(&dh, "=== game exited (exit status: 101) ===");
    assert!(log.contains("fake game v4 can't take screenshots"), "{log}");
    let (ok, _, err) = dh.cli(&["screenshot"]);
    assert!(
        !ok && err.contains("isn't connected") && err.contains("exit status: 101"),
        "{err}"
    );
    let (ok, out, err) = dh.cli(&["restart"]);
    assert!(ok, "{err}");
    assert!(
        out.contains("exited on its own (exit status: 101)")
            && out.ends_with("restarted 0.1.3 (no changes)"),
        "{out}"
    );
    let (ok, out, _) = dh.cli(&["restart"]);
    assert!(
        ok && out == "restarted 0.1.3 (no changes)",
        "the crash is reported once: {out}"
    );

    // a version set by hand (a mid bump) is built as it is, and the next change bumps from it
    let manifest = root.join("crates/game/Cargo.toml");
    let text = std::fs::read_to_string(&manifest).unwrap();
    std::fs::write(
        &manifest,
        text.replace("version = \"0.1.3\"", "version = \"0.2.0\""),
    )
    .unwrap();
    let (ok, out, err) = dh.cli(&["restart"]);
    assert!(ok, "{err}");
    assert_eq!(out, "restarted 0.1.3 → 0.2.0 (set by hand)");
    wait_for_log(&dh, "fake game v4 boot 6 pkg 0.2.0");
    write_game(&root, &fake_game("v5", false, false));
    let (ok, out, err) = dh.cli(&["restart"]);
    assert!(ok, "{err}");
    assert_eq!(out, "restarted 0.2.0 → 0.2.1");
    wait_for_log(&dh, "fake game v5 boot 7 pkg 0.2.1");
    assert_eq!(versions(&root), v("0.2.1", "0.2.1", "0.2.1"));
    // the console's transcript says the same (gmode echoes it on its stdout)
    let out = dh.output();
    for line in [
        "[gmode] restarted 0.1.0 (first build)",
        "[gmode] restarted 0.1.0 → 0.1.1",
        "[gmode] restarted 0.1.1 (no changes)",
        "[gmode] restarted 0.2.0 → 0.2.1",
    ] {
        assert!(out.lines().any(|l| l == line), "no {line:?} in:\n{out}");
    }

    // SIGTERM: the game saves and quits, gmode exits cleanly and removes its port file
    let pid = dh.child.id().to_string();
    assert!(
        std::process::Command::new("kill")
            .args(["-TERM", &pid])
            .status()
            .unwrap()
            .success()
    );
    assert!(dh.wait_exit(Duration::from_secs(10)), "{}", dh.output());
    assert!(!root.join(".gmode/port").exists());
    let log = std::fs::read_to_string(root.join(".gmode/game.log")).unwrap();
    assert!(
        log.trim_end()
            .ends_with("=== game exited (exit status: 0) ==="),
        "{log}"
    );
    assert!(log.contains("fake game v5 saved"), "{log}");

    // the CLI without a gmode says so
    let out = std::process::Command::new(gmode_bin())
        .arg("log")
        .current_dir(&root)
        .env_remove("GMODE_ADDR")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).contains("gmode isn't running"));

    let _ = std::fs::remove_dir_all(&root);
}
