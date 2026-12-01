//! Messages between gmode and its clients (the game and the `gmode` CLI subcommands): newline-delimited JSON
//! over one local TCP socket. Every client's first line is a [`Hello`].

use serde::{Deserialize, Serialize};

/// A client's first line: `{"hello":"game"}`, or `{"hello":"cli","cmd":"restart"}` and the other [`CliRequest`]s.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "hello", rename_all = "snake_case")]
pub enum Hello {
    /// The game: gmode streams [`ToGame`] lines to it and reads [`FromGame`] lines from it until it disconnects.
    Game,
    /// A CLI subcommand: gmode answers with one [`CliResponse`] line and closes the connection.
    Cli(CliRequest),
}

/// What a `gmode` CLI subcommand asks the supervisor for.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum CliRequest {
    /// Rebuild the game and restart it with its state (`gmode restart`).
    Restart {
        /// What changed (`-m`), for the changelog.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        message: Option<String>,
    },
    /// The tail of the game's stdout and stderr (`gmode log`).
    Log {
        #[serde(default = "default_log_lines")]
        lines: usize,
    },
    /// Save a screenshot of the running game (`gmode screenshot`).
    Screenshot,
    /// Send Claude a prompt as if it was typed in the console (`gmode prompt ...`): for scripts and smoke tests of
    /// a game whose window can't be typed into.
    Prompt { text: String },
    /// Build gmode from its source and switch the running gmode to the new build once Claude's turn is over,
    /// keeping the game and the conversation (`gmode upgrade`). The reply comes after the build: the compiler errors
    /// (`ok: false`) or when it switches.
    Upgrade,
}

pub fn default_log_lines() -> usize {
    50
}

/// gmode's one reply to a CLI request. `ok: false` makes the CLI print `output` to stderr and exit non-zero.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CliResponse {
    pub ok: bool,
    pub output: String,
}

/// gmode to the game.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ToGame {
    /// What gmode knows about the game it built: the first line it sends a game that connects. The console shows
    /// this version, not one compiled into the console's own crate.
    Info(GameInfo),
    /// A transcript line for the console. gmode replays its transcript to every game that connects.
    Entry(Entry),
    /// Where Claude is at; sent after the replay and whenever it changes. Replaces the previous one.
    State(HostState),
    /// Save the game's state and exit cleanly: a new build is about to replace this game. gmode waits up to 3 s
    /// for the process to exit, then kills it.
    SaveAndQuit,
    /// Save a PNG of the game (without the console) to `path`, then send [`FromGame::ScreenshotDone`] with the same
    /// `id`. It may take the game a frame or more; gmode waits 5 s.
    Screenshot { id: u64, path: String },
    /// The Claude plan's quota: sent on connect and whenever it changes.
    Usage(Usage),
    /// What Claude has cost, by period: sent on connect and after each turn.
    Spend(Spend),
    /// How full the conversation is: sent on connect and whenever it changes.
    Context(Context),
    /// The versions gmode has built: sent on connect.
    Changelog(Changelog),
    /// The repo's beads (bd issues), grouped: the answer to [`FromGame::Beads`], sent after each turn and, once
    /// read, on connect.
    Beads(BeadList),
    /// One bead in full: the answer to [`FromGame::BeadDetail`].
    BeadDetail(BeadDetail),
    /// Another game connected and took this one's place: the connection ends next, and the game shouldn't
    /// reconnect. (A connection that ends without it may be gmode replacing itself, `gmode upgrade`: its socket
    /// stays open across the switch, so a game reconnects at once.)
    Replaced,
}

/// The game to gmode.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum FromGame {
    /// A prompt typed in the console, with the absolute path of a PNG to attach (gmode base64-encodes it).
    Prompt {
        text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        screenshot: Option<String>,
    },
    /// Esc while Claude is busy: interrupt the turn.
    Interrupt,
    /// F5: rebuild and restart the game.
    Restart,
    /// Shift+F5: build gmode itself and switch to the new build (`gmode upgrade`).
    Upgrade,
    /// The answer to a pending permission prompt.
    Answer { request_id: String, allow: bool },
    /// The answer to [`ToGame::Screenshot`]: `error` is set when the PNG couldn't be saved.
    ScreenshotDone {
        id: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
    /// The player closed the window (the game has saved its state): gmode shuts down too.
    Quit,
    /// The Beads view is open: gmode answers with [`ToGame::Beads`] (bd's output from the last 10 s, else fresh).
    Beads,
    /// The Beads view opened a bead: gmode answers with [`ToGame::BeadDetail`].
    BeadDetail { id: String },
}

