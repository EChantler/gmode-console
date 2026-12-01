//! Helpers for gmode's integration tests: a gmode process in a scratch Cargo project, the CLI, and a scripted
//! game client.

#![allow(dead_code)]

use gmode_protocol::{FromGame, Hello, ToGame};
use std::io::{BufRead, BufReader, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

pub fn gmode_bin() -> &'static str {
    env!("CARGO_BIN_EXE_gmode")
}

/// A fresh scratch directory (canonical, as gmode's `current_dir` will be).
pub fn scratch(name: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("gmode-{name}-{}-{nanos}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir.canonicalize().unwrap()
}

/// Makes `root` a one-package Cargo project (package `game`, version `version`), as gmode needs one to start in.
/// `extra` goes at the end of its Cargo.toml.
pub fn cargo_project(root: &Path, version: &str, extra: &str) {
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::write(
        root.join("Cargo.toml"),
        format!(
            "[package]\nname = \"game\"\nversion = \"{version}\"\nedition = \"2021\"\n\n{extra}"
        ),
    )
    .unwrap();
    std::fs::write(root.join("src/main.rs"), "fn main() {}\n").unwrap();
}

pub struct Gmode {
    pub child: Child,
    pub root: PathBuf,
    pub addr: String,
}

impl Gmode {
    /// Starts `gmode run <args>` in `root` (a Cargo project) and waits for it to listen. The usage endpoint is always
    /// off: tests never reach the network.
    pub fn start(root: &Path, args: &[&str], envs: &[(&str, &str)]) -> Gmode {
        Gmode::start_bin(Path::new(gmode_bin()), root, args, envs)
    }

    /// [`Gmode::start`] with the gmode binary at `bin`.
    pub fn start_bin(bin: &Path, root: &Path, args: &[&str], envs: &[(&str, &str)]) -> Gmode {
        let port_file = root.join(".gmode").join("port");
        let _ = std::fs::remove_file(&port_file);
        let out = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(root.join("gmode.out"))
            .unwrap();
        let mut cmd = Command::new(bin);
        cmd.arg("run")
            .args(args)
            .current_dir(root)
            .stdin(Stdio::null())
            .stdout(out.try_clone().unwrap())
            .stderr(out);
        cmd.env_remove("GMODE_ADDR")
            .env_remove("GMODE_DIR")
            .env_remove("GMODE_CLAUDE_BIN")
            .env_remove("GMODE_BD_BIN")
            .env_remove("GMODE_PERMISSION_MODE")
            .env_remove("GMODE_UPGRADE_BIN")
            .env_remove("GMODE_HANDOVER")
            .env("GMODE_USAGE", "off");
        for (k, v) in envs {
            cmd.env(k, v);
        }
        // Drop kills and reaps it whatever happens next
        let mut dh = Gmode {
            child: cmd.spawn().unwrap(),
            root: root.to_path_buf(),
            addr: String::new(),
        };
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            if let Ok(p) = std::fs::read_to_string(&port_file)
                && let Ok(port) = p.trim().parse::<u16>()
            {
                dh.addr = format!("127.0.0.1:{port}");
                return dh;
            }
            if let Some(status) = dh.child.try_wait().unwrap() {
                panic!(
                    "gmode exited ({status}) before listening:\n{}",
                    std::fs::read_to_string(root.join("gmode.out")).unwrap_or_default()
                );
            }
            assert!(
                Instant::now() < deadline,
                "gmode didn't write {}",
                port_file.display()
            );
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// Runs a CLI subcommand the way Claude would: (succeeded, stdout, stderr).
    pub fn cli(&self, args: &[&str]) -> (bool, String, String) {
        let out = Command::new(gmode_bin())
            .args(args)
            .current_dir(&self.root)
            .env("GMODE_ADDR", &self.addr)
            .output()
            .unwrap();
        (
            out.status.success(),
            String::from_utf8_lossy(&out.stdout).trim().to_string(),
            String::from_utf8_lossy(&out.stderr).trim().to_string(),
        )
    }

    pub fn game(&self) -> GameClient {
        GameClient::connect(&self.addr)
    }

    /// Waits for gmode to exit (after a quit or a signal) and returns whether it exited cleanly.
    pub fn wait_exit(&mut self, within: Duration) -> bool {
        let deadline = Instant::now() + within;
        loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                return status.success();
            }
            assert!(Instant::now() < deadline, "gmode didn't exit");
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    pub fn output(&self) -> String {
        std::fs::read_to_string(self.root.join("gmode.out")).unwrap_or_default()
    }
}

impl Drop for Gmode {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// A stand-in `bd` in `dir` that prints the real bd 1.3.0 output in tests/fixtures/bd (a throwaway database with
/// prefix demo), with the closed bead closed just now so the 7-day window keeps it whatever today is. It appends
/// its arguments to `dir/bd-calls`.
pub fn fake_bd(dir: &Path) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/bd");
    let f = |n: &str| fixtures.join(n).display().to_string();
    let calls = dir.join("bd-calls").display().to_string();
    let script = format!(
        r#"#!/bin/sh
echo "$*" >> '{calls}'
case "$*" in
  'list --json --flat --brief -n 0') cat '{list}' ;;
  'ready --json -n 0') cat '{ready}' ;;
  'list --json --flat --brief -n 0 --status closed --closed-after '*)
    now=$(date -u +%Y-%m-%dT%H:%M:%SZ)
    sed 's/"closed_at": "[^"]*"/"closed_at": "'"$now"'"/' '{closed}' ;;
  'show demo-2f0 --json --include-dependents --brief-deps') cat '{show}' ;;
  'show '*) cat '{missing_out}'; cat '{missing_err}' >&2; exit 1 ;;
  *) echo "Error: unexpected $*" >&2; exit 1 ;;
