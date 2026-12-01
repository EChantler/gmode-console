//! `gmode upgrade`: the running supervisor builds gmode from its source and replaces itself with the new build, in
//! the same process (`exec`), without losing the game or the conversation.
//!
//! - **The source** is the workspace with the `gmode` package: the game's own workspace when it has it (gmode's
//!   demo), else the workspace of the gmode crates the game builds from outside its root (see
//!   [`Project::gmode_source`]), checked with `cargo metadata`. gmode builds `-p gmode-console` there (dev profile, that
//!   workspace's target dir); `GMODE_UPGRADE_BIN` names an already-built gmode to use instead (tests).
//! - **The switch** waits for Claude's turn to end (Claude ran `gmode upgrade` inside it and gets its answer first).
//!   The old image stops claude (idle by then: the next prompt resumes the conversation with `--resume`), writes the
//!   [`Handover`] to `.gmode/handover.json`, runs the new binary's `check-handover` on it, clears `FD_CLOEXEC` on the
//!   listening socket and `exec`s the new binary with the same arguments and `GMODE_HANDOVER` set. The socket stays
//!   open throughout, so the port doesn't change and the game's reconnection lands in its backlog at once; the game
//!   stays the same pid's child (its output goes to `.gmode/game.log` directly, not through pipes the old image read).
//! - **Rollback**: before building, the running binary is copied to `.gmode/prev/gmode` (from a descriptor opened at
//!   startup, as the build may replace the file it was started from). A new image that fails before it's serving (an
//!   error, or a panic: a hook is installed for the startup) execs that copy with the same handover, marked with why;
//!   the old image comes back and says so in the console.
//! - **The installed copy**: a gmode started from where `cargo install` puts binaries (`$CARGO_INSTALL_ROOT/bin`,
//!   `$CARGO_HOME/bin`, `~/.cargo/bin`) updates that copy after a successful switch (a temp file in the same directory,
//!   then a rename, so a gmode running from the old file isn't touched), so the next `gmode` runs the new code.

use crate::context;
use crate::project::{self, Project};
use gmode_protocol::{BeadList, Entry, Usage};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::ffi::OsString;
use std::fs::File;
use std::os::fd::RawFd;
use std::os::unix::fs::{FileExt, PermissionsExt};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

/// Set for a gmode taking over from another: the handover file's path.
pub const HANDOVER_ENV: &str = "GMODE_HANDOVER";
/// An already-built gmode for `gmode upgrade` to switch to instead of building one (tests).
pub const UPGRADE_BIN_ENV: &str = "GMODE_UPGRADE_BIN";
/// For testing the rollback: a gmode taking over from another panics during its startup. gmode takes it out of its
/// environment at once, so the gmode it goes back to doesn't see it.
pub const FAIL_STARTUP_ENV: &str = "GMODE_TEST_FAIL_STARTUP";
/// In `.gmode/`.
pub const HANDOVER_FILE: &str = "handover.json";
/// The running binary, kept for a rollback: `.gmode/prev/gmode` (named `gmode` so that, run from there, the
/// directory put first on Claude's PATH still has a `gmode`).
pub fn prev_bin(dir: &Path) -> PathBuf {
    dir.join("prev").join("gmode")
}

/// The handover format this gmode reads and writes.
pub const FORMAT: u32 = 1;

