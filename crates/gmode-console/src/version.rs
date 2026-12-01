//! The game's version: the `version` in its package's Cargo.toml, major.mid.minor. Every build gmode makes (the
//! startup build, `gmode restart`, F5) bumps the patch when the game's sources changed since the last successful
//! build, so each build that ships gets exactly one number. A version that isn't the one last built was set by hand
//! (a mid or major bump, such as 0.2.0) and is built as it is. `.gmode/build.json` keeps the last successful build's
//! source hash (per game, for workspaces with several) and version.
//!
//! A game that inherits its version from the workspace (`version.workspace = true`) has it in the root Cargo.toml's
//! `[workspace.package]`: that's the one bumped, and every member that inherits it moves with it (gmode's own crates
//! and its demo share one version this way).
//!
//! The hash covers what the game build is made of ([`Sources`]): the game package's directory, its path dependencies
//! inside the workspace root and any watched directories (without `target` and hidden files such as `.git` and
//! `.gmode`), and the root `Cargo.toml` and `Cargo.lock`. The version line, and the Cargo.lock versions of the
//! packages that carry it, are left out of it, so the bump itself isn't a change.

use crate::project::{self, Project};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// In `.gmode/`.
const RECORD: &str = "build.json";

/// What the game build is made of, relative to the workspace root with `/` separators.
#[derive(Debug, Clone, PartialEq)]
pub struct Sources {
    pub root: PathBuf,
    /// The game's package: its hash is its own in the record, though the version may be shared.
    pub package: String,
    /// The Cargo.toml holding the game's version: its own, or the root one when it inherits the workspace's.
    pub manifest: String,
    /// The table there whose `version` it is: `package`, or `workspace.package`.
    pub table: String,
    /// The packages that carry that version, by name, for their Cargo.lock entries: the game, or every member that
    /// inherits the workspace's version.
    pub packages: Vec<String>,
    /// The directories hashed ("" is the root), besides the root manifest and lock file.
    pub dirs: Vec<String>,
    /// Directories not to go into: the target directory when it's inside the root.
    pub skip: Vec<String>,
}

impl Sources {
    pub fn of(p: &Project) -> Sources {
        let home = &p.version_home;
        Sources {
            root: p.root.clone(),
            package: p.package.clone(),
            manifest: p.rel(&home.manifest).unwrap_or_else(|| "Cargo.toml".into()),
            table: home.table.clone(),
            packages: home.packages.clone(),
            dirs: p.sources.iter().filter_map(|d| p.rel(d)).collect(),
            skip: project::rel(&p.root, &p.target_dir).into_iter().collect(),
        }
    }

    /// The record's key: where the version is set, so the games that share a version share its last-built number.
    fn home_key(&self) -> String {
        format!("{}[{}]", self.manifest, self.table)
    }

    fn manifest_path(&self) -> PathBuf {
        self.root.join(&self.manifest)
    }
}

/// The last successful build of one game.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Record {
    pub hash: String,
    pub version: String,
}

/// What `.gmode/build.json` keeps for one version home: the version last built (shared by every game that inherits
/// it) and each game's own source hash at its last build.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
struct Home {
    version: String,
    hashes: BTreeMap<String, String>,
}

/// The file. A workspace with several games (gmode's two demos) shares `.gmode/`, so the record is per version
/// home and per game: switching games neither sees the other's hash as a change (a spurious bump) nor loses its
/// own. The older format, one `{hash, version}` for the only game, is adopted by the first game that asks.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
struct Records {
    homes: BTreeMap<String, Home>,
}

fn read_records(dir: &Path) -> Records {
    let Ok(text) = std::fs::read_to_string(dir.join(RECORD)) else {
        return Records::default();
    };
    serde_json::from_str(&text).unwrap_or_default()
}

/// What a build does about the version.
#[derive(Debug, Clone, PartialEq)]
pub enum Plan {
    /// No build recorded yet: build the version as it is and remember it.
    First { version: String },
    /// Nothing changed since the last successful build.
    Unchanged { version: String },
    /// The sources changed: `from` is bumped to `to` in the manifest before the build.
    Bump { from: String, to: String },
    /// The version isn't the one last built: set by hand, so it's built as it is.
    HandSet { from: String, to: String },
    /// The sources changed but the version isn't major.mid.minor, so there's no patch to bump.
    Kept { version: String },
    /// The manifest has no version gmode can read (no manifest, or a version it can't find).
    Unversioned,
}

