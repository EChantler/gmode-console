//! `gmode upgrade` end to end, with a fake claude and a std-only fake game that reconnects: the supervisor execs a
//! new binary when Claude's turn ends, in the same process, on the same port, with the same game (which reconnects,
//! isn't restarted, and keeps its pid), the conversation resumed on the next prompt and the installed copy updated;
//! a new binary that panics at startup goes back to the old one; one that can't be run is refused.
//!
//! The new binaries are copies of this gmode (`GMODE_UPGRADE_BIN` skips the build), the "installed" one lives in a
//! scratch `CARGO_INSTALL_ROOT`, never in ~/.cargo/bin.

mod common;

use common::*;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::Path;
use std::time::{Duration, Instant};

/// The fake game: says hello, and says hello again whenever the connection ends (as gmode-client does), printing
/// its pid and how many times it has connected; saves and quits on `save_and_quit`, answers screenshots.
const GAME: &str = r#"use std::io::{BufRead, BufReader, Write};
use std::net::TcpStream;

fn main() {
    let dir = std::env::var("GMODE_DIR").unwrap();
    let addr = std::env::var("GMODE_ADDR").unwrap();
    let pid = std::process::id();
    let state = format!("{dir}/state.json");
    let boots: u32 = std::fs::read_to_string(&state).ok().and_then(|s| s.trim().parse().ok()).unwrap_or(0) + 1;
    println!("fake game boot {boots} pid {pid}");
    let mut connections = 0;
    loop {
        let mut stream = None;
        for _ in 0..100 {
            if let Ok(s) = TcpStream::connect(&addr) {
                stream = Some(s);
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let Some(stream) = stream else {
            println!("fake game pid {pid} gave up");
            return;
        };
        connections += 1;
        let mut w = stream.try_clone().unwrap();
        w.write_all(b"{\"hello\":\"game\"}\n").unwrap();
        println!("fake game boot {boots} pid {pid} connection {connections}");
        for line in BufReader::new(stream).lines() {
            let Ok(line) = line else { break };
            if line.starts_with("{\"type\":\"save_and_quit\"") {
                std::fs::write(&state, boots.to_string()).unwrap();
                println!("fake game pid {pid} saved");
                return;
            }
            if line.starts_with("{\"type\":\"screenshot\"") {
                let id: String = line.split("\"id\":").nth(1).unwrap().chars().take_while(|c| c.is_ascii_digit()).collect();
                let path = line.split("\"path\":\"").nth(1).unwrap().split('"').next().unwrap();
                std::fs::write(path, b"\x89PNG fake").unwrap();
                w.write_all(format!("{{\"type\":\"screenshot_done\",\"id\":{id}}}\n").as_bytes()).unwrap();
            }
        }
        println!("fake game pid {pid} lost connection {connections}");
    }
}
"#;

/// The version of the gmode under test (and of its copies).
const V: &str = env!("CARGO_PKG_VERSION");

fn fake_claude() -> std::path::PathBuf {
    let p = Path::new(gmode_bin())
        .parent()
        .unwrap()
        .join("examples")
        .join("fake_claude");
    assert!(p.is_file(), "{} is missing", p.display());
    p
}

fn copy_exe(to: &Path) {
    std::fs::create_dir_all(to.parent().unwrap()).unwrap();
    std::fs::copy(gmode_bin(), to).unwrap();
}

/// Waits for gmode's own output to have `needle`, and returns it.
fn wait_out(dh: &Gmode, needle: &str) -> String {
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let out = dh.output();
        if out.contains(needle) {
            return out;
        }
        assert!(
            Instant::now() < deadline,
            "gmode never said {needle:?}:\n{out}"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Waits for the game's log (through `gmode log`) to have `needle`, and returns it.
fn wait_log(dh: &Gmode, needle: &str) -> String {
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

fn port(root: &Path) -> String {
    std::fs::read_to_string(root.join(".gmode/port")).unwrap()
}

fn inode(p: &Path) -> u64 {
    std::fs::metadata(p).unwrap().ino()
}

#[test]
fn upgrade_switches_in_place_and_rolls_back_a_gmode_that_fails_to_start() {
    let root = scratch("upgrade");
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
    std::fs::write(root.join("crates/game/src/main.rs"), GAME).unwrap();
    // the running gmode is an "installed" copy; the upgrade's new build is another copy
    let bins = scratch("upgrade-bins");
    let install_root = bins.join("install");
    let installed = install_root.join("bin/gmode");
    copy_exe(&installed);
    let next = bins.join("next/gmode");
    copy_exe(&next);
    let real = bins.join("real/gmode");
    copy_exe(&real);
    let fake = fake_claude();
    let envs = [
        ("GMODE_CLAUDE_BIN", fake.to_str().unwrap()),
        ("GMODE_UPGRADE_BIN", next.to_str().unwrap()),
        ("CARGO_INSTALL_ROOT", install_root.to_str().unwrap()),
    ];
    let mut dh = Gmode::start_bin(&installed, &root, &[], &envs);
    let pid = dh.child.id();
    let port0 = port(&root);
    let log = wait_log(&dh, "connection 1");
    let game_pid: String = log
        .split("fake game boot 1 pid ")
        .nth(1)
        .unwrap()
        .chars()
        .take_while(|c| c.is_ascii_digit())
        .collect();

    // a first turn, so there's a conversation to resume
    let (ok, _, err) = dh.cli(&["prompt", "hello"]);
    assert!(ok, "{err}");
    wait_out(
        &dh,
        "[claude] echo: hello images=0 media=none data=none model=sonnet resume=none",
    );

    // Claude runs `gmode upgrade` in a turn: it's answered at once, and the switch waits for the turn to end
    let installed_before = inode(&installed);
    let (ok, _, err) = dh.cli(&["prompt", "upgrade"]);
    assert!(ok, "{err}");
    let out = wait_out(&dh, "gmode upgraded");
    let said = out
        .find(&format!(
            "[claude] upgrade said: ok=true built gmode {V}; switching after this turn"
        ))
        .unwrap_or_else(|| panic!("{out}"));
    let done = out[said..].find("[gmode] Done").unwrap() + said;
    let switching = out
        .find(&format!("[gmode] Switching to gmode {V}..."))
        .unwrap();
    assert!(
        said < done && done < switching,
        "the turn ends, then the switch:\n{out}"
    );
    assert!(
        out.contains(&format!(
            "gmode {V} ({}) took over from gmode {V} in place (pid {pid})",
            next.display()
        )),
        "{out}"
    );
    assert!(
        out.contains(&format!("[gmode] gmode upgraded ({V}, rebuilt).")),
        "{out}"
    );
    // the same process on the same port
    assert!(
        dh.child.try_wait().unwrap().is_none(),
        "gmode exited:\n{out}"
    );
    assert_eq!(port(&root), port0);
    // the same game, connected again, not restarted
    let log = wait_log(&dh, &format!("pid {game_pid} connection 2"));
    assert!(
        log.contains(&format!("fake game pid {game_pid} lost connection 1")),
        "{log}"
    );
    assert!(!log.contains("boot 2") && !log.contains("saved"), "{log}");
    let (ok, shot, err) = dh.cli(&["screenshot"]);
    assert!(ok, "the new gmode talks to the game: {err}");
    assert!(shot.ends_with(".gmode/screenshot.png"));
    // the old binary is kept for a rollback, the installed copy replaced by the new one (a new file)
    assert!(root.join(".gmode/prev/gmode").is_file());
    let out = wait_out(&dh, "updated the installed gmode at");
    assert!(out.contains(&installed.display().to_string()), "{out}");
    assert_ne!(inode(&installed), installed_before);
    assert_eq!(
        std::fs::read(&installed).unwrap(),
        std::fs::read(&next).unwrap()
    );
    assert!(!root.join(".gmode/handover.json").exists());
    // the next prompt resumes the conversation
    let (ok, _, err) = dh.cli(&["prompt", "hello"]);
    assert!(ok, "{err}");
    wait_out(&dh, "resume=fake-session-1");

    // a new gmode that panics at startup: it goes back to the old one, which says why
    let wrapper = bins.join("next/gmode.tmp");
    std::fs::write(
        &wrapper,
        format!(
            "#!/bin/sh\nGMODE_TEST_FAIL_STARTUP=1 exec '{}' \"$@\"\n",
            real.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::rename(&wrapper, &next).unwrap();
    let installed_before = inode(&installed);
    let (ok, said, err) = dh.cli(&["upgrade"]);
    assert!(ok, "{err}");
    assert_eq!(said, format!("built gmode {V}; switching now"));
    let out = wait_out(&dh, "The new gmode failed to start");
    assert!(
        out.contains("GMODE_TEST_FAIL_STARTUP is set: this gmode fails its startup on purpose")
            && out.contains(&format!("Back on the old one ({V}).")),
        "{out}"
    );
    assert!(
        dh.child.try_wait().unwrap().is_none(),
        "gmode exited:\n{out}"
    );
    assert_eq!(port(&root), port0);
    wait_log(&dh, &format!("pid {game_pid} connection 3"));
    let (ok, _, err) = dh.cli(&["screenshot"]);
    assert!(ok, "the old gmode is back with the game: {err}");
    assert_eq!(
        inode(&installed),
        installed_before,
        "a rollback leaves the installed copy alone"
    );

    // a new gmode that can't be run: refused before any switch, this one carries on
    std::fs::write(&next, "#!/bin/sh\nexit 3\n").unwrap();
    let (ok, _, err) = dh.cli(&["upgrade"]);
    assert!(!ok && err.contains("isn't a gmode"), "{err}");
    let (ok, _, err) = dh.cli(&["screenshot"]);
    assert!(ok, "{err}");
    assert!(
        !dh.cli(&["log", "--lines", "500"])
            .1
            .contains("connection 5")
    );

    // SIGTERM: the game saves and quits, gmode exits cleanly
    assert!(
        std::process::Command::new("kill")
            .args(["-TERM", &pid.to_string()])
            .status()
            .unwrap()
            .success()
    );
    assert!(dh.wait_exit(Duration::from_secs(10)), "{}", dh.output());
    let log = std::fs::read_to_string(root.join(".gmode/game.log")).unwrap();
    assert!(
        log.contains(&format!("fake game pid {game_pid} saved")),
        "{log}"
    );
    let _ = std::fs::remove_dir_all(&root);
    let _ = std::fs::remove_dir_all(&bins);
}