/// What one gmode image hands the next across `exec`: the listening socket's descriptor and the state a user
/// would notice losing.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Handover {
    pub format: u32,
    /// The listening socket, left open across `exec`.
    pub listener_fd: RawFd,
    pub port: u16,
    /// The version of the gmode that wrote it, and of the one it switches to.
    pub from_version: String,
    pub to_version: Option<String>,
    /// The binary to go back to if this start fails; None once a start has failed (no second rollback).
    pub rollback: Option<PathBuf>,
    /// Set when the new gmode failed to start and went back: why.
    pub failed: Option<String>,
    /// The installed copy the first gmode was started from, to keep up to date.
    pub installed: Option<PathBuf>,
    /// The console's transcript, for the replay to the game.
    pub transcript: Vec<Entry>,
    /// Prompts typed while Claude was working, still to send.
    pub queue: Vec<Value>,
    pub session_id: Option<String>,
    /// The last turn's cost, for the console's header.
    pub cost_usd: Option<f64>,
    /// The running game, still this process's child.
    pub game: Option<GameHandover>,
    pub next_gen: u64,
    /// The version of the build the game runs.
    pub game_version: Option<String>,
    /// How the last game ended on its own, until a restart reports it.
    pub last_exit: Option<String>,
    /// The protocol's and gmode-client's sources the running game was built from (a hash).
    pub client_hash: Option<String>,
    /// The plan's quota as last known.
    pub usage: Option<Usage>,
    /// bd's list as last read.
    pub beads: Option<BeadList>,
    /// How full the conversation is.
    pub context: context::Meter,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct GameHandover {
    pub pid: u32,
    pub generation: u64,
}

impl Handover {
    /// Writes it atomically (a temp file, then a rename).
    pub fn write(&self, path: &Path) -> Result<(), String> {
        let json = serde_json::to_string(self).expect("a handover serialises");
        write_atomically(path, json.as_bytes(), 0o600)
            .map_err(|e| format!("can't write {}: {e}", path.display()))
    }

    pub fn read(path: &Path) -> Result<Handover, String> {
        let text = std::fs::read_to_string(path)
            .map_err(|e| format!("can't read {}: {e}", path.display()))?;
        let h: Handover = serde_json::from_str(&text)
            .map_err(|e| format!("can't parse {}: {e}", path.display()))?;
        if h.format != FORMAT {
            return Err(format!(
                "{} is handover format {}, and this gmode reads format {FORMAT}",
                path.display(),
                h.format
            ));
        }
        Ok(h)
    }
}

// ---- the startup of a gmode taking over

static STARTING: AtomicBool = AtomicBool::new(false);
static TAKEN: OnceLock<PathBuf> = OnceLock::new();

/// What the environment said about this start.
#[derive(Debug, Default)]
pub struct Taken {
    /// The handover to take over from.
    pub handover: Option<PathBuf>,
    /// [`FAIL_STARTUP_ENV`] was set.
    pub fail_startup: bool,
}

/// Takes [`HANDOVER_ENV`] and [`FAIL_STARTUP_ENV`] out of the environment, so no child (nor the gmode a failed
/// start goes back to) inherits them. Call it first thing in `main`, before any thread exists.
pub fn take_env() -> Taken {
    let handover = std::env::var_os(HANDOVER_ENV)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from);
    let fail_startup = std::env::var(FAIL_STARTUP_ENV).is_ok_and(|v| v == "1");
    // SAFETY: called at the start of main, while the process has a single thread
    unsafe {
        std::env::remove_var(HANDOVER_ENV);
        std::env::remove_var(FAIL_STARTUP_ENV);
    }
    Taken {
        handover,
        fail_startup,
    }
}

/// From here until [`started`], a panic or a failed startup goes back to the gmode the handover names.
pub fn arm(handover: &Path) {
    let _ = TAKEN.set(handover.to_path_buf());
    STARTING.store(true, Ordering::SeqCst);
    let default = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        default(info);
        if STARTING.swap(false, Ordering::SeqCst)
            && let Some(path) = TAKEN.get()
        {
            let what = info
                .payload()
                .downcast_ref::<&str>()
                .map(|s| s.to_string())
                .or_else(|| info.payload().downcast_ref::<String>().cloned())
                .unwrap_or_else(|| "a panic".into());
            let at = info
                .location()
                .map(|l| format!(" at {}:{}", l.file(), l.line()))
                .unwrap_or_default();
            rollback(path, &format!("it panicked{at}: {what}"));
        }
    }));
}

/// This gmode is serving: failures are its own from now on.
pub fn started() {
    STARTING.store(false, Ordering::SeqCst);
}

/// Whether a gmode taking over is still starting up.
pub fn starting() -> bool {
    STARTING.load(Ordering::SeqCst)
}

