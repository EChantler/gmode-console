//! The repo's beads (bd issues) for the game's Beads view: the open list, `bd ready` and the beads closed in the last 7
//! days, run concurrently and grouped as In progress, Ready, Blocked (open but not ready), Deferred and Closed; `bd
//! show` for one bead. bd runs in the repo root with a 15 s timeout; its list is cached for 10 s. Errors come back as
//! one line: "bd: ...", "bd not installed", or [`BeadList::NO_DATABASE`] when the project has no `.beads/` (bd doesn't
//! run then).

use chrono::{DateTime, SecondsFormat, Utc};
use gmode_protocol::{Bead, BeadDep, BeadDetail, BeadGroup, BeadList};
use serde::Deserialize;
use std::collections::HashSet;
use std::path::Path;
use std::process::Stdio;
use std::time::{Duration, Instant};
use tokio::process::Command;

/// How long bd's list is reused.
const CACHE_TTL: Duration = Duration::from_secs(10);
/// How long one bd command may run.
const BD_TIMEOUT: Duration = Duration::from_secs(15);
/// The closed group shows beads closed within this many days.
const CLOSED_DAYS: i64 = 7;

pub const NOT_INSTALLED: &str = "bd not installed";

// ---- bd's output

/// A bead as `bd list --json` prints it; every field is optional so a bd that drops or adds one still parses.
#[derive(Deserialize, Default, Clone, Debug)]
struct RawBead {
    #[serde(default)]
    id: String,
    title: Option<String>,
    status: Option<String>,
    priority: Option<i64>,
    issue_type: Option<String>,
    updated_at: Option<String>,
    closed_at: Option<String>,
    defer_until: Option<String>,
}

#[derive(Deserialize, Default)]
struct RawId {
    #[serde(default)]
    id: String,
}

#[derive(Deserialize, Default, Debug)]
struct RawDep {
    #[serde(default)]
    id: String,
    title: Option<String>,
    status: Option<String>,
    dependency_type: Option<String>,
}

#[derive(Deserialize, Default, Debug)]
struct RawDetail {
    #[serde(default)]
    id: String,
    title: Option<String>,
    status: Option<String>,
    priority: Option<i64>,
    issue_type: Option<String>,
    assignee: Option<String>,
    description: Option<String>,
    design: Option<String>,
    acceptance_criteria: Option<String>,
    notes: Option<String>,
    dependencies: Option<Vec<RawDep>>,
    dependents: Option<Vec<RawDep>>,
}

/// What bd said, before grouping.
#[derive(Debug)]
struct Raw {
    beads: Vec<RawBead>,
    ready: HashSet<String>,
}

fn parse_array<T: for<'de> Deserialize<'de>>(out: &str) -> Result<Vec<T>, String> {
    if out.trim().is_empty() {
        return Ok(Vec::new());
    }
    serde_json::from_str(out).map_err(|e| format!("bd: unexpected output ({e})"))
}

/// The open list, `bd ready`'s and the closed list, at `at`: closed beads only from the last CLOSED_DAYS.
fn parse_list(list: &str, ready: &str, closed: &str, at: DateTime<Utc>) -> Result<Raw, String> {
    let mut beads: Vec<RawBead> = parse_array(list)?;
    let ready: Vec<RawId> = parse_array(ready)?;
    let closed: Vec<RawBead> = parse_array(closed)?;
    let cutoff = at - chrono::Duration::days(CLOSED_DAYS);
    beads.retain(|b| b.status.as_deref() != Some("closed"));
    beads.extend(
        closed
            .into_iter()
            .filter(|b| parse_time(b.closed_at.as_deref()).is_some_and(|t| t >= cutoff)),
    );
    Ok(Raw {
        beads,
        ready: ready.into_iter().map(|r| r.id).collect(),
    })
}

fn parse_time(s: Option<&str>) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(s?)
        .ok()
        .map(|t| t.with_timezone(&Utc))
}