impl Plan {
    /// Decides from the manifest's `version`, the sources' `hash` and the last successful build.
    pub fn decide(version: Option<&str>, hash: &str, last: Option<&Record>) -> Plan {
        let Some(v) = version else {
            return Plan::Unversioned;
        };
        let v = v.to_string();
        match last {
            None => Plan::First { version: v },
            Some(r) if r.version != v => Plan::HandSet {
                from: r.version.clone(),
                to: v,
            },
            Some(r) if r.hash == hash => Plan::Unchanged { version: v },
            Some(_) => match bump_patch(&v) {
                Some(to) => Plan::Bump { from: v, to },
                None => Plan::Kept { version: v },
            },
        }
    }

    /// The version this build gets.
    pub fn version(&self) -> Option<&str> {
        match self {
            Plan::First { version } | Plan::Unchanged { version } | Plan::Kept { version } => {
                Some(version)
            }
            Plan::Bump { to, .. } | Plan::HandSet { to, .. } => Some(to),
            Plan::Unversioned => None,
        }
    }

    /// [`Plan::restarted`], for a game that ran `running` before: a build that changed nothing since the last one
    /// can still be a new version for the game (gmode's upgrade, in its own workspace, records a build of the
    /// supervisor without restarting the game).
    pub fn restarted_from(&self, running: Option<&str>) -> String {
        match (self, running) {
            (Plan::Unchanged { version }, Some(r)) if r != version => {
                format!("restarted {r} → {version}")
            }
            _ => self.restarted(),
        }
    }

    /// What a restart says once the new game runs: `restarted 0.1.4 → 0.1.5`, `restarted 0.1.5 (no changes)`.
    pub fn restarted(&self) -> String {
        match self {
            Plan::First { version } => format!("restarted {version} (first build)"),
            Plan::Unchanged { version } => format!("restarted {version} (no changes)"),
            Plan::Bump { from, to } => format!("restarted {from} → {to}"),
            Plan::HandSet { from, to } => format!("restarted {from} → {to} (set by hand)"),
            Plan::Kept { version } => format!("restarted {version}"),
            Plan::Unversioned => "restarted".into(),
        }
    }
}

/// Before a build: decides the plan and, for a bump, writes the new version into the manifest. Blocking file I/O.
pub fn prepare(src: &Sources, dir: &Path) -> Result<Plan, String> {
    let path = src.manifest_path();
    let Ok(text) = std::fs::read_to_string(&path) else {
        return Ok(Plan::Unversioned);
    };
    let hash = source_hash(src).map_err(|e| format!("can't hash the game's sources: {e}"))?;
    let plan = Plan::decide(
        manifest_version(&text, &src.table).as_deref(),
        &hash,
        read_record(src, dir).as_ref(),
    );
    if let Plan::Bump { to, .. } = &plan {
        let bumped =
            set_manifest_version(&text, &src.table, to).expect("the version was read from it");
        std::fs::write(&path, bumped).map_err(|e| format!("can't write {}: {e}", src.manifest))?;
    }
    Ok(plan)
}

/// After a failed build: puts back the version a bump replaced, in the manifest and (where cargo already wrote the
/// new one) Cargo.lock, so the next attempt bumps from the same base.
pub fn undo(src: &Sources, plan: &Plan) -> Result<(), String> {
    let Plan::Bump { from, to } = plan else {
        return Ok(());
    };
    let path = src.manifest_path();
    let m = &src.manifest;
    let text = std::fs::read_to_string(&path).map_err(|e| format!("can't read {m}: {e}"))?;
    if manifest_version(&text, &src.table).as_deref() == Some(to.as_str())
        && let Some(back) = set_manifest_version(&text, &src.table, from)
    {
        std::fs::write(&path, back).map_err(|e| format!("can't write {m}: {e}"))?;
    }
    let lock = src.root.join("Cargo.lock");
    if let Ok(text) = std::fs::read_to_string(&lock) {
        let mut back = text.clone();
        for p in &src.packages {
            if lock_version(&back, p).as_deref() == Some(to.as_str())
                && let Some(b) = set_lock_version(&back, p, from)
            {
                back = b;
            }
        }
        if back != text {
            std::fs::write(&lock, back).map_err(|e| format!("can't write Cargo.lock: {e}"))?;
        }
    }
    Ok(())
}