/// The game as gmode built it.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct GameInfo {
    /// The game's Cargo package.
    #[serde(default)]
    pub package: String,
    /// The version of the build this game runs (its Cargo.toml's `version`, which gmode bumps once per changed
    /// build), or None when gmode can't tell.
    #[serde(default)]
    pub version: Option<String>,
    /// The version of the gmode running the game, for the console's footer; None from a gmode that doesn't say.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gmode: Option<String>,
}

/// The versions gmode has built of the game, oldest first.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Changelog {
    #[serde(default)]
    pub changes: Vec<Change>,
}

/// One version gmode built.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Change {
    pub version: String,
    /// When it was built, as shown: local time, `2026-11-27 20:40`.
    pub time: String,
    /// What it was for: `gmode restart -m`, else the prompt Claude was working on.
    pub note: String,
}

/// One line of the console's transcript.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Entry {
    /// A prompt from the console; `image` when a screenshot went with it.
    User {
        text: String,
        #[serde(default)]
        image: bool,
    },
    /// Claude's text.
    Claude { text: String },
    /// A one-line summary of a tool call, such as `Edit crates/game/src/main.rs` or `Bash: cargo build`.
    Tool { summary: String },
    /// gmode's own news: restarts, turn ends, answered permissions.
    Status { text: String },
    /// Something went wrong: a failed build, a crash, claude exiting.
    Error { text: String },
}

/// Where Claude is at, as the console shows it.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct HostState {
    /// A turn is running.
    pub busy: bool,
    /// Prompts waiting for the running turn to end.
    #[serde(default)]
    pub queued: usize,
    /// The oldest permission prompt waiting for a y/n.
    #[serde(default)]
    pub permission: Option<Permission>,
    /// `total_cost_usd` of the last turn that reported one.
    #[serde(default)]
    pub cost_usd: Option<f64>,
    /// A rebuild is running.
    #[serde(default)]
    pub restarting: bool,
}

/// A tool call Claude needs the player's y/n for.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Permission {
    pub request_id: String,
    pub tool: String,
    pub summary: String,
}

/// The plan's quota as the footer shows it: the session (5-hour) and weekly windows.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Usage {
    #[serde(default)]
    pub session: Option<UsageWindow>,
    #[serde(default)]
    pub weekly: Option<UsageWindow>,
    /// The windows are missing or out of date: the footer says `quota: signed out`, `quota: off` or `quota: ...`.
    #[serde(default)]
    pub stale: bool,
    /// Why there are no fresh numbers, in a word or two: "signed out", "off", "rate limited", "offline"...
    #[serde(default)]
    pub note: Option<String>,
}

impl Usage {
    /// What [`Usage::note`] says when Claude Code has no token, or an expired one.
    pub const SIGNED_OUT: &'static str = "signed out";
    /// What [`Usage::note`] says when gmode doesn't read the endpoint (`--no-usage`) and claude hasn't said yet.
    pub const OFF: &'static str = "off";
}

/// One quota window.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UsageWindow {
    /// How much of it is used, 0 to 100.
    pub percent: f64,
    /// When it resets (RFC3339, UTC).
    #[serde(default)]
    pub resets_at: Option<String>,
    /// The same in gmode's local time, as the footer shows it: "14:10" for the session window, "Fri 09:00" for
    /// the week.
    #[serde(default)]
    pub resets: Option<String>,
}

/// The conversation's size, in tokens.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct Context {
    /// In context now; None before a conversation's first message and just after a compaction.
    #[serde(default)]
    pub tokens: Option<u64>,
    /// The model's context window; None until claude has said.
    #[serde(default)]
    pub window: Option<u64>,
}