/// The group a bead shows in. `ready` is bd's ready set (open and unblocked).
fn group_of(status: &str, ready: bool, defer_until: Option<&str>, at: DateTime<Utc>) -> BeadGroup {
    match status {
        "closed" => BeadGroup::Closed,
        "in_progress" => BeadGroup::InProgress,
        "deferred" => BeadGroup::Deferred,
        "blocked" => BeadGroup::Blocked,
        _ if ready => BeadGroup::Ready,
        _ if parse_time(defer_until).is_some_and(|t| t > at) => BeadGroup::Deferred,
        _ => BeadGroup::Blocked,
    }
}

fn group_rank(g: BeadGroup) -> usize {
    BeadGroup::ALL
        .iter()
        .position(|x| *x == g)
        .expect("every group is in ALL")
}

/// The beads grouped and sorted: by group, then priority and recency; closed ones newest first.
fn beads_of(raw: &Raw, at: DateTime<Utc>) -> Vec<Bead> {
    let mut beads: Vec<(&RawBead, Bead)> = raw
        .beads
        .iter()
        .map(|b| {
            let status = b.status.clone().unwrap_or_default();
            let bead = Bead {
                group: group_of(
                    &status,
                    raw.ready.contains(&b.id),
                    b.defer_until.as_deref(),
                    at,
                ),
                id: b.id.clone(),
                title: b.title.clone().unwrap_or_default(),
                status,
                priority: b.priority.unwrap_or(2),
                issue_type: b.issue_type.clone().unwrap_or_default(),
            };
            (b, bead)
        })
        .collect();
    beads.sort_by(|(ra, a), (rb, b)| {
        group_rank(a.group).cmp(&group_rank(b.group)).then_with(|| {
            if a.group == BeadGroup::Closed {
                rb.closed_at
                    .cmp(&ra.closed_at)
                    .then_with(|| a.id.cmp(&b.id))
            } else {
                a.priority
                    .cmp(&b.priority)
                    .then_with(|| rb.updated_at.cmp(&ra.updated_at))
                    .then_with(|| a.id.cmp(&b.id))
            }
        })
    });
    beads.into_iter().map(|(_, b)| b).collect()
}

fn dep(d: RawDep) -> BeadDep {
    BeadDep {
        id: d.id,
        title: d.title.unwrap_or_default(),
        status: d.status.unwrap_or_default(),
        kind: d.dependency_type.unwrap_or_default(),
    }
}

fn parse_detail(out: &str) -> Result<BeadDetail, String> {
    let d = parse_array::<RawDetail>(out)?
        .into_iter()
        .next()
        .ok_or_else(|| "bd: not found".to_string())?;
    Ok(BeadDetail {
        id: d.id,
        title: d.title.unwrap_or_default(),
        status: d.status.unwrap_or_default(),
        priority: d.priority.unwrap_or(2),
        issue_type: d.issue_type.unwrap_or_default(),
        assignee: d.assignee.filter(|a| !a.is_empty()),
        description: d.description.unwrap_or_default(),
        design: d.design.unwrap_or_default(),
        acceptance: d.acceptance_criteria.unwrap_or_default(),
        notes: d.notes.unwrap_or_default(),
        dependencies: d
            .dependencies
            .unwrap_or_default()
            .into_iter()
            .map(dep)
            .collect(),
        dependents: d
            .dependents
            .unwrap_or_default()
            .into_iter()
            .map(dep)
            .collect(),
        error: None,
    })
}

// ---- running bd

/// Why a bd run failed.
#[derive(Debug, PartialEq)]
enum BdError {
    NotInstalled,
    TimedOut,
    /// bd ran and failed; the line to show.
    Failed(String),
}

impl std::fmt::Display for BdError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            BdError::NotInstalled => f.write_str(NOT_INSTALLED),
            BdError::TimedOut => f.write_str("bd: timed out"),
            BdError::Failed(m) => f.write_str(m),
        }
    }
}