/// After a successful build: remembers the sources' hash (as the build left them: cargo may have updated
/// Cargo.lock) and the version built.
pub fn built(src: &Sources, dir: &Path, plan: &Plan) -> Result<(), String> {
    let Some(version) = plan.version() else {
        return Ok(());
    };
    let hash = source_hash(src).map_err(|e| format!("can't hash the game's sources: {e}"))?;
    let mut records = read_records(dir);
    let home = records.homes.entry(src.home_key()).or_default();
    home.version = version.to_string();
    home.hashes.insert(src.package.clone(), hash);
    let json = serde_json::to_string_pretty(&records).expect("a record serialises");
    std::fs::write(dir.join(RECORD), json).map_err(|e| format!("can't write {RECORD}: {e}"))
}

/// The game's last successful build: its own hash, with the version last built at its version home. None when this
/// game was never built here (its first build is built as it is, whatever the other games did).
pub fn read_record(src: &Sources, dir: &Path) -> Option<Record> {
    let text = std::fs::read_to_string(dir.join(RECORD)).ok()?;
    if let Ok(old) = serde_json::from_str::<Record>(&text) {
        return Some(old);
    }
    let records: Records = serde_json::from_str(&text).ok()?;
    let home = records.homes.get(&src.home_key())?;
    Some(Record {
        hash: home.hashes.get(&src.package)?.clone(),
        version: home.version.clone(),
    })
}

/// `0.1.4` → `0.1.5`; None for anything but three numbers.
pub fn bump_patch(v: &str) -> Option<String> {
    let parts: Vec<u64> = v
        .split('.')
        .map(|p| p.parse().ok())
        .collect::<Option<_>>()?;
    match parts[..] {
        [major, mid, minor] => Some(format!("{major}.{mid}.{}", minor + 1)),
        _ => None,
    }
}

/// The byte range of the quoted value of `version = "..."` in a manifest's `[<table>]` (`package`,
/// `workspace.package`).
fn manifest_version_span(text: &str, table: &str) -> Option<(usize, usize)> {
    let header = format!("[{table}]");
    let mut offset = 0;
    let mut in_package = false;
    for line in text.split_inclusive('\n') {
        let start = offset;
        offset += line.len();
        let t = line.trim();
        if t.starts_with('[') {
            in_package = t == header;
            continue;
        }
        if in_package && let Some(span) = quoted_value(line, "version") {
            return Some((start + span.0, start + span.1));
        }
    }
    None
}

/// For a line `key = "value"`, the byte range of `value` in the line.
fn quoted_value(line: &str, key: &str) -> Option<(usize, usize)> {
    let after_key = line.trim_start().strip_prefix(key)?;
    let after_eq = after_key.trim_start().strip_prefix('=')?;
    let value = after_eq.trim_start().strip_prefix('"')?;
    let start = line.len() - value.len();
    let end = start + value.find('"')?;
    Some((start, end))
}

/// The `version` in a manifest's `[<table>]` (`package`, `workspace.package`).
pub fn manifest_version(text: &str, table: &str) -> Option<String> {
    manifest_version_span(text, table).map(|(a, b)| text[a..b].to_string())
}

/// The manifest with its `[<table>]` version set to `v`.
pub fn set_manifest_version(text: &str, table: &str, v: &str) -> Option<String> {
    let (a, b) = manifest_version_span(text, table)?;
    Some(format!("{}{v}{}", &text[..a], &text[b..]))
}

/// The byte range of package `name`'s version in a Cargo.lock.
fn lock_version_span(text: &str, name: &str) -> Option<(usize, usize)> {
    let mut offset = 0;
    let mut in_package = false;
    let mut named = false;
    for line in text.split_inclusive('\n') {
        let start = offset;
        offset += line.len();
        let t = line.trim();
        if t.starts_with('[') {
            in_package = t == "[[package]]";
            named = false;
            continue;
        }
        if !in_package {
            continue;
        }
        if let Some((a, b)) = quoted_value(line, "name") {
            named = &line[a..b] == name;
        } else if named && let Some((a, b)) = quoted_value(line, "version") {
            return Some((start + a, start + b));
        }
    }
    None
}

pub fn lock_version(text: &str, name: &str) -> Option<String> {
    lock_version_span(text, name).map(|(a, b)| text[a..b].to_string())
}