esac
"#,
        list = f("list.json"),
        ready = f("ready.json"),
        closed = f("closed.json"),
        show = f("show_in_progress.json"),
        missing_out = f("show_missing.stdout"),
        missing_err = f("show_missing.stderr"),
    );
    let path = dir.join("fake-bd");
    std::fs::write(&path, script).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path
}

/// A scripted game: says hello, sends [`FromGame`] lines and reads [`ToGame`] lines.
pub struct GameClient {
    reader: BufReader<TcpStream>,
    writer: TcpStream,
    /// Every message received so far.
    pub seen: Vec<ToGame>,
}

impl GameClient {
    pub fn connect(addr: &str) -> GameClient {
        let stream = TcpStream::connect(addr).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(60)))
            .unwrap();
        let mut writer = stream.try_clone().unwrap();
        writer
            .write_all(gmode_protocol::line(&Hello::Game).as_bytes())
            .unwrap();
        GameClient {
            reader: BufReader::new(stream),
            writer,
            seen: Vec::new(),
        }
    }

    pub fn send(&mut self, msg: &FromGame) {
        self.writer
            .write_all(gmode_protocol::line(msg).as_bytes())
            .unwrap();
    }

    pub fn prompt(&mut self, text: &str) {
        self.send(&FromGame::Prompt {
            text: text.into(),
            screenshot: None,
        });
    }

    pub fn recv(&mut self) -> ToGame {
        let mut line = String::new();
        let n = self
            .reader
            .read_line(&mut line)
            .unwrap_or_else(|e| panic!("reading from gmode: {e}; seen {:#?}", self.seen));
        assert!(n > 0, "gmode hung up; seen {:#?}", self.seen);
        let msg: ToGame = gmode_protocol::parse(&line).unwrap();
        self.seen.push(msg.clone());
        msg
    }

    /// Reads until `pred` matches and returns everything read on the way, the match included.
    pub fn until(&mut self, mut pred: impl FnMut(&ToGame) -> bool) -> Vec<ToGame> {
        let mut got = Vec::new();
        loop {
            let msg = self.recv();
            let done = pred(&msg);
            got.push(msg);
            if done {
                return got;
            }
        }
    }

    /// Reads the first messages a game gets on connect, up to the state: the game's info, the transcript replay.
    pub fn hello(&mut self) -> Vec<ToGame> {
        self.until(|m| matches!(m, ToGame::State(_)))
    }

    /// Reads until a state with `busy == false` that follows a busy one: the end of the current turn.
    pub fn until_idle(&mut self) -> Vec<ToGame> {
        let mut was_busy = false;
        self.until(|m| match m {
            ToGame::State(s) if s.busy => {
                was_busy = true;
                false
            }
            ToGame::State(s) => was_busy && !s.busy,
            _ => false,
        })
    }
}