/// The first line worth showing from a failed command: bd's JSON `{"error": ...}` on stdout when it printed one
/// (stderr may open with a warning or hint), else stderr, else stdout; without a leading "Error: ".
fn first_line(stderr: &str, stdout: &str) -> String {
    let from_json = serde_json::from_str::<serde_json::Value>(stdout.trim())
        .ok()
        .and_then(|v| v.get("error")?.as_str().map(str::to_string));
    let text = from_json
        .filter(|e| !e.trim().is_empty())
        .unwrap_or_else(|| {
            if stderr.trim().is_empty() {
                stdout.to_string()
            } else {
                stderr.to_string()
            }
        });
    let line = text
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("bd failed");
    let line = line
        .strip_prefix("Error: ")
        .or_else(|| line.strip_prefix("error: "))
        .unwrap_or(line);
    format!("bd: {line}")
}

async fn run_bd(bin: &str, dir: &Path, args: &[&str]) -> Result<String, BdError> {
    let mut cmd = Command::new(bin);
    cmd.args(args)
        .current_dir(dir)
        .stdin(Stdio::null())
        .process_group(0)
        .kill_on_drop(true);
    let out = match tokio::time::timeout(BD_TIMEOUT, cmd.output()).await {
        Err(_) => return Err(BdError::TimedOut),
        Ok(Err(e)) if e.kind() == std::io::ErrorKind::NotFound => {
            return Err(BdError::NotInstalled);
        }
        Ok(Err(e)) => return Err(BdError::Failed(format!("bd: can't run it ({e})"))),
        Ok(Ok(o)) => o,
    };
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    } else {
        Err(BdError::Failed(first_line(
            &String::from_utf8_lossy(&out.stderr),
            &String::from_utf8_lossy(&out.stdout),
        )))
    }
}

/// Like [`run_bd`], with a `flag` that only trims bd's output: a bd too old to know it (before 1.3.0) is asked
/// again without it.
async fn run_bd_trimmed(
    bin: &str,
    dir: &Path,
    args: &[&str],
    flag: &str,
) -> Result<String, BdError> {
    match run_bd(bin, dir, args).await {
        Err(BdError::Failed(m)) if m.ends_with(&format!("unknown flag: {flag}")) => {
            let args: Vec<&str> = args.iter().copied().filter(|a| *a != flag).collect();
            run_bd(bin, dir, &args).await
        }
        other => other,
    }
}

async fn fetch(bin: &str, dir: &Path) -> BeadList {
    let at = Utc::now();
    let since =
        (at - chrono::Duration::days(CLOSED_DAYS)).to_rfc3339_opts(SecondsFormat::Secs, true);
    let closed_args = [
        "list",
        "--json",
        "--flat",
        "--brief",
        "-n",
        "0",
        "--status",
        "closed",
        "--closed-after",
        &since,
    ];
    let open_args = ["list", "--json", "--flat", "--brief", "-n", "0"];
    let (list, ready, closed) = tokio::join!(
        run_bd_trimmed(bin, dir, &open_args, "--brief"),
        run_bd(bin, dir, &["ready", "--json", "-n", "0"]),
        run_bd_trimmed(bin, dir, &closed_args, "--brief"),
    );
    let fetched_at = Some(at.to_rfc3339_opts(SecondsFormat::Secs, true));
    let parsed = (|| {
        let (list, ready, closed) = (
            list.map_err(|e| e.to_string())?,
            ready.map_err(|e| e.to_string())?,
            closed.map_err(|e| e.to_string())?,
        );
        parse_list(&list, &ready, &closed, at)
    })();
    match parsed {
        Ok(raw) => BeadList {
            beads: beads_of(&raw, at),
            error: None,
            fetched_at,
        },
        Err(error) => BeadList {
            beads: Vec::new(),
            error: Some(error),
            fetched_at,
        },
    }
}