pub fn set_lock_version(text: &str, name: &str, v: &str) -> Option<String> {
    let (a, b) = lock_version_span(text, name)?;
    Some(format!("{}{v}{}", &text[..a], &text[b..]))
}

/// The hash of the game build's sources, as 16 hex digits (FNV-1a 64, stable across Rust versions). Files are
/// taken in path order, each once; the version is left out of the manifest holding it and of Cargo.lock.
pub fn source_hash(src: &Sources) -> std::io::Result<String> {
    let root = &src.root;
    let mut files: Vec<String> = Vec::new();
    for dir in &src.dirs {
        collect(root, dir, &src.skip, &mut files)?;
    }
    for f in ["Cargo.toml", "Cargo.lock"] {
        if root.join(f).is_file() {
            files.push(f.to_string());
        }
    }
    files.sort();
    files.dedup();
    let mut h = Fnv::default();
    for rel in &files {
        let bytes = std::fs::read(root.join(rel))?;
        let normalised = if *rel == src.manifest {
            let text = String::from_utf8_lossy(&bytes);
            set_manifest_version(&text, &src.table, "").unwrap_or_else(|| text.into_owned())
        } else if rel == "Cargo.lock" {
            let mut text = String::from_utf8_lossy(&bytes).into_owned();
            for p in &src.packages {
                if let Some(t) = set_lock_version(&text, p, "") {
                    text = t;
                }
            }
            text
        } else {
            h.write(rel.as_bytes());
            h.write(&[0]);
            h.write(&bytes);
            h.write(&[0]);
            continue;
        };
        h.write(rel.as_bytes());
        h.write(&[0]);
        h.write(normalised.as_bytes());
        h.write(&[0]);
    }
    Ok(format!("{:016x}", h.0))
}

/// A hash of the files in `dirs` (each walked as [`source_hash`] walks a directory), as 16 hex digits: what the
/// running game's protocol and console crates were built from, to tell whether a new gmode needs a new game.
pub fn dirs_hash(dirs: &[PathBuf]) -> std::io::Result<String> {
    let mut h = Fnv::default();
    for dir in dirs {
        let mut files = Vec::new();
        collect(dir, "", &[], &mut files)?;
        files.sort();
        h.write(dir.to_string_lossy().as_bytes());
        h.write(&[0]);
        for rel in files {
            h.write(rel.as_bytes());
            h.write(&[0]);
            h.write(&std::fs::read(dir.join(&rel))?);
            h.write(&[0]);
        }
    }
    Ok(format!("{:016x}", h.0))
}

/// The files under `root/rel` ("" is the root), as paths relative to `root` with `/` separators, without `target`
/// directories, the `skip` ones, or hidden files and directories (`.git`, `.gmode`, `.beads`, Finder's `.DS_Store`).
fn collect(root: &Path, rel: &str, skip: &[String], out: &mut Vec<String>) -> std::io::Result<()> {
    let dir = root.join(rel);
    let entries = match std::fs::read_dir(&dir) {
        Ok(e) => e,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    for entry in entries {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') {
            continue;
        }
        let path = if rel.is_empty() {
            name.clone()
        } else {
            format!("{rel}/{name}")
        };
        let meta = std::fs::metadata(entry.path())?;
        if meta.is_dir() {
            if name != "target" && !skip.contains(&path) {
                collect(root, &path, skip, out)?;
            }
        } else {
            out.push(path);
        }
    }
    Ok(())
}

struct Fnv(u64);

impl Default for Fnv {
    fn default() -> Self {
        Fnv(0xcbf2_9ce4_8422_2325)
    }
}