/// What Claude has cost in dollars (`total_cost_usd`, turn by turn, from gmode's ledger).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Spend {
    /// The current conversation (the claude session id in use).
    pub session: f64,
    /// Since local midnight.
    pub today: f64,
    /// Since Monday 00:00 local.
    pub week: f64,
    /// Everything in the ledger.
    pub all: f64,
}

/// The beads, in the order the Beads view lists them: by group, then priority and recency (closed: newest first).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct BeadList {
    #[serde(default)]
    pub beads: Vec<Bead>,
    /// One line when bd couldn't be read: "bd: ...", "bd not installed", or [`BeadList::NO_DATABASE`] when the
    /// project has no beads database.
    #[serde(default)]
    pub error: Option<String>,
    /// When bd was read (RFC3339, UTC).
    #[serde(default)]
    pub fetched_at: Option<String>,
}

impl BeadList {
    /// What [`BeadList::error`] (and [`BeadDetail::error`]) say when the project has no `.beads/` at its root: not a
    /// failure, so the console says how to start one instead.
    pub const NO_DATABASE: &'static str = "no beads database here";
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Bead {
    pub id: String,
    pub title: String,
    pub status: String,
    /// 0 (highest) to 4.
    pub priority: i64,
    /// bug, feature, task, epic, chore...
    pub issue_type: String,
    pub group: BeadGroup,
}

/// The Beads view's groups, in its order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BeadGroup {
    InProgress,
    /// Open with nothing blocking it (`bd ready`).
    Ready,
    /// Open but not ready: something it depends on is still open.
    Blocked,
    /// Deferred to a later date.
    Deferred,
    /// Closed in the last 7 days.
    Closed,
}

impl BeadGroup {
    pub const ALL: [BeadGroup; 5] = [
        BeadGroup::InProgress,
        BeadGroup::Ready,
        BeadGroup::Blocked,
        BeadGroup::Deferred,
        BeadGroup::Closed,
    ];

    pub fn label(self) -> &'static str {
        match self {
            BeadGroup::InProgress => "In progress",
            BeadGroup::Ready => "Ready",
            BeadGroup::Blocked => "Blocked",
            BeadGroup::Deferred => "Deferred",
            BeadGroup::Closed => "Closed (last 7 days)",
        }
    }
}

/// One bead's full text (`bd show`), or why it couldn't be read.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct BeadDetail {
    pub id: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub priority: i64,
    #[serde(default)]
    pub issue_type: String,
    #[serde(default)]
    pub assignee: Option<String>,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub design: String,
    #[serde(default)]
    pub acceptance: String,
    #[serde(default)]
    pub notes: String,
    /// What this bead depends on.
    #[serde(default)]
    pub dependencies: Vec<BeadDep>,
    /// What depends on this bead.
    #[serde(default)]
    pub dependents: Vec<BeadDep>,
    /// Set when bd couldn't show it: "bd: ...", "bd not installed", [`BeadList::NO_DATABASE`].
    #[serde(default)]
    pub error: Option<String>,
}

/// A bead at the other end of a dependency.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BeadDep {
    pub id: String,
    pub title: String,
    pub status: String,
    /// The dependency's type: blocks, related, parent-child...
    pub kind: String,
}

/// Serialises `msg` as one NDJSON line, newline included.
pub fn line<T: Serialize>(msg: &T) -> String {
    let mut s = serde_json::to_string(msg).expect("protocol types always serialise");
    s.push('\n');
    s
}