/// Whether `id` is a bead id that bd can't take for a flag.
fn valid_id(id: &str) -> bool {
    let mut cs = id.chars();
    cs.next().is_some_and(|c| c.is_ascii_alphanumeric())
        && cs.all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
        && id.len() <= 128
}

/// Whether the project has a beads database.
pub fn has_beads(root: &Path) -> bool {
    root.join(".beads").is_dir()
}

// ---- the cache

/// bd's list for the repo: one run at a time, reused for CACHE_TTL.
#[derive(Default)]
pub struct Beads {
    slot: tokio::sync::Mutex<Option<(Instant, BeadList)>>,
    /// The last list, whatever its age, for a game that connects.
    last: std::sync::Mutex<Option<BeadList>>,
}

impl Beads {
    /// The list. Without `fresh` one under CACHE_TTL old is reused; with it, only one that finished after this call
    /// (a run already in flight, which it waits for).
    pub async fn list(&self, bin: &str, root: &Path, fresh: bool) -> BeadList {
        if !has_beads(root) {
            return BeadList {
                error: Some(BeadList::NO_DATABASE.into()),
                ..Default::default()
            };
        }
        let asked = Instant::now();
        let mut slot = self.slot.lock().await;
        if let Some((at, list)) = slot.as_ref()
            && if fresh {
                *at >= asked
            } else {
                at.elapsed() < CACHE_TTL
            }
        {
            return list.clone();
        }
        let list = fetch(bin, root).await;
        *slot = Some((Instant::now(), list.clone()));
        *self.last.lock().unwrap_or_else(|e| e.into_inner()) = Some(list.clone());
        list
    }