impl Fnv {
    fn write(&mut self, bytes: &[u8]) {
        for b in bytes {
            self.0 ^= u64::from(*b);
            self.0 = self.0.wrapping_mul(0x0100_0000_01b3);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MANIFEST_TEXT: &str = "[package]\nname = \"game\"\nversion = \"0.1.4\"\nedition = \"2024\"\n\n[dependencies]\nserde = { version = \"1\" }\n";
    const LOCK_TEXT: &str = "version = 4\n\n[[package]]\nname = \"fnv\"\nversion = \"1.0.7\"\n\n[[package]]\nname = \"game\"\nversion = \"0.1.4\"\ndependencies = [\n \"protocol\",\n]\n\n[[package]]\nname = \"protocol\"\nversion = \"0.1.0\"\n";
    const MANIFEST: &str = "crates/game/Cargo.toml";

    /// A scratch workspace with a game and a protocol crate it depends on.
    fn workspace(name: &str) -> Sources {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "gmode-version-{name}-{}-{nanos}",
            std::process::id()
        ));
        for d in ["crates/game/src", "crates/protocol/src", ".gmode"] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        let w = |p: &str, s: &str| std::fs::write(root.join(p), s).unwrap();
        w(
            "Cargo.toml",
            "[workspace]\nmembers = [\"crates/game\", \"crates/protocol\"]\n",
        );
        w("Cargo.lock", LOCK_TEXT);
        w(MANIFEST, MANIFEST_TEXT);
        w("crates/game/src/main.rs", "fn main() {}\n");
        w(
            "crates/protocol/Cargo.toml",
            "[package]\nname = \"protocol\"\nversion = \"0.1.0\"\n",
        );
        w("crates/protocol/src/lib.rs", "pub fn x() {}\n");
        Sources {
            root,
            package: "game".into(),
            manifest: MANIFEST.into(),
            table: "package".into(),
            packages: vec!["game".into()],
            dirs: vec!["crates/game".into(), "crates/protocol".into()],
            skip: vec![],
        }
    }

    fn write(root: &Path, rel: &str, text: &str) {
        std::fs::write(root.join(rel), text).unwrap();
    }

    fn read(root: &Path, rel: &str) -> String {
        std::fs::read_to_string(root.join(rel)).unwrap()
    }

    #[test]
    fn reads_and_sets_the_package_version_only() {
        assert_eq!(
            manifest_version(MANIFEST_TEXT, "package").as_deref(),
            Some("0.1.4")
        );
        let set = set_manifest_version(MANIFEST_TEXT, "package", "0.1.5").unwrap();
        assert_eq!(set, MANIFEST_TEXT.replace("0.1.4", "0.1.5"));
        assert!(set.contains("serde = { version = \"1\" }"), "{set}");
        assert_eq!(
            manifest_version(
                "[package]\nname = \"g\"\nversion.workspace = true\n",
                "package"
            ),
            None
        );
        assert_eq!(
            manifest_version(
                "[dependencies]\nversion = \"9\"\n[package]\n  version   =   \"2.0.0\"  # hi\n",
                "package"
            )
            .as_deref(),
            Some("2.0.0")
        );
        assert_eq!(lock_version(LOCK_TEXT, "game").as_deref(), Some("0.1.4"));
        assert_eq!(lock_version(LOCK_TEXT, "fnv").as_deref(), Some("1.0.7"));
        assert_eq!(lock_version(LOCK_TEXT, "nope"), None);
        let lock = set_lock_version(LOCK_TEXT, "game", "0.1.5").unwrap();
        assert_eq!(lock, LOCK_TEXT.replace("\"0.1.4\"", "\"0.1.5\""));
    }

    #[test]
    fn bumps_the_patch() {
        assert_eq!(bump_patch("0.1.4").as_deref(), Some("0.1.5"));
        assert_eq!(bump_patch("1.9.99").as_deref(), Some("1.9.100"));
        for bad in ["0.1", "0.1.4-dev", "x.y.z", "", "1.2.3.4"] {
            assert_eq!(bump_patch(bad), None, "{bad}");
        }
    }