/// A start from `handover` failed (`reason`): execs the gmode it names to go back to, with the handover marked
/// failed and without a rollback of its own. Returns only if that can't be done.
pub fn rollback(handover: &Path, reason: &str) {
    STARTING.store(false, Ordering::SeqCst);
    eprintln!("gmode: the new gmode failed to start: {reason}");
    let mut h = match Handover::read(handover) {
        Ok(h) => h,
        Err(e) => {
            eprintln!("gmode: can't go back to the previous gmode: {e}");
            return;
        }
    };
    let Some(prev) = h.rollback.take() else {
        eprintln!("gmode: there's no gmode to go back to");
        return;
    };
    h.failed = Some(reason.to_string());
    if let Err(e) = h.write(handover) {
        eprintln!("gmode: can't go back to the previous gmode: {e}");
        return;
    }
    let _ = set_cloexec(h.listener_fd, false);
    eprintln!("gmode: going back to {}", prev.display());
    let err = exec(&prev, handover);
    eprintln!("gmode: can't run {}: {err}", prev.display());
}

/// Replaces this process with `bin`, given this process's own arguments and the handover. Returns only on failure.
pub fn exec(bin: &Path, handover: &Path) -> std::io::Error {
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    Command::new(bin)
        .args(args)
        .env(HANDOVER_ENV, handover)
        .exec()
}

/// Sets or clears `FD_CLOEXEC` on `fd`.
pub fn set_cloexec(fd: RawFd, on: bool) -> std::io::Result<()> {
    // SAFETY: fcntl on a descriptor number has no memory effects; an invalid one is an error
    unsafe {
        let flags = libc::fcntl(fd, libc::F_GETFD);
        if flags < 0 {
            return Err(std::io::Error::last_os_error());
        }
        let flags = if on {
            flags | libc::FD_CLOEXEC
        } else {
            flags & !libc::FD_CLOEXEC
        };
        if libc::fcntl(fd, libc::F_SETFD, flags) < 0 {
            return Err(std::io::Error::last_os_error());
        }
    }
    Ok(())
}

/// `gmode check-handover <file>`: what the new binary is asked before the switch. Parses the handover; Err says
/// why it can't take over from it.
pub fn check(path: &Path) -> Result<String, String> {
    let h = Handover::read(path)?;
    Ok(format!(
        "gmode {} can take over from {} (port {}, {} transcript lines{})",
        env!("CARGO_PKG_VERSION"),
        h.from_version,
        h.port,
        h.transcript.len(),
        h.game
            .map(|g| format!(", game pid {}", g.pid))
            .unwrap_or_default()
    ))
}

// ---- the source and the build

/// Where gmode's source is.
#[derive(Debug, Clone, PartialEq)]
pub struct Source {
    pub root: PathBuf,
    pub target_dir: PathBuf,
    /// It's the game's own workspace (gmode's demo).
    pub inside: bool,
}

impl Source {
    /// The binary `cargo build -p gmode-console` makes.
    pub fn bin(&self) -> PathBuf {
        self.target_dir.join("debug").join(project::SUPERVISOR_BIN)
    }
}