    /// The last list read, without running bd.
    pub fn peek(&self) -> Option<BeadList> {
        self.last.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Takes the list a previous gmode read (`gmode upgrade`), for a game that connects before bd runs again.
    pub fn restore(&self, list: BeadList) {
        *self.last.lock().unwrap_or_else(|e| e.into_inner()) = Some(list);
    }

    /// One bead in full (`bd show`), never cached.
    pub async fn detail(&self, bin: &str, root: &Path, id: &str) -> BeadDetail {
        let failed = |error: String| BeadDetail {
            id: id.to_string(),
            error: Some(error),
            ..Default::default()
        };
        if !valid_id(id) {
            return failed(format!("bd: {id:?} isn't a bead id"));
        }
        if !has_beads(root) {
            return failed(BeadList::NO_DATABASE.into());
        }
        let args = ["show", id, "--json", "--include-dependents", "--brief-deps"];
        match run_bd_trimmed(bin, root, &args, "--brief-deps").await {
            Ok(out) => parse_detail(&out).unwrap_or_else(failed),
            Err(e) => failed(e.to_string()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    /// Real bd 1.3.0 output, from a throwaway `bd init` (prefix demo) with a bead in each state.
    const LIST: &str = include_str!("../tests/fixtures/bd/list.json");
    const READY: &str = include_str!("../tests/fixtures/bd/ready.json");
    const CLOSED: &str = include_str!("../tests/fixtures/bd/closed.json");
    const SHOW_IN_PROGRESS: &str = include_str!("../tests/fixtures/bd/show_in_progress.json");
    const SHOW_BLOCKED: &str = include_str!("../tests/fixtures/bd/show_blocked.json");
    const SHOW_BLOCKER: &str = include_str!("../tests/fixtures/bd/show_blocker.json");
    const SHOW_MISSING_OUT: &str = include_str!("../tests/fixtures/bd/show_missing.stdout");
    const SHOW_MISSING_ERR: &str = include_str!("../tests/fixtures/bd/show_missing.stderr");
    const NO_DB_ERR: &str = include_str!("../tests/fixtures/bd/no_database.stderr");

    /// A day after the fixtures were made.
    fn now() -> DateTime<Utc> {
        "2026-11-27T00:00:00Z".parse().unwrap()
    }

    fn sample() -> Vec<Bead> {
        beads_of(&parse_list(LIST, READY, CLOSED, now()).unwrap(), now())
    }

    fn rows(beads: &[Bead]) -> Vec<(&str, BeadGroup, i64, &str)> {
        beads
            .iter()
            .map(|b| (b.id.as_str(), b.group, b.priority, b.issue_type.as_str()))
            .collect()
    }

    #[test]
    fn groups_and_sorts_real_bd_output() {
        assert_eq!(
            rows(&sample()),
            [
                ("demo-2f0", BeadGroup::InProgress, 1, "feature"),
                ("demo-0u7", BeadGroup::Ready, 0, "bug"),
                ("demo-09e", BeadGroup::Ready, 2, "task"),
                ("demo-bjf", BeadGroup::Blocked, 1, "feature"),
                ("demo-29t", BeadGroup::Deferred, 4, "chore"),
                ("demo-4d6", BeadGroup::Closed, 3, "task"),
            ]
        );
        let b = &sample()[0];
        assert_eq!(
            (b.title.as_str(), b.status.as_str()),
            ("Gems sparkle when they spawn", "in_progress")
        );
    }

    #[test]
    fn closed_keeps_only_the_last_seven_days() {
        let later: DateTime<Utc> = "2026-12-04T00:07:53Z".parse().unwrap();
        let raw = parse_list(LIST, READY, CLOSED, later).unwrap();
        assert!(
            beads_of(&raw, later)
                .iter()
                .all(|b| b.group != BeadGroup::Closed)
        );
        let closed = r#"[{"id":"x-1","status":"closed","closed_at":"2026-11-26T10:00:00Z"},
            {"id":"x-2","status":"closed","closed_at":"2026-11-25T10:00:00Z"},{"id":"x-3","status":"closed"}]"#;
        let ids: Vec<String> = beads_of(&parse_list("[]", "[]", closed, now()).unwrap(), now())
            .into_iter()
            .map(|b| b.id)
            .collect();
        assert_eq!(
            ids,
            ["x-1", "x-2"],
            "newest first; no close time, not shown"
        );
    }

    #[test]
    fn groups() {
        let at = now();
        assert_eq!(
            group_of("open", false, None, at),
            BeadGroup::Blocked,
            "open, not ready"
        );
        assert_eq!(group_of("blocked", true, None, at), BeadGroup::Blocked);
        assert_eq!(
            group_of("open", true, Some("2027-01-01T00:00:00Z"), at),
            BeadGroup::Ready
        );
        assert_eq!(
            group_of("open", false, Some("2027-01-01T00:00:00Z"), at),
            BeadGroup::Deferred
        );
        assert_eq!(
            group_of("open", false, Some("2025-01-01T00:00:00Z"), at),
            BeadGroup::Blocked
        );
        assert_eq!(
            group_of("hooked", false, None, at),
            BeadGroup::Blocked,
            "an unknown status"
        );
        assert_eq!(group_of("closed", true, None, at), BeadGroup::Closed);
    }

    #[test]
    fn tolerates_empty_and_bad_output() {
        assert!(parse_list("", "", "", now()).unwrap().beads.is_empty());
        assert!(
            parse_list("[]", "[]", "[]", now())
                .unwrap()
                .beads
                .is_empty()
        );
        assert!(
            parse_list("not json", "[]", "[]", now())
                .unwrap_err()
                .starts_with("bd: unexpected output")
        );
        let missing = r#"[{"id":"x-1"}]"#;
        let b = &beads_of(&parse_list(missing, "[]", "[]", now()).unwrap(), now())[0];
        assert_eq!(
            (b.priority, b.title.as_str(), b.group),
            (2, "", BeadGroup::Blocked)
        );
    }

    #[test]
    fn parses_real_details() {
        let d = parse_detail(SHOW_IN_PROGRESS).unwrap();
        assert_eq!(
            (
                d.id.as_str(),
                d.status.as_str(),
                d.priority,
                d.issue_type.as_str()
            ),
            ("demo-2f0", "in_progress", 1, "feature")
        );
        assert_eq!(d.assignee.as_deref(), Some("tester"));
        assert!(d.description.starts_with("Each gem plays"));
        assert!(d.design.starts_with("A particle burst"));
        assert_eq!(
            d.acceptance,
            "- New gems sparkle once\n- Sparkles don't survive a restart"
        );
        assert_eq!(d.notes, "Keep it cheap: no allocations per frame.");
        assert!(d.dependencies.is_empty() && d.dependents.is_empty());
        let blocked = parse_detail(SHOW_BLOCKED).unwrap();
        assert_eq!(
            blocked.dependencies,
            [BeadDep {
                id: "demo-09e".into(),
                title: "Score counter wobbles on a streak".into(),
                status: "open".into(),
                kind: "blocks".into()
            }]
        );
        let blocker = parse_detail(SHOW_BLOCKER).unwrap();
        assert_eq!(blocker.dependents[0].id, "demo-bjf");
        assert_eq!(parse_detail("[]").unwrap_err(), "bd: not found");
    }

    #[test]
    fn failure_lines() {
        assert_eq!(
            first_line(SHOW_MISSING_ERR, SHOW_MISSING_OUT),
            "bd: no issues found matching the provided IDs"
        );
        assert_eq!(first_line(NO_DB_ERR, ""), "bd: no beads database found");
        assert_eq!(
            first_line("\nboom: it broke\nmore", ""),
            "bd: boom: it broke"
        );
        assert_eq!(first_line("", ""), "bd: bd failed");
        assert_eq!(BdError::NotInstalled.to_string(), "bd not installed");
        assert_eq!(BdError::TimedOut.to_string(), "bd: timed out");
    }

    #[test]
    fn bead_ids_are_validated() {
        for ok in ["demo-h8f", "a", "demo-h8f.1", "X_1"] {
            assert!(valid_id(ok), "{ok}");
        }
        for bad in [
            "", "--flag", "-x", ".hidden", "a b", "a/b", "a;b", "../x", "é",
        ] {
            assert!(!valid_id(bad), "{bad}");
        }
    }

    fn scratch(name: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir =
            std::env::temp_dir().join(format!("gmode-beads-{name}-{}-{nanos}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// A stand-in bd: a shell script.
    fn fake_bd(dir: &Path, body: &str) -> String {
        use std::os::unix::fs::PermissionsExt;
        let path = dir.join("bd");
        std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path.display().to_string()
    }

    #[tokio::test]
    async fn bd_missing_or_failing_is_one_line() {
        let root = scratch("errors");
        let beads = Beads::default();
        // no .beads: bd doesn't run at all
        let bin = fake_bd(&root, "echo ran > ran; exit 1");
        let l = beads.list(&bin, &root, false).await;
        assert_eq!(l.error.as_deref(), Some(BeadList::NO_DATABASE));
        assert!(!root.join("ran").exists());
        assert_eq!(
            beads.detail(&bin, &root, "demo-1").await.error.as_deref(),
            Some(BeadList::NO_DATABASE)
        );

        std::fs::create_dir(root.join(".beads")).unwrap();
        let missing = root.join("no-such-bd").display().to_string();
        let l = beads.list(&missing, &root, true).await;
        assert_eq!(
            (l.error.as_deref(), l.beads.len()),
            (Some(NOT_INSTALLED), 0)
        );
        assert_eq!(
            beads
                .detail(&missing, &root, "demo-1")
                .await
                .error
                .as_deref(),
            Some(NOT_INSTALLED)
        );

        let failing = fake_bd(
            &root,
            "echo 'Error: no beads database found' >&2\necho 'Hint: run bd init' >&2\nexit 1",
        );
        let l = beads.list(&failing, &root, true).await;
        assert_eq!(l.error.as_deref(), Some("bd: no beads database found"));
        let d = beads.detail(&failing, &root, "demo-1").await;
        assert_eq!(
            (d.id.as_str(), d.error.as_deref()),
            ("demo-1", Some("bd: no beads database found"))
        );
        assert_eq!(
            beads
                .detail(&failing, &root, "--all")
                .await
                .error
                .as_deref(),
            Some("bd: \"--all\" isn't a bead id")
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn runs_the_three_lists_and_caches_them() {
        let root = scratch("cache");
        std::fs::create_dir(root.join(".beads")).unwrap();
        let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/bd");
        let f = |n: &str| fixtures.join(n).display().to_string();
        // closed beads come back as closed just now, so the 7-day window keeps them whatever today is
        let script = format!(
            "echo \"$*\" >> calls\ncase \"$*\" in\n  'list --json --flat --brief -n 0') cat '{}' ;;\n  'ready --json -n 0') cat '{}' ;;\n  'list --json --flat --brief -n 0 --status closed --closed-after '*) sed \"s/\\\"closed_at\\\": \\\"[^\\\"]*\\\"/\\\"closed_at\\\": \\\"$(date -u +%Y-%m-%dT%H:%M:%SZ)\\\"/\" '{}' ;;\n  'show demo-2f0 --json --include-dependents --brief-deps') cat '{}' ;;\n  *) echo \"Error: unexpected $*\" >&2; exit 1 ;;\nesac",
            f("list.json"),
            f("ready.json"),
            f("closed.json"),
            f("show_in_progress.json"),
        );
        let bin = fake_bd(&root, &script);
        let beads = Beads::default();
        assert!(beads.peek().is_none());
        let l = beads.list(&bin, &root, false).await;
        assert_eq!(l.error, None);
        assert_eq!(l.beads.len(), 6, "{l:?}");
        assert_eq!(l.beads.last().unwrap().group, BeadGroup::Closed);
        assert_eq!(beads.peek(), Some(l.clone()));
        let calls = || {
            std::fs::read_to_string(root.join("calls"))
                .unwrap()
                .lines()
                .count()
        };
        assert_eq!(calls(), 3);
        // within the TTL: cached; fresh: run again
        assert_eq!(beads.list(&bin, &root, false).await, l);
        assert_eq!(calls(), 3);
        beads.list(&bin, &root, true).await;
        assert_eq!(calls(), 6);
        let d = beads.detail(&bin, &root, "demo-2f0").await;
        assert_eq!(
            (d.title.as_str(), d.error),
            ("Gems sparkle when they spawn", None)
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn an_older_bd_is_asked_again_without_the_trimming_flags() {
        let root = scratch("old-bd");
        std::fs::create_dir(root.join(".beads")).unwrap();
        let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/bd");
        let f = |n: &str| fixtures.join(n).display().to_string();
        let script = format!(
            "case \"$*\" in\n  *--brief-deps*) echo 'Error: unknown flag: --brief-deps' >&2; exit 1 ;;\n  *--brief*) echo 'Error: unknown flag: --brief' >&2; exit 1 ;;\n  'list --json --flat -n 0') cat '{}' ;;\n  'ready --json -n 0') cat '{}' ;;\n  'list --json --flat -n 0 --status closed --closed-after '*) echo '[]' ;;\n  'show demo-2f0 --json --include-dependents') cat '{}' ;;\n  *) echo \"Error: unexpected $*\" >&2; exit 1 ;;\nesac",
            f("list.json"),
            f("ready.json"),
            f("show_in_progress.json"),
        );
        let bin = fake_bd(&root, &script);
        let beads = Beads::default();
        let l = beads.list(&bin, &root, false).await;
        assert_eq!((l.error, l.beads.len()), (None, 5));
        let d = beads.detail(&bin, &root, "demo-2f0").await;
        assert_eq!(d.error, None);
        let _ = std::fs::remove_dir_all(&root);
    }
}