    #[test]
    fn the_hash_ignores_the_version_line_target_and_finder_files() {
        let src = workspace("hash");
        let root = src.root.clone();
        let before = source_hash(&src).unwrap();
        // the bump itself: the manifest's version line and the lock's game version
        write(&root, MANIFEST, &MANIFEST_TEXT.replace("0.1.4", "0.1.5"));
        write(
            &root,
            "Cargo.lock",
            &set_lock_version(LOCK_TEXT, "game", "0.1.5").unwrap(),
        );
        std::fs::create_dir_all(root.join("crates/game/target/debug")).unwrap();
        write(&root, "crates/game/target/debug/game", "binary");
        write(&root, "crates/game/.DS_Store", "finder");
        assert_eq!(source_hash(&src).unwrap(), before);
        // anything else in the game, the protocol, the root manifest or the lock counts
        for (rel, text) in [
            ("crates/game/src/main.rs", "fn main() { println!(); }\n"),
            ("crates/protocol/src/lib.rs", "pub fn y() {}\n"),
            ("Cargo.toml", "[workspace]\nmembers = []\n"),
            ("Cargo.lock", &LOCK_TEXT.replace("1.0.7", "1.0.8")),
            (
                MANIFEST,
                &MANIFEST_TEXT.replace("edition = \"2024\"", "edition = \"2021\""),
            ),
        ] {
            let old = read(&root, rel);
            let h0 = source_hash(&src).unwrap();
            write(&root, rel, text);
            assert_ne!(source_hash(&src).unwrap(), h0, "{rel}");
            write(&root, rel, &old);
            assert_eq!(source_hash(&src).unwrap(), h0, "{rel} restored");
        }
        write(&root, "crates/game/src/new.rs", "");
        assert_ne!(source_hash(&src).unwrap(), before, "a new file counts");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn plans() {
        let last = Record {
            hash: "h1".into(),
            version: "0.1.4".into(),
        };
        assert_eq!(
            Plan::decide(Some("0.1.4"), "h2", Some(&last)),
            Plan::Bump {
                from: "0.1.4".into(),
                to: "0.1.5".into()
            }
        );
        assert_eq!(
            Plan::decide(Some("0.1.4"), "h1", Some(&last)),
            Plan::Unchanged {
                version: "0.1.4".into()
            }
        );
        // set by hand: built as it is, changed sources or not
        for hash in ["h1", "h2"] {
            assert_eq!(
                Plan::decide(Some("0.2.0"), hash, Some(&last)),
                Plan::HandSet {
                    from: "0.1.4".into(),
                    to: "0.2.0".into()
                }
            );
        }
        assert_eq!(
            Plan::decide(Some("0.1.4"), "h2", None),
            Plan::First {
                version: "0.1.4".into()
            }
        );
        assert_eq!(Plan::decide(None, "h2", Some(&last)), Plan::Unversioned);
        let dev = Record {
            hash: "h1".into(),
            version: "0.1.4-dev".into(),
        };
        assert_eq!(
            Plan::decide(Some("0.1.4-dev"), "h2", Some(&dev)),
            Plan::Kept {
                version: "0.1.4-dev".into()
            }
        );
        let says = |p: Plan| p.restarted();
        assert_eq!(
            says(Plan::decide(Some("0.1.4"), "h2", Some(&last))),
            "restarted 0.1.4 → 0.1.5"
        );
        assert_eq!(
            says(Plan::decide(
                Some("0.1.5"),
                "h1",
                Some(&Record {
                    hash: "h1".into(),
                    version: "0.1.5".into()
                })
            )),
            "restarted 0.1.5 (no changes)"
        );
        assert_eq!(
            says(Plan::decide(Some("0.2.0"), "h1", Some(&last))),
            "restarted 0.1.4 → 0.2.0 (set by hand)"
        );
        // unchanged since the last build, but the game ran an older one (an upgrade recorded the build)
        let unchanged = Plan::Unchanged {
            version: "0.1.5".into(),
        };
        assert_eq!(
            unchanged.restarted_from(Some("0.1.4")),
            "restarted 0.1.4 → 0.1.5"
        );
        assert_eq!(
            unchanged.restarted_from(Some("0.1.5")),
            "restarted 0.1.5 (no changes)"
        );
        assert_eq!(
            unchanged.restarted_from(None),
            "restarted 0.1.5 (no changes)"
        );
    }

    #[test]
    fn a_build_bumps_changed_sources_once_and_a_failed_one_puts_the_version_back() {
        let src = workspace("flow");
        let root = src.root.clone();
        let dir = root.join(".gmode");
        // the first build is recorded as it is
        let first = prepare(&src, &dir).unwrap();
        assert_eq!(
            first,
            Plan::First {
                version: "0.1.4".into()
            }
        );
        built(&src, &dir, &first).unwrap();
        assert_eq!(read_record(&src, &dir).unwrap().version, "0.1.4");
        // nothing changed: no bump
        let same = prepare(&src, &dir).unwrap();
        assert_eq!(
            same,
            Plan::Unchanged {
                version: "0.1.4".into()
            }
        );
        assert_eq!(
            manifest_version(&read(&root, MANIFEST), "package").as_deref(),
            Some("0.1.4")
        );
        // a change: bumped in the manifest before the build
        write(&root, "crates/game/src/main.rs", "fn main() { broken }\n");
        let bump = prepare(&src, &dir).unwrap();
        assert_eq!(
            bump,
            Plan::Bump {
                from: "0.1.4".into(),
                to: "0.1.5".into()
            }
        );
        assert_eq!(
            manifest_version(&read(&root, MANIFEST), "package").as_deref(),
            Some("0.1.5")
        );
        // the build failed after cargo wrote the new version to the lock: both go back
        write(
            &root,
            "Cargo.lock",
            &set_lock_version(LOCK_TEXT, "game", "0.1.5").unwrap(),
        );
        undo(&src, &bump).unwrap();
        assert_eq!(read(&root, MANIFEST), MANIFEST_TEXT);
        assert_eq!(read(&root, "Cargo.lock"), LOCK_TEXT);
        assert_eq!(
            read_record(&src, &dir).unwrap().version,
            "0.1.4",
            "the record is the last good build"
        );
        // the fix bumps from the same base, and the build that works is recorded
        write(&root, "crates/game/src/main.rs", "fn main() { fixed() }\n");
        let fixed = prepare(&src, &dir).unwrap();
        assert_eq!(
            fixed,
            Plan::Bump {
                from: "0.1.4".into(),
                to: "0.1.5".into()
            }
        );
        built(&src, &dir, &fixed).unwrap();
        assert_eq!(
            read_record(&src, &dir).unwrap(),
            Record {
                hash: source_hash(&src).unwrap(),
                version: "0.1.5".into()
            }
        );
        assert_eq!(
            prepare(&src, &dir).unwrap(),
            Plan::Unchanged {
                version: "0.1.5".into()
            }
        );
        // a hand-set version isn't bumped, even with changes
        write(&root, MANIFEST, &MANIFEST_TEXT.replace("0.1.4", "0.2.0"));
        write(&root, "crates/game/src/main.rs", "fn main() { more() }\n");
        let hand = prepare(&src, &dir).unwrap();
        assert_eq!(
            hand,
            Plan::HandSet {
                from: "0.1.5".into(),
                to: "0.2.0".into()
            }
        );
        assert_eq!(
            manifest_version(&read(&root, MANIFEST), "package").as_deref(),
            Some("0.2.0")
        );
        undo(&src, &hand).unwrap();
        assert_eq!(
            manifest_version(&read(&root, MANIFEST), "package").as_deref(),
            Some("0.2.0"),
            "only a bump is undone"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A workspace whose members inherit `[workspace.package] version`, like gmode's crates and its demo.
    #[test]
    fn an_inherited_version_is_bumped_in_the_root_for_every_member() {
        let src = workspace("inherited");
        let root = src.root.clone();
        let dir = root.join(".gmode");
        let root_manifest = "[workspace]\nmembers = [\"crates/game\", \"crates/protocol\"]\n\n[workspace.package]\nversion = \"0.1.4\"\nedition = \"2024\"\n\n[workspace.dependencies]\nprotocol = { path = \"crates/protocol\", version = \"0.1.0\" }\n";
        let lock = LOCK_TEXT.replace(
            "name = \"protocol\"\nversion = \"0.1.0\"",
            "name = \"protocol\"\nversion = \"0.1.4\"",
        );
        write(&root, "Cargo.toml", root_manifest);
        write(&root, "Cargo.lock", &lock);
        write(
            &root,
            MANIFEST,
            "[package]\nname = \"game\"\nversion.workspace = true\nedition.workspace = true\n",
        );
        write(
            &root,
            "crates/protocol/Cargo.toml",
            "[package]\nname = \"protocol\"\nversion = { workspace = true }\n",
        );
        let src = Sources {
            manifest: "Cargo.toml".into(),
            table: "workspace.package".into(),
            packages: vec!["game".into(), "protocol".into()],
            ..src
        };
        assert_eq!(
            manifest_version(root_manifest, "workspace.package").as_deref(),
            Some("0.1.4")
        );
        assert_eq!(manifest_version(root_manifest, "package"), None);

        let first = prepare(&src, &dir).unwrap();
        assert_eq!(
            first,
            Plan::First {
                version: "0.1.4".into()
            }
        );
        built(&src, &dir, &first).unwrap();
        // a change to any member bumps the root's version; the members' manifests don't change
        write(&root, "crates/protocol/src/lib.rs", "pub fn changed() {}\n");
        let bump = prepare(&src, &dir).unwrap();
        assert_eq!(
            bump,
            Plan::Bump {
                from: "0.1.4".into(),
                to: "0.1.5".into()
            }
        );
        assert_eq!(
            read(&root, "Cargo.toml"),
            root_manifest.replace("version = \"0.1.4\"", "version = \"0.1.5\""),
            "only [workspace.package] version; the dependency's requirement stays"
        );
        assert!(read(&root, MANIFEST).contains("version.workspace = true"));
        // cargo moves every inheriting member's lock entry; the bump itself isn't a change
        let moved = lock.replace("\"0.1.4\"", "\"0.1.5\"");
        write(&root, "Cargo.lock", &moved);
        let hash = source_hash(&src).unwrap();
        write(&root, "Cargo.toml", root_manifest);
        write(&root, "Cargo.lock", &lock);
        assert_eq!(source_hash(&src).unwrap(), hash);
        // a failed build puts the root's version and both lock entries back
        write(
            &root,
            "Cargo.toml",
            &root_manifest.replace("version = \"0.1.4\"", "version = \"0.1.5\""),
        );
        write(&root, "Cargo.lock", &moved);
        undo(&src, &bump).unwrap();
        assert_eq!(read(&root, "Cargo.toml"), root_manifest);
        assert_eq!(read(&root, "Cargo.lock"), lock);
        // the next build that works is recorded at the bumped version
        let again = prepare(&src, &dir).unwrap();
        built(&src, &dir, &again).unwrap();
        assert_eq!(read_record(&src, &dir).unwrap().version, "0.1.5");

        // a second game sharing the version and `.gmode/`: its first build is as it is, and switching between the
        // two never bumps or "sets by hand" the version for a change the game didn't see
        let other = Sources {
            package: "other".into(),
            dirs: vec!["crates/protocol".into()],
            ..src.clone()
        };
        assert_eq!(read_record(&other, &dir), None);
        let first = prepare(&other, &dir).unwrap();
        assert_eq!(
            first,
            Plan::First {
                version: "0.1.5".into()
            }
        );
        built(&other, &dir, &first).unwrap();
        assert_eq!(
            prepare(&src, &dir).unwrap(),
            Plan::Unchanged {
                version: "0.1.5".into()
            }
        );
        write(&root, "crates/game/src/main.rs", "fn main() { again() }\n");
        let bump = prepare(&src, &dir).unwrap();
        assert_eq!(
            bump,
            Plan::Bump {
                from: "0.1.5".into(),
                to: "0.1.6".into()
            }
        );
        built(&src, &dir, &bump).unwrap();
        // `other` didn't change, and the shared version it last saw moved on without it
        assert_eq!(
            prepare(&other, &dir).unwrap(),
            Plan::Unchanged {
                version: "0.1.6".into()
            }
        );
        // the older single-game format is adopted as it is
        std::fs::write(
            dir.join("build.json"),
            r#"{"hash":"abc","version":"0.1.6"}"#,
        )
        .unwrap();
        assert_eq!(
            read_record(&other, &dir),
            Some(Record {
                hash: "abc".into(),
                version: "0.1.6".into()
            })
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_game_at_the_root_skips_hidden_files_and_the_target_dir() {
        let src = workspace("root");
        let root = src.root.clone();
        let src = Sources {
            manifest: "Cargo.toml".into(),
            dirs: vec!["".into(), "crates/protocol".into()],
            skip: vec!["build/out".into()],
            ..src
        };
        write(&root, "Cargo.toml", MANIFEST_TEXT);
        let before = source_hash(&src).unwrap();
        // gmode's own files, git's, a target dir anywhere and the configured one don't count
        for (dir, file) in [
            (".gmode", ".gmode/state.json"),
            (".git", ".git/HEAD"),
            ("target/debug", "target/debug/game"),
            ("build/out", "build/out/x.o"),
        ] {
            std::fs::create_dir_all(root.join(dir)).unwrap();
            write(&root, file, "x");
        }
        write(
            &root,
            "Cargo.toml",
            &MANIFEST_TEXT.replace("0.1.4", "0.1.5"),
        );
        assert_eq!(source_hash(&src).unwrap(), before);
        // a file anywhere else under the root does, once, even where two hashed dirs overlap
        write(&root, "crates/protocol/src/lib.rs", "pub fn z() {}\n");
        assert_ne!(source_hash(&src).unwrap(), before);
        let _ = std::fs::remove_dir_all(&root);
    }
}