/// Finds gmode's source for the game `project`: the workspace [`Project::gmode_source`] points at, if `cargo
/// metadata` there has the `gmode` package. Blocking (runs cargo).
pub fn source(project: &Project) -> Result<Source, String> {
    let Some((dir, inside)) = project.gmode_source() else {
        return Err(format!(
            "can't tell where gmode's source is: this workspace has no `{}` package and the game doesn't build `{}` \
             from a path outside it",
            project::SUPERVISOR_CRATE,
            project::CLIENT_CRATE
        ));
    };
    let out = Command::new("cargo")
        .args(["metadata", "--format-version", "1", "--no-deps"])
        .env("CARGO_TERM_COLOR", "never")
        .current_dir(&dir)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("couldn't run cargo: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "`cargo metadata` failed in {}: {}",
            dir.display(),
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    let meta: Value = serde_json::from_slice(&out.stdout)
        .map_err(|e| format!("cargo metadata in {}: {e}", dir.display()))?;
    let has_gmode = meta["packages"].as_array().is_some_and(|ps| {
        ps.iter().any(|p| {
            p["name"] == project::SUPERVISOR_CRATE
                && p["targets"].as_array().is_some_and(|ts| {
                    ts.iter().any(|t| {
                        t["kind"]
                            .as_array()
                            .is_some_and(|k| k.iter().any(|k| k == "bin"))
                    })
                })
        })
    });
    if !has_gmode {
        return Err(format!(
            "{} has gmode's console crates but not the `{}` package, so there's no gmode to build there",
            dir.display(),
            project::SUPERVISOR_CRATE
        ));
    }
    let root = meta["workspace_root"]
        .as_str()
        .map(PathBuf::from)
        .unwrap_or(dir);
    let target_dir = meta["target_directory"]
        .as_str()
        .map(PathBuf::from)
        .unwrap_or_else(|| root.join("target"));
    Ok(Source {
        root,
        target_dir,
        inside,
    })
}

/// The version a gmode binary says it is (`gmode --version`).
pub async fn version_of(bin: &Path) -> Result<String, String> {
    let out = tokio::time::timeout(
        Duration::from_secs(10),
        tokio::process::Command::new(bin)
            .arg("--version")
            .stdin(Stdio::null())
            .kill_on_drop(true)
            .output(),
    )
    .await
    .map_err(|_| format!("{} --version didn't answer within 10 s", bin.display()))?
    .map_err(|e| format!("can't run {}: {e}", bin.display()))?;
    let text = String::from_utf8_lossy(&out.stdout);
    match text.trim().strip_prefix("gmode ") {
        Some(v) if out.status.success() => Ok(v.trim().to_string()),
        _ => Err(format!(
            "{} isn't a gmode ({} --version said {:?}{})",
            bin.display(),
            bin.display(),
            text.trim(),
            String::from_utf8_lossy(&out.stderr).trim()
        )),
    }
}

/// Asks `bin` whether it can take over from the handover at `path` (`check-handover`).
pub async fn preflight(bin: &Path, path: &Path) -> Result<(), String> {
    let out = tokio::time::timeout(
        Duration::from_secs(10),
        tokio::process::Command::new(bin)
            .arg("check-handover")
            .arg(path)
            .stdin(Stdio::null())
            .kill_on_drop(true)
            .output(),
    )
    .await
    .map_err(|_| "it didn't answer within 10 s".to_string())?
    .map_err(|e| format!("can't run {}: {e}", bin.display()))?;
    if out.status.success() {
        return Ok(());
    }
    let said = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    Err(format!("{} ({})", said.trim(), out.status))
}

// ---- copies of binaries

/// Writes `bytes` to `path` through a temp file in the same directory and a rename, so whoever has the old file open
/// (or runs it) keeps it whole.
fn write_atomically(path: &Path, bytes: &[u8], mode: u32) -> std::io::Result<()> {
    let tmp = temp_beside(path);
    let result = (|| {
        std::fs::write(&tmp, bytes)?;
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(mode))?;
        std::fs::rename(&tmp, path)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

fn temp_beside(path: &Path) -> PathBuf {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    path.with_file_name(format!(".{name}.{}.tmp", std::process::id()))
}

/// Copies the binary open as `from` (read with positioned reads, so whoever else reads it isn't disturbed) to `to`:
/// a temp file beside it, then a rename.
pub fn copy_binary(from: &File, to: &Path) -> std::io::Result<()> {
    if let Some(dir) = to.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let len = from.metadata()?.len();
    let mut bytes = vec![0u8; len as usize];
    from.read_exact_at(&mut bytes, 0)?;
    write_atomically(to, &bytes, 0o755)
}

/// Where `cargo install` puts binaries: `$CARGO_INSTALL_ROOT/bin`, `$CARGO_HOME/bin`, `~/.cargo/bin`.
fn install_dirs() -> Vec<PathBuf> {
    let var = |k: &str| {
        std::env::var_os(k)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
    };
    [
        var("CARGO_INSTALL_ROOT").map(|r| r.join("bin")),
        var("CARGO_HOME").map(|h| h.join("bin")),
        var("HOME").map(|h| h.join(".cargo").join("bin")),
    ]
    .into_iter()
    .flatten()
    .collect()
}

/// `exe` when it's an installed copy (it's in one of [`install_dirs`]), else None (a build in a target dir).
pub fn installed_path(exe: &Path) -> Option<PathBuf> {
    let dir = exe.parent()?.canonicalize().ok()?;
    install_dirs()
        .iter()
        .any(|d| d.canonicalize().is_ok_and(|d| d == dir))
        .then(|| exe.to_path_buf())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::project::Project;

    fn scratch(name: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "gmode-upgrade-{name}-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir.canonicalize().unwrap()
    }

    fn write(root: &Path, files: &[(&str, &str)]) {
        for (rel, text) in files {
            let p = root.join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, text).unwrap();
        }
    }

    #[test]
    fn the_handover_round_trips() {
        let dir = scratch("handover");
        let path = dir.join(HANDOVER_FILE);
        let h = Handover {
            format: FORMAT,
            listener_fd: 9,
            port: 50123,
            from_version: "0.1.3".into(),
            to_version: Some("0.1.4".into()),
            rollback: Some(prev_bin(&dir)),
            failed: None,
            installed: Some("/home/u/.cargo/bin/gmode".into()),
            transcript: vec![
                Entry::User {
                    text: "make it pink".into(),
                    image: true,
                },
                Entry::Status {
                    text: "restarted 0.1.2 → 0.1.3".into(),
                },
            ],
            queue: vec![
                serde_json::json!({"type": "user", "message": {"content": [{"type": "text", "text": "next"}]}}),
            ],
            session_id: Some("s-1".into()),
            cost_usd: Some(0.0123),
            game: Some(GameHandover {
                pid: 4242,
                generation: 7,
            }),
            next_gen: 9,
            game_version: Some("0.1.3".into()),
            last_exit: None,
            client_hash: Some("00ff".into()),
            usage: Some(Usage {
                stale: true,
                note: Some("off".into()),
                ..Usage::default()
            }),
            beads: Some(BeadList::default()),
            context: {
                let mut m = context::Meter::default();
                m.message("claude-a", 1200);
                m
            },
        };
        h.write(&path).unwrap();
        assert_eq!(Handover::read(&path).unwrap(), h);
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "only the user reads it");
        assert!(
            check(&path).unwrap().contains(
                "can take over from 0.1.3 (port 50123, 2 transcript lines, game pid 4242)"
            )
        );
        // a format this gmode doesn't know, or garbage, is refused (the switch doesn't happen)
        std::fs::write(&path, r#"{"format": 2, "port": 1}"#).unwrap();
        assert!(Handover::read(&path).unwrap_err().contains("format 2"));
        std::fs::write(&path, "nope").unwrap();
        assert!(check(&path).unwrap_err().contains("can't parse"));
        // fields a newer gmode adds or an older one lacks don't stop it
        std::fs::write(&path, r#"{"format": 1, "port": 7, "something_new": true}"#).unwrap();
        assert_eq!(Handover::read(&path).unwrap().port, 7);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn copies_of_binaries_replace_by_rename() {
        let dir = scratch("copy");
        let from = dir.join("from");
        std::fs::write(&from, b"new image").unwrap();
        let to = dir.join("bin/gmode");
        write(&dir, &[("bin/gmode", "old image")]);
        // a reader of the old file (a gmode running from it) keeps its contents
        let old = File::open(&to).unwrap();
        copy_binary(&File::open(&from).unwrap(), &to).unwrap();
        assert_eq!(std::fs::read(&to).unwrap(), b"new image");
        let mut kept = vec![0u8; 9];
        old.read_exact_at(&mut kept, 0).unwrap();
        assert_eq!(kept, b"old image");
        assert_eq!(
            std::fs::metadata(&to).unwrap().permissions().mode() & 0o777,
            0o755
        );
        assert!(
            std::fs::read_dir(dir.join("bin")).unwrap().count() == 1,
            "no temp file left"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_installed_copy_is_one_in_a_cargo_bin_dir() {
        let home = std::env::var_os("HOME").map(PathBuf::from).unwrap();
        let cargo_bin = home.join(".cargo/bin");
        if cargo_bin.is_dir() {
            assert_eq!(
                installed_path(&cargo_bin.join("gmode")),
                Some(cargo_bin.join("gmode"))
            );
        }
        let dir = scratch("installed");
        assert_eq!(installed_path(&dir.join("target/debug/gmode")), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The source is found from the game: gmode's own workspace (the demo), or the checkout a game outside it
    /// builds gmode's crates from, provided the `gmode` package is there.
    #[test]
    fn picking_the_source_workspace() {
        let pkg = |name: &str, deps: &str| {
            format!(
                "[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n[dependencies]\n{deps}"
            )
        };
        let checkout = scratch("source-gmode");
        write(
            &checkout,
            &[
                (
                    "Cargo.toml",
                    "[workspace]\nresolver = \"2\"\nmembers = [\"crates/*\"]\n",
                ),
                ("crates/gmode-console/Cargo.toml", &pkg("gmode-console", "")),
                ("crates/gmode-console/src/main.rs", "fn main() {}\n"),
                ("crates/gmode-client/Cargo.toml", &pkg("gmode-client", "")),
                ("crates/gmode-client/src/lib.rs", ""),
                (
                    "crates/gmode-fake/Cargo.toml",
                    &pkg(
                        "gmode-fake",
                        "gmode-client = { path = \"../gmode-client\" }\n",
                    ),
                ),
                ("crates/gmode-fake/src/lib.rs", ""),
                ("crates/gmode-fake/gmode-prompt.md", "Fake.\n"),
            ],
        );
        let game = scratch("source-game");
        write(
            &game,
            &[
                (
                    "Cargo.toml",
                    &pkg(
                        "game",
                        &format!(
                            "gmode-fake = {{ path = \"{}\" }}\n",
                            checkout.join("crates/gmode-fake").display()
                        ),
                    ),
                ),
                ("src/main.rs", "fn main() {}\n"),
            ],
        );
        // a game outside the checkout: the checkout, with its own target dir
        let s = source(&Project::discover(&game).unwrap()).unwrap();
        assert_eq!(
            s,
            Source {
                root: checkout.clone(),
                target_dir: checkout.join("target"),
                inside: false
            }
        );
        assert_eq!(s.bin(), checkout.join("target/debug/gmode"));
        // the demo in the checkout itself: the same workspace, inside
        write(
            &checkout,
            &[
                (
                    "crates/demo/Cargo.toml",
                    &pkg("demo", "gmode-fake = { path = \"../gmode-fake\" }\n"),
                ),
                ("crates/demo/src/main.rs", "fn main() {}\n"),
            ],
        );
        let s = source(&Project::discover(&checkout).unwrap()).unwrap();
        assert!(s.inside && s.root == checkout);
        // console crates without the supervisor: no gmode to build
        std::fs::remove_dir_all(checkout.join("crates/gmode-console")).unwrap();
        std::fs::remove_dir_all(checkout.join("crates/demo")).unwrap();
        let err = source(&Project::discover(&game).unwrap()).unwrap_err();
        assert!(err.contains("not the `gmode-console` package"), "{err}");
        // a game that doesn't build gmode's crates at all
        let lone = scratch("source-lone");
        write(
            &lone,
            &[
                ("Cargo.toml", &pkg("lone", "")),
                ("src/main.rs", "fn main() {}\n"),
            ],
        );
        let err = source(&Project::discover(&lone).unwrap()).unwrap_err();
        assert!(err.contains("can't tell where gmode's source is"), "{err}");
        for d in [&checkout, &game, &lone] {
            let _ = std::fs::remove_dir_all(d);
        }
    }
}