/// Parses one NDJSON line (surrounding whitespace allowed).
pub fn parse<'a, T: Deserialize<'a>>(line: &'a str) -> serde_json::Result<T> {
    serde_json::from_str(line.trim())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    fn round_trip<T: Serialize + for<'a> Deserialize<'a> + PartialEq + std::fmt::Debug>(
        msg: T,
        expect: Value,
    ) {
        let l = line(&msg);
        assert!(
            l.ends_with('\n') && !l[..l.len() - 1].contains('\n'),
            "one line: {l:?}"
        );
        assert_eq!(serde_json::from_str::<Value>(&l).unwrap(), expect);
        assert_eq!(parse::<T>(&l).unwrap(), msg);
    }

    #[test]
    fn hello_lines() {
        round_trip(Hello::Game, json!({"hello": "game"}));
        round_trip(
            Hello::Cli(CliRequest::Restart { message: None }),
            json!({"hello": "cli", "cmd": "restart"}),
        );
        round_trip(
            Hello::Cli(CliRequest::Restart {
                message: Some("a pink shirt".into()),
            }),
            json!({"hello": "cli", "cmd": "restart", "message": "a pink shirt"}),
        );
        round_trip(
            Hello::Cli(CliRequest::Log { lines: 7 }),
            json!({"hello": "cli", "cmd": "log", "lines": 7}),
        );
        round_trip(
            Hello::Cli(CliRequest::Screenshot),
            json!({"hello": "cli", "cmd": "screenshot"}),
        );
        round_trip(
            Hello::Cli(CliRequest::Prompt {
                text: "make the orb orange".into(),
            }),
            json!({"hello": "cli", "cmd": "prompt", "text": "make the orb orange"}),
        );
        round_trip(
            Hello::Cli(CliRequest::Upgrade),
            json!({"hello": "cli", "cmd": "upgrade"}),
        );
        assert_eq!(
            parse::<Hello>(r#"{"hello":"cli","cmd":"log"}"#).unwrap(),
            Hello::Cli(CliRequest::Log { lines: 50 })
        );
        assert!(parse::<Hello>(r#"{"hello":"robot"}"#).is_err());
    }

    #[test]
    fn to_game_lines() {
        round_trip(
            ToGame::Info(GameInfo {
                package: "game".into(),
                version: Some("0.1.4".into()),
                gmode: None,
            }),
            json!({"type": "info", "package": "game", "version": "0.1.4"}),
        );
        round_trip(
            ToGame::Info(GameInfo {
                package: "game".into(),
                version: Some("0.1.4".into()),
                gmode: Some("0.3.0".into()),
            }),
            json!({"type": "info", "package": "game", "version": "0.1.4", "gmode": "0.3.0"}),
        );
        assert_eq!(
            parse::<ToGame>(r#"{"type":"info"}"#).unwrap(),
            ToGame::Info(GameInfo::default())
        );
        round_trip(ToGame::SaveAndQuit, json!({"type": "save_and_quit"}));
        round_trip(ToGame::Replaced, json!({"type": "replaced"}));
        round_trip(
            ToGame::Screenshot {
                id: 3,
                path: "/tmp/s.png".into(),
            },
            json!({"type": "screenshot", "id": 3, "path": "/tmp/s.png"}),
        );
        round_trip(
            ToGame::Entry(Entry::Claude { text: "hi".into() }),
            json!({"type": "entry", "kind": "claude", "text": "hi"}),
        );
        round_trip(
            ToGame::Entry(Entry::User {
                text: "go".into(),
                image: true,
            }),
            json!({"type": "entry", "kind": "user", "text": "go", "image": true}),
        );
        round_trip(
            ToGame::State(HostState {
                busy: true,
                queued: 1,
                permission: Some(Permission {
                    request_id: "r1".into(),
                    tool: "Bash".into(),
                    summary: "ls".into(),
                }),
                cost_usd: Some(0.5),
                restarting: false,
            }),
            json!({"type": "state", "busy": true, "queued": 1,
                   "permission": {"request_id": "r1", "tool": "Bash", "summary": "ls"},
                   "cost_usd": 0.5, "restarting": false}),
        );
        // older or newer gmode versions may leave fields out
        assert_eq!(
            parse::<ToGame>(r#"{"type":"state","busy":false}"#).unwrap(),
            ToGame::State(HostState::default())
        );
    }

    #[test]
    fn usage_spend_and_beads_lines() {
        round_trip(
            ToGame::Usage(Usage {
                session: Some(UsageWindow {
                    percent: 23.0,
                    resets_at: Some("2026-11-25T14:10:00Z".into()),
                    resets: Some("14:10".into()),
                }),
                weekly: None,
                stale: false,
                note: None,
            }),
            json!({"type": "usage", "session": {"percent": 23.0, "resets_at": "2026-11-25T14:10:00Z", "resets": "14:10"},
                   "weekly": null, "stale": false, "note": null}),
        );
        assert_eq!(
            parse::<ToGame>(r#"{"type":"usage"}"#).unwrap(),
            ToGame::Usage(Usage::default())
        );
        round_trip(
            ToGame::Spend(Spend {
                session: 0.42,
                today: 1.1,
                week: 6.3,
                all: 12.9,
            }),
            json!({"type": "spend", "session": 0.42, "today": 1.1, "week": 6.3, "all": 12.9}),
        );
        round_trip(
            ToGame::Context(Context {
                tokens: Some(84_000),
                window: Some(200_000),
            }),
            json!({"type": "context", "tokens": 84000, "window": 200000}),
        );
        assert_eq!(
            parse::<ToGame>(r#"{"type":"context"}"#).unwrap(),
            ToGame::Context(Context::default())
        );
        round_trip(
            ToGame::Changelog(Changelog {
                changes: vec![Change {
                    version: "0.1.5".into(),
                    time: "2026-11-27 20:40".into(),
                    note: "a pink shirt".into(),
                }],
            }),
            json!({"type": "changelog", "changes": [
                {"version": "0.1.5", "time": "2026-11-27 20:40", "note": "a pink shirt"}]}),
        );
        assert_eq!(
            parse::<ToGame>(r#"{"type":"changelog"}"#).unwrap(),
            ToGame::Changelog(Changelog::default())
        );
        round_trip(
            ToGame::Beads(BeadList {
                beads: vec![Bead {
                    id: "demo-1".into(),
                    title: "T".into(),
                    status: "in_progress".into(),
                    priority: 1,
                    issue_type: "bug".into(),
                    group: BeadGroup::InProgress,
                }],
                error: None,
                fetched_at: Some("2026-11-25T10:00:00Z".into()),
            }),
            json!({"type": "beads", "beads": [{"id": "demo-1", "title": "T", "status": "in_progress", "priority": 1,
                   "issue_type": "bug", "group": "in_progress"}], "error": null, "fetched_at": "2026-11-25T10:00:00Z"}),
        );
        round_trip(
            ToGame::BeadDetail(BeadDetail {
                id: "demo-1".into(),
                error: Some("bd not installed".into()),
                ..Default::default()
            }),
            json!({"type": "bead_detail", "id": "demo-1", "title": "", "status": "", "priority": 0,
                   "issue_type": "", "assignee": null, "description": "", "design": "", "acceptance": "",
                   "notes": "", "dependencies": [], "dependents": [], "error": "bd not installed"}),
        );
        round_trip(FromGame::Beads, json!({"type": "beads"}));
        round_trip(
            FromGame::BeadDetail {
                id: "demo-1".into(),
            },
            json!({"type": "bead_detail", "id": "demo-1"}),
        );
    }

    #[test]
    fn from_game_lines() {
        round_trip(
            FromGame::Prompt {
                text: "hi".into(),
                screenshot: None,
            },
            json!({"type": "prompt", "text": "hi"}),
        );
        round_trip(
            FromGame::Prompt {
                text: "look".into(),
                screenshot: Some("/a.png".into()),
            },
            json!({"type": "prompt", "text": "look", "screenshot": "/a.png"}),
        );
        round_trip(FromGame::Interrupt, json!({"type": "interrupt"}));
        round_trip(FromGame::Restart, json!({"type": "restart"}));
        round_trip(FromGame::Upgrade, json!({"type": "upgrade"}));
        round_trip(FromGame::Quit, json!({"type": "quit"}));
        round_trip(
            FromGame::Answer {
                request_id: "r".into(),
                allow: false,
            },
            json!({"type": "answer", "request_id": "r", "allow": false}),
        );
        round_trip(
            FromGame::ScreenshotDone { id: 1, error: None },
            json!({"type": "screenshot_done", "id": 1}),
        );
        round_trip(
            FromGame::ScreenshotDone {
                id: 2,
                error: Some("no".into()),
            },
            json!({"type": "screenshot_done", "id": 2, "error": "no"}),
        );
    }

    #[test]
    fn cli_response_line() {
        round_trip(
            CliResponse {
                ok: true,
                output: "restarted".into(),
            },
            json!({"ok": true, "output": "restarted"}),
        );
    }
}
