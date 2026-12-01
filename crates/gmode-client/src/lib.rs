//! The engine-free half of a gmode console.
//!
//! gmode supervises a Rust game and the Claude Code agent that edits it: it builds the game, launches it with
//! `GMODE_ADDR` and `GMODE_DIR` set, and talks to it over one local TCP socket. This crate is the game's end of
//! that: the connection (background threads; the frame never waits on the network), the console's view model and
//! actions, and the text helpers an adapter needs to draw it. An engine adapter (`gmode-raylib`, `gmode-bevy`)
//! turns the engine's keys into an [`Input`] and draws the [`View`]; the game itself only calls the adapter.
//!
//! Without gmode (a plain `cargo run`, a shipped game) [`Client::from_env`] returns an inert client: no threads, no
//! files, [`Client::input`] never takes a key, [`Client::poll`] has nothing, and an adapter draws nothing.
//!
//! # A frame
//!
//! ```no_run
//! use gmode_client::{Client, Event, Input};
//!
//! let mut client = Client::from_env();
//! # let frame_input = Input::default();
//! loop {
//!     for event in client.poll() {
//!         match event {
//!             // save a PNG of the game without the console at `c.path`, now or a few frames later, then:
//!             Event::Capture(c) => client.screenshot_done(c.id, Ok(())),
//!             // gmode is about to replace this game with a new build (quit_requested() is true from now on)
//!             Event::SaveAndQuit => {}
//!         }
//!     }
//!     let console_has_keys = client.input(&frame_input); // the engine's keys, translated
//!     if client.quit_requested() {
//!         // save the game's state (to client.data_dir()), then:
//!         client.exit();
//!         break;
//!     }
//!     // ... update the game unless `console_has_keys`, draw it, then draw the console from `client.view()` ...
//! #   break;
//! }
//! ```
//!
//! # Keys
//!
//! The reference console (gmode-raylib) maps them as follows, and other adapters should too: `` ` `` or F1 toggles the
//! console ([`Input::toggle`]), F2 attaches a screenshot to the next prompt, F5 rebuilds and restarts the game
//! (Shift+F5 rebuilds gmode itself and switches to it, [`Input::upgrade`]), Tab
//! switches between the Console and Beads views, Enter sends (or opens a bead), Esc interrupts Claude while it works
//! and otherwise closes the console (or goes back from a bead), Backspace deletes, y/n answer a permission prompt,
//! the mouse wheel and PageUp/PageDown scroll, Up/Down cycle through earlier prompts (in the Beads view they
//! select a bead), `c` on an open bead puts `Work on <id>: <title>`
//! in the input.
//!
//! # Drawing
//!
//! The reference console is a panel over the bottom two thirds of the window (12 px in from the sides, 20 px text on
//! 22 px lines): a header with the view tabs ([`Tab::ALL`], then "Tab" small) and [`View::header`]; the body
//! ([`Client::transcript_page`], [`Client::changes_page`], or [`Client::beads_list_page`] /
//! [`Client::beads_detail_page`]); a status line
//! ([`View::status`] / [`View::beads_status`] / [`View::changes_status`]); the input line ([`View::input_line`], an
//! [`InputLine`] with its caret; the Beads view shows [`BeadsView::hint`] there instead, the Changes view
//! [`CHANGES_HINT`]); and the footer strip ([`View::footer`], smaller: 15 px). While it's closed, only
//! [`View::version_label`] in the bottom-left corner and [`View::hint`] in the bottom-right show. The colours are in
//! [`style`], [`LineKind::color`], [`footer::Tone::color`] and [`beads`].

pub mod beads;
pub mod footer;
mod history;
mod link;
pub mod style;
pub mod text;
mod transcript;

pub use beads::{BeadsView, DetailPage, ListPage, ListRow};
pub use gmode_protocol as protocol;
pub use text::InputLine;
pub use transcript::{Line, LineKind, Page, Transcript};

use gmode_protocol::{Context, Entry, FromGame, GameInfo, HostState, Spend, ToGame, Usage};
use history::History;
use link::{Connection, Incoming};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};
use style::Rgba;

/// The address gmode listens on, set for the game it launches.
pub const ADDR_ENV: &str = "GMODE_ADDR";
/// The directory gmode keeps the game's files in (`.gmode/` in the workspace root), set for the game it launches.
pub const DIR_ENV: &str = "GMODE_DIR";
/// `GMODE_HIDDEN=1` asks the game to open its window hidden and unfocused (tests and smoke runs that mustn't take
/// the screen). Adapters honour it, with or without gmode; see [`hidden_requested`].
pub const HIDDEN_ENV: &str = "GMODE_HIDDEN";

/// The console's own state, kept for the next game in the data dir (open or closed, the view, the unsent input).
pub const UI_FILE: &str = "overlay.json";
/// Where an F2 screenshot goes, in the data dir, before it's attached to a prompt.
pub const ATTACH_FILE: &str = "attach.png";

/// How often the Beads view asks gmode for the list while it's open.
const BEADS_EVERY: Duration = Duration::from_secs(10);
/// How long a capture may take before the console gives up on it (gmode gives up on its own after 5 s too).
const CAPTURE_TIMEOUT: Duration = Duration::from_secs(5);

/// Whether `GMODE_HIDDEN=1` is set: open the window hidden and unfocused.
pub fn hidden_requested() -> bool {
    std::env::var(HIDDEN_ENV).is_ok_and(|v| v == "1")
}

/// A capture the game owes the console, answered with [`Client::screenshot_done`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct CaptureId(u64);

/// Save a PNG of the game as drawn, without the console, to `path` (absolute; overwrite it), then call
/// [`Client::screenshot_done`] with `id`. It needn't happen in the frame that asked: an engine that captures
/// asynchronously answers when the file is written, within 5 s.
#[derive(Debug, Clone, PartialEq)]
pub struct Capture {
    pub id: CaptureId,
    pub path: PathBuf,
}

/// What the game must act on, from [`Client::poll`].
#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    /// A screenshot for gmode (`gmode screenshot`) or for a prompt (F2).
    Capture(Capture),
    /// gmode is about to replace the game with a new build: save the game's state, call [`Client::exit`] and exit
    /// the process. gmode kills a game that hasn't exited within 3 s. [`Client::quit_requested`] stays true from
    /// here on.
    SaveAndQuit,
}

/// One frame's console input, in engine-neutral terms: what the adapter read from the engine's keyboard and mouse.
/// Booleans are "fire this frame": a key just pressed, or held and repeating where the reference console repeats
/// (Backspace, the arrows, PageUp, PageDown).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Input {
    /// `` ` `` or F1: open or close the console.
    pub toggle: bool,
    /// F2: attach a screenshot to the next prompt (on or off).
    pub attach: bool,
    /// F5: rebuild and restart the game.
    pub restart: bool,
    /// Shift+F5: build gmode itself and switch to the new build (`gmode upgrade`). Set it instead of `restart`.
    pub upgrade: bool,
    /// Tab: switch between the Console and Beads views.
    pub tab: bool,
    /// Enter (or keypad Enter): send the prompt, open a bead.
    pub enter: bool,
    /// Esc: interrupt Claude, close the console, go back from a bead.
    pub escape: bool,
    /// Backspace: delete a character, go back from a bead.
    pub backspace: bool,
    pub up: bool,
    pub down: bool,
    /// Left and Right: move the cursor in the input.
    pub left: bool,
    pub right: bool,
    /// Alt (Option) is held with Left or Right: move by words.
    pub by_word: bool,
    pub page_up: bool,
    pub page_down: bool,
    /// The mouse wheel's move this frame, positive away from the user (up), in notches.
    pub wheel: f32,
    /// The characters typed this frame, in order. Only read while the console is open: an adapter should leave
    /// the engine's text input alone while [`View::open`] is false and [`Input::toggle`] isn't set.
    pub chars: Vec<char>,
}

impl Input {
    /// Nothing happened this frame.
    pub fn is_empty(&self) -> bool {
        *self == Input::default()
    }
}

/// The console's views, switched with Tab.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Tab {
    #[default]
    Console,
    Beads,
    /// The changelog: the versions gmode built.
    Changes,
}

impl Tab {
    /// Every view with its name, in the order Tab steps through them.
    pub const ALL: [(Tab, &'static str); 3] = [
        (Tab::Console, "Console"),
        (Tab::Beads, "Beads"),
        (Tab::Changes, "Changes"),
    ];

    fn next(self) -> Tab {
        match self {
            Tab::Console => Tab::Beads,
            Tab::Beads => Tab::Changes,
            Tab::Changes => Tab::Console,
        }
    }
}

/// The Changes view's keys, shown where the input is.
pub const CHANGES_HINT: &str = "Up/Down, PageUp/PageDown scroll  |  Tab views  |  Esc closes";

/// The connection to gmode.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum Link {
    /// The game runs without gmode: the console does nothing.
    #[default]
    Inert,
    Connecting,
    Connected,
    /// The connection ended (gmode stopped, or a newer game took it), or never came up.
    Lost,
}

/// The console's read model: everything an adapter draws. Change it through [`Client`]'s methods.
#[derive(Debug, Default)]
pub struct View {
    pub link: Link,
    /// The console is open (and takes the keyboard); the game is usually paused meanwhile.
    pub open: bool,
    pub tab: Tab,
    /// The prompt being typed.
    pub input: String,
    /// Where typing goes in [`View::input`]: a byte offset on a character boundary.
    pub cursor: usize,
    /// F2 is on: the next prompt goes with a screenshot.
    pub attach: bool,
    /// Where Claude is at: working, queued prompts, the pending permission prompt, the last turn's cost, a rebuild.
    pub host: HostState,
    /// When the console first saw Claude busy, while it still is: what the working timer counts from.
    pub busy_since: Option<SystemTime>,
    /// The game as gmode built it: the version the console shows comes from here.
    pub game: GameInfo,
    /// The Claude plan's quota.
    pub usage: Usage,
    /// What Claude has cost; None until gmode says.
    pub spend: Option<Spend>,
    /// How full the conversation is.
    pub context: Context,
    /// Transcript lines that came in while the console was closed.
    pub unread: usize,
    pub transcript: Transcript,
    pub beads: BeadsView,
    /// The changelog's lines, the newest at the bottom.
    pub changes: Transcript,
    /// How many versions it holds.
    versions: usize,
    /// Between connecting and gmode's first state: the transcript being replayed isn't news.
    replaying: bool,
}

impl View {
    pub fn connected(&self) -> bool {
        self.link == Link::Connected
    }

    /// The header after the view tabs: `  connected  |  F2 screenshot: off  |  F5 restart  |  last turn $0.0123`.
    pub fn header(&self) -> String {
        let link = match self.link {
            Link::Inert => "standalone",
            Link::Connected => "connected",
            Link::Connecting | Link::Lost => "not connected",
        };
        let cost = self
            .host
            .cost_usd
            .map(|c| format!("  |  last turn ${c:.4}"))
            .unwrap_or_default();
        let attach = if self.attach { "on" } else { "off" };
        format!("  {link}  |  F2 screenshot: {attach}  |  F5 restart{cost}")
    }

    /// The status line about Claude: a permission prompt, a rebuild, or a turn running; None when there's nothing
    /// to say. `spinner` is [`Client::spinner`].
    pub fn status(&self, spinner: &str) -> Option<(String, Rgba)> {
        Some(if let Some(p) = &self.host.permission {
            (
                format!("Allow {}: {}? [y/n]", p.tool, p.summary),
                style::PERMISSION,
            )
        } else if self.host.restarting {
            let working = if self.host.busy {
                format!(" (Claude working {})", self.worked())
            } else {
                String::new()
            };
            (
                format!("{spinner} Rebuilding the game...{working}"),
                LineKind::Status.color(),
            )
        } else if self.host.busy {
            let queued = if self.host.queued > 0 {
                format!(" ({} queued)", self.host.queued)
            } else {
                String::new()
            };
            (
                format!(
                    "{spinner} Claude is working {}{queued}... Esc interrupts",
                    self.worked()
                ),
                LineKind::Status.color(),
            )
        } else {
            return None;
        })
    }

    /// How long Claude has been at it, such as `2m 05s`.
    fn worked(&self) -> String {
        let elapsed = self.busy_since.and_then(|at| at.elapsed().ok());
        text::duration(elapsed.unwrap_or_default())
    }

    /// The Beads view's status line: Claude's status when there is one, else the connection or the list's summary.
    pub fn beads_status(&self, spinner: &str) -> (String, Rgba) {
        match self.status(spinner) {
            Some(s) => s,
            None if !self.connected() => {
                ("Not connected to gmode.".into(), LineKind::Error.color())
            }
            None => self.beads.status(),
        }
    }

    /// The Changes view's status line: Claude's status when there is one, else the connection or how many versions
    /// there are.
    pub fn changes_status(&self, spinner: &str) -> (String, Rgba) {
        match self.status(spinner) {
            Some(s) => s,
            None if !self.connected() => {
                ("Not connected to gmode.".into(), LineKind::Error.color())
            }
            None => {
                let text = match self.versions {
                    0 => "No versions recorded yet.".into(),
                    1 => "1 version".into(),
                    n => format!("{n} versions"),
                };
                (text, LineKind::Status.color())
            }
        }
    }

    /// The input line for a panel `width` wide: `> ` (or `[+screenshot] > `) and the input, scrolled to keep the
    /// cursor in view.
    pub fn input_line(&self, width: f32, measure: &dyn Fn(&str) -> f32) -> InputLine {
        let prefix = if self.attach {
            "[+screenshot] > "
        } else {
            "> "
        };
        let typed = self.input.get(..self.cursor).unwrap_or(&self.input);
        let at = prefix.chars().count() + typed.chars().count();
        text::caret_fit(&format!("{prefix}{}", self.input), at, width, measure)
    }

    /// The hint in the bottom-right corner while the console is closed, such as `` ` console (2 new)  / Claude working``.
    pub fn hint(&self, spinner: &str) -> String {
        let mut hint = String::from("` console");
        if self.unread > 0 {
            hint.push_str(&format!(" ({} new)", self.unread));
        }
        if self.host.busy {
            hint.push_str(&format!("  {spinner} Claude working {}", self.worked()));
        }
        if self.host.restarting {
            hint.push_str(&format!("  {spinner} rebuilding"));
        }
        if self.attach {
            hint.push_str("  [+screenshot]");
        }
        if !self.connected() {
            hint.push_str("  (gmode not connected)");
        }
        hint
    }

    /// `v0.1.5`, the version gmode built, for the bottom-left corner while the console is closed; None until
    /// gmode says.
    pub fn version_label(&self) -> Option<String> {
        self.game.version.as_ref().map(|v| format!("v{v}"))
    }

    /// The footer strip for a panel `width` wide.
    pub fn footer(&self, width: f32, measure: &dyn Fn(&str) -> f32) -> footer::Footer {
        footer::Footer::new(
            &self.game,
            &self.context,
            &self.usage,
            self.spend.as_ref(),
            width,
            measure,
        )
    }
}

/// What the console keeps across restarts, next to the game's own state.
#[derive(Default, Serialize, Deserialize)]
struct UiState {
    open: bool,
    attach: bool,
    input: String,
    /// [`View::cursor`]; None (an older console's state) puts it at the end.
    #[serde(default)]
    cursor: Option<usize>,
    #[serde(default)]
    view: Tab,
    /// [`View::busy_since`]: the timer carries on through a restart in the middle of a turn.
    #[serde(default)]
    busy_since: Option<SystemTime>,
}

/// Why the game owes a capture.
#[derive(Debug)]
enum Owed {
    /// gmode asked (`gmode screenshot`): answer it with its id.
    Reply(u64),
    /// A prompt waits for its attachment.
    Prompt(String),
}

/// The game's end of gmode. It's `Send + Sync`, so it fits in an ECS resource, and nothing in it waits on the
/// network: [`Client::poll`] it once a frame, feed it [`Input`], draw its [`View`].
pub struct Client {
    view: View,
    conn: Option<Connection>,
    dir: Option<PathBuf>,
    events: Vec<Event>,
    owed: HashMap<CaptureId, (Owed, PathBuf, Instant)>,
    next_capture: u64,
    quit: bool,
    exited: bool,
    /// The link has been up at least once: losing it is "lost", not "couldn't connect".
    was_connected: bool,
    beads_due: bool,
    beads_asked: Option<Instant>,
    /// The game's own lines ([`Client::note`]) waiting for gmode's transcript replay to end.
    notes: Vec<Line>,
    revision: u64,
    started: Instant,
    /// The prompts sent so far, for Up and Down.
    history: History,
}

impl Default for Client {
    fn default() -> Self {
        Client::inert()
    }
}

impl Client {
    /// Connects to gmode when it launched the game (`GMODE_ADDR` is set), keeping files in `GMODE_DIR` (else
    /// `.gmode` in the working directory); otherwise an inert client.
    pub fn from_env() -> Client {
        Client::from_vars(|k| std::env::var(k).ok())
    }

    /// [`Client::from_env`] with the variables looked up by `var`.
    pub fn from_vars(var: impl Fn(&str) -> Option<String>) -> Client {
        let Some(addr) = var(ADDR_ENV).filter(|a| !a.is_empty()) else {
            return Client::inert();
        };
        let dir = var(DIR_ENV)
            .filter(|d| !d.is_empty())
            .map_or_else(|| PathBuf::from(".gmode"), PathBuf::from);
        Client::connect(addr, dir)
    }

    /// Connects to gmode at `addr` (from a background thread), with the console's and the game's files in `dir`.
    pub fn connect(addr: impl Into<String>, dir: impl Into<PathBuf>) -> Client {
        let dir = dir.into();
        let dir = std::path::absolute(&dir).unwrap_or(dir);
        let _ = std::fs::create_dir_all(&dir);
        let ui: UiState = std::fs::read_to_string(dir.join(UI_FILE))
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default();
        let mut c = Client::inert();
        c.view = View {
            link: Link::Connecting,
            open: ui.open,
            tab: ui.view,
            cursor: ui
                .cursor
                .filter(|&at| ui.input.is_char_boundary(at))
                .unwrap_or(ui.input.len()),
            input: ui.input,
            attach: ui.attach,
            busy_since: ui.busy_since,
            ..View::default()
        };
        c.conn = Some(Connection::start(addr.into()));
        c.dir = Some(dir);
        c
    }

    /// A client for a game running without gmode: it does nothing, and an adapter draws nothing.
    pub fn inert() -> Client {
        Client {
            view: View::default(),
            conn: None,
            dir: None,
            events: Vec::new(),
            owed: HashMap::new(),
            next_capture: 0,
            quit: false,
            exited: false,
            was_connected: false,
            beads_due: true,
            beads_asked: None,
            notes: Vec::new(),
            revision: 0,
            started: Instant::now(),
            history: History::default(),
        }
    }

    /// Whether the game runs under gmode. When it doesn't, the console isn't drawn and takes no keys.
    pub fn is_active(&self) -> bool {
        self.view.link != Link::Inert
    }

    /// Where gmode wants the game's files (`GMODE_DIR`): the place for the state that must survive a restart.
    /// None without gmode.
    pub fn data_dir(&self) -> Option<&Path> {
        self.dir.as_deref()
    }

    /// The read model to draw.
    pub fn view(&self) -> &View {
        &self.view
    }

    /// Goes up whenever the view may have changed, for engines that rebuild their UI only on change (the spinner
    /// and the caret move with time alone: see [`Client::spinner`]).
    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// gmode asked the game to save and quit for a restart: save the game's state, call [`Client::exit`] and exit.
    pub fn quit_requested(&self) -> bool {
        self.quit
    }

    /// `|`, `/`, `-`, `\`, turning 8 times a second: for the status line and the hint.
    pub fn spinner(&self) -> &'static str {
        ["|", "/", "-", "\\"][(self.started.elapsed().as_secs_f64() * 8.0) as usize % 4]
    }

    /// Whether the input's caret shows now (it blinks once a second).
    pub fn caret_on(&self) -> bool {
        ((self.started.elapsed().as_secs_f64() * 2.0) as u64).is_multiple_of(2)
    }

    /// Handles what gmode sent since the last call and returns what the game must act on. Call it every frame (more
    /// often is fine); it never waits.
    pub fn poll(&mut self) -> Vec<Event> {
        let incoming = match &self.conn {
            Some(conn) => conn.drain(),
            None => return std::mem::take(&mut self.events),
        };
        for msg in incoming {
            self.changed();
            match msg {
                Incoming::Connected => {
                    // gmode replays the transcript next
                    self.view.link = Link::Connected;
                    self.was_connected = true;
                    self.view.replaying = true;
                    self.beads_due = true;
                    self.view.transcript.clear();
                    self.history.clear();
                    self.view.unread = 0;
                }
                Incoming::Reconnecting => {
                    // gmode may be replacing itself (`gmode upgrade`): it replays everything once the link is back
                    self.view.host = HostState::default();
                    self.view.link = Link::Connecting;
                }
                Incoming::Disconnected => {
                    self.view.host = HostState::default();
                    let text = if self.was_connected {
                        "Lost the connection to gmode (another game took it, or gmode stopped)."
                    } else {
                        "Couldn't connect to gmode."
                    };
                    self.view.link = Link::Lost;
                    self.push(LineKind::Error, text);
                }
                Incoming::Msg(msg) => self.on_message(*msg),
            }
        }
        let late: Vec<CaptureId> = self
            .owed
            .iter()
            .filter(|(_, (_, _, at))| at.elapsed() > CAPTURE_TIMEOUT)
            .map(|(id, _)| *id)
            .collect();
        for id in late {
            self.screenshot_done(id, Err("the game didn't save it within 5 s".into()));
        }
        self.flush_notes();
        self.tick();
        std::mem::take(&mut self.events)
    }

    /// Shows a line of the game's own in the console: an adapter's news, such as a saved state that didn't load.
    /// It's the console's alone (gmode doesn't keep it, so the next game won't show it) and counts as news while the
    /// console is closed. A line given before gmode has replayed its transcript waits for the replay, which would
    /// otherwise wipe it. Inert: nothing.
    pub fn note(&mut self, kind: LineKind, text: &str) {
        if !self.is_active() {
            return;
        }
        self.notes.push(Line::new(kind, text));
        self.flush_notes();
    }

    /// Shows the waiting notes once the transcript is gmode's replay plus what came after it (or there's no gmode
    /// to replay one).
    fn flush_notes(&mut self) {
        let settled = match self.view.link {
            Link::Connected => !self.view.replaying,
            Link::Lost => true,
            Link::Inert | Link::Connecting => false,
        };
        if !settled || self.notes.is_empty() {
            return;
        }
        for line in std::mem::take(&mut self.notes) {
            self.view.transcript.push(line);
            if !self.view.open {
                self.view.unread += 1;
            }
        }
        self.changed();
    }

    /// One message from gmode.
    fn on_message(&mut self, msg: ToGame) {
        match msg {
            ToGame::Info(info) => self.view.game = info,
            ToGame::Entry(entry) => {
                if let Entry::User { text, .. } = &entry {
                    self.history.add(text);
                }
                self.view.transcript.push(Line::from_entry(entry));
                if !self.view.open && !self.view.replaying {
                    self.view.unread += 1;
                }
            }
            ToGame::State(state) => {
                let new_prompt = state.permission.as_ref().map(|p| &p.request_id)
                    != self.view.host.permission.as_ref().map(|p| &p.request_id);
                if state.permission.is_some() && new_prompt {
                    // a permission prompt opens the console on itself
                    self.view.open = true;
                    self.view.tab = Tab::Console;
                }
                if state.busy {
                    self.view.busy_since.get_or_insert_with(SystemTime::now);
                } else {
                    self.view.busy_since = None;
                }
                self.view.host = state;
                self.view.replaying = false;
            }
            ToGame::SaveAndQuit => {
                if !self.quit {
                    self.quit = true;
                    self.events.push(Event::SaveAndQuit);
                }
            }
            ToGame::Usage(usage) => self.view.usage = usage,
            ToGame::Spend(spend) => self.view.spend = Some(spend),
            ToGame::Context(context) => self.view.context = context,
            ToGame::Changelog(log) => {
                self.view.changes.clear();
                self.view.versions = log.changes.len();
                for c in log.changes {
                    let heading = format!("v{}   {}", c.version, c.time);
                    self.view
                        .changes
                        .push(Line::new(LineKind::Status, &heading));
                    let note = format!("  {}", c.note);
                    self.view.changes.push(Line::new(LineKind::Claude, &note));
                }
            }
            ToGame::Beads(list) => self.view.beads.set_list(list),
            ToGame::BeadDetail(detail) => self.view.beads.set_detail(detail),
            ToGame::Screenshot { id, path } => self.owe(Owed::Reply(id), PathBuf::from(path)),
            // the connection ends next, for good: the link won't reconnect
            ToGame::Replaced => {}
        }
    }

    /// Queues a capture for the game.
    fn owe(&mut self, why: Owed, path: PathBuf) {
        self.next_capture += 1;
        let id = CaptureId(self.next_capture);
        self.events.push(Event::Capture(Capture {
            id,
            path: path.clone(),
        }));
        self.owed.insert(id, (why, path, Instant::now()));
    }

    /// The game saved (or failed to save) the capture `id`. For `gmode screenshot`, gmode hears back; for an F2
    /// prompt, the prompt goes to Claude, with the screenshot when there is one. Unknown or late ids are ignored.
    pub fn screenshot_done(&mut self, id: CaptureId, result: Result<(), String>) {
        let Some((why, path, _)) = self.owed.remove(&id) else {
            return;
        };
        self.changed();
        match why {
            Owed::Reply(id) => self.send_or_complain(FromGame::ScreenshotDone {
                id,
                error: result.err(),
            }),
            Owed::Prompt(text) => {
                let screenshot = match result {
                    Ok(()) => Some(path),
                    Err(e) => {
                        self.push(LineKind::Error, &format!("No screenshot attached: {e}"));
                        None
                    }
                };
                self.prompt(&text, screenshot.as_deref());
            }
        }
    }

    /// One frame's keys and wheel. Returns true while the console has the keyboard (it's open, or it was just
    /// toggled), when the game should ignore its own keys. Inert: always false.
    pub fn input(&mut self, input: &Input) -> bool {
        if !self.is_active() || self.exited {
            return false;
        }
        if !input.is_empty() {
            self.changed();
        }
        let taken = self.keys(input);
        self.tick();
        taken
    }

    fn keys(&mut self, input: &Input) -> bool {
        if input.toggle {
            self.view.open = !self.view.open;
            self.view.unread = 0;
            self.beads_due = true;
            // the toggle key's own character, and anything else typed this frame, isn't input
            return true;
        }
        if input.attach {
            self.view.attach = !self.view.attach;
        }
        if input.upgrade {
            self.upgrade();
        } else if input.restart {
            self.restart();
        }
        if !self.view.open {
            return false;
        }
        if input.tab {
            self.view.tab = self.view.tab.next();
            self.beads_due = true;
        }
        match self.view.tab {
            Tab::Beads => {
                self.beads_keys(input);
                return true;
            }
            Tab::Changes => {
                self.changes_keys(input);
                return true;
            }
            Tab::Console => {}
        }

        let permission = self.view.host.permission.clone();
        for &c in &input.chars {
            if permission.is_some() {
                match c {
                    'y' | 'Y' => self.answer(true),
                    'n' | 'N' => self.answer(false),
                    _ => {}
                }
            } else if c != '`' && !c.is_control() {
                self.view.input.insert(self.view.cursor, c);
                self.view.cursor += c.len_utf8();
                self.history.leave();
            }
        }
        if input.backspace {
            if let Some(c) = self.view.input[..self.view.cursor].chars().next_back() {
                self.view.cursor -= c.len_utf8();
                self.view.input.remove(self.view.cursor);
            }
            self.history.leave();
        }
        self.move_cursor(input);
        if permission.is_none() && (input.up || input.down) {
            let before = self.view.input.clone();
            if input.up {
                self.history.older(&mut self.view.input);
            }
            if input.down {
                self.history.newer(&mut self.view.input);
            }
            // a prompt brought back is edited from its end
            if self.view.input != before {
                self.view.cursor = self.view.input.len();
            }
        }
        if input.enter && permission.is_none() && !self.view.input.trim().is_empty() {
            self.submit();
        }
        if input.escape {
            if self.view.host.busy {
                self.interrupt();
            } else {
                self.view.open = false;
            }
        }
        if input.wheel != 0.0 {
            self.view
                .transcript
                .scroll_by((input.wheel * 3.0).round() as isize);
        }
        let page = self.view.transcript.page();
        if input.page_up {
            self.view.transcript.scroll_by(page);
        }
        if input.page_down {
            self.view.transcript.scroll_by(-page);
        }
        true
    }

    /// Left and Right, by a character or (with Alt) a word.
    fn move_cursor(&mut self, input: &Input) {
        let View {
            input: line,
            cursor,
            ..
        } = &mut self.view;
        if input.left {
            *cursor = if input.by_word {
                text::word_left(line, *cursor)
            } else {
                let last = line[..*cursor].chars().next_back();
                *cursor - last.map_or(0, char::len_utf8)
            };
        }
        if input.right {
            *cursor = if input.by_word {
                text::word_right(line, *cursor)
            } else {
                let next = line[*cursor..].chars().next();
                *cursor + next.map_or(0, char::len_utf8)
            };
        }
    }

    /// The Changes view's keys: Up/Down, the wheel and PageUp/PageDown scroll, Esc closes the console.
    fn changes_keys(&mut self, input: &Input) {
        let log = &mut self.view.changes;
        let page = log.page();
        let mut delta = (input.wheel * 3.0).round() as isize;
        for (pressed, lines) in [
            (input.up, 1),
            (input.down, -1),
            (input.page_up, page),
            (input.page_down, -page),
        ] {
            if pressed {
                delta += lines;
            }
        }
        log.scroll_by(delta);
        if input.escape {
            self.view.open = false;
        }
    }

    /// The Beads view's keys: Up/Down (and the wheel, PageUp/PageDown) select or scroll a bead, Enter opens, Esc or
    /// Backspace goes back, `c` puts `Work on <id>: <title>` in the console's input. Esc in the list closes the
    /// console. Typed characters go nowhere else.
    fn beads_keys(&mut self, input: &Input) {
        let step = |up: bool, down: bool, n: isize| {
            if up {
                -n
            } else if down {
                n
            } else {
                0
            }
        };
        let delta = step(input.up, input.down, 1)
            + step(input.page_up, input.page_down, self.view.beads.page())
            - (input.wheel * 3.0).round() as isize;
        if let Some(det) = &self.view.beads.detail {
            if input.chars.iter().any(|c| matches!(c, 'c' | 'C')) {
                self.view.input = format!("Work on {}: {}", det.id, det.title);
                self.view.cursor = self.view.input.len();
                self.view.tab = Tab::Console;
                self.history.leave();
            } else if input.escape || input.backspace {
                self.view.beads.close_detail();
            } else {
                self.view.beads.scroll_detail(delta);
            }
            return;
        }
        self.view.beads.move_by(delta);
        if input.enter {
            if let Some(id) = self.view.beads.open() {
                self.request_bead_detail(&id);
            }
        } else if input.escape {
            self.view.open = false;
        }
    }

    /// Asks gmode for the beads while the Beads view is open: on opening it, and every 10 s while it stays open.
    fn tick(&mut self) {
        let v = &self.view;
        if v.open
            && v.tab == Tab::Beads
            && v.connected()
            && (self.beads_due
                || self
                    .beads_asked
                    .is_none_or(|at| at.elapsed() >= BEADS_EVERY))
        {
            self.beads_due = false;
            self.beads_asked = Some(Instant::now());
            self.request_beads();
        }
    }

    // ---- actions, for adapters with widgets of their own (the keys above use them too) ----

    /// Opens or closes the console.
    pub fn set_open(&mut self, open: bool) {
        if self.is_active() && self.view.open != open {
            self.view.open = open;
            self.view.unread = 0;
            self.beads_due = true;
            self.changed();
        }
    }

    /// Sends what's in the input as a prompt, as Enter does: with a screenshot when F2 is on, which first comes back
    /// from [`Client::poll`] as an [`Event::Capture`] for the game to save.
    pub fn submit(&mut self) {
        if !self.is_active() {
            return;
        }
        let text = std::mem::take(&mut self.view.input).trim().to_string();
        self.view.cursor = 0;
        self.view.transcript.scroll_to_bottom();
        self.history.leave();
        self.changed();
        if !self.view.connected() {
            self.push(
                LineKind::Error,
                "Not connected to gmode, so there's no Claude to send that to.",
            );
            return;
        }
        if self.view.attach {
            self.view.attach = false;
            let path = self.dir.clone().unwrap_or_default().join(ATTACH_FILE);
            self.owe(Owed::Prompt(text), path);
        } else {
            self.prompt(&text, None);
        }
    }

    /// Sends a prompt to Claude, with the absolute path of a PNG to attach.
    pub fn prompt(&mut self, text: &str, screenshot: Option<&Path>) {
        self.send_or_complain(FromGame::Prompt {
            text: text.to_string(),
            screenshot: screenshot.map(|p| p.display().to_string()),
        });
    }

    /// Answers the pending permission prompt, if there is one.
    pub fn answer(&mut self, allow: bool) {
        if let Some(p) = self.view.host.permission.take() {
            self.changed();
            self.send_or_complain(FromGame::Answer {
                request_id: p.request_id,
                allow,
            });
        }
    }

    /// Interrupts Claude's turn (and drops the prompts queued behind it).
    pub fn interrupt(&mut self) {
        self.send_or_complain(FromGame::Interrupt);
    }

    /// Asks gmode to rebuild and restart the game, as F5 does.
    pub fn restart(&mut self) {
        self.send_or_complain(FromGame::Restart);
    }

    /// Asks gmode to build itself and switch to the new build, as Shift+F5 does (`gmode upgrade`).
    pub fn upgrade(&mut self) {
        self.send_or_complain(FromGame::Upgrade);
    }

    /// Asks gmode for the beads list (it answers with one under 10 s old, else a fresh one).
    pub fn request_beads(&mut self) {
        self.send_or_complain(FromGame::Beads);
    }

    /// Asks gmode for one bead in full.
    pub fn request_bead_detail(&mut self, id: &str) {
        self.send_or_complain(FromGame::BeadDetail { id: id.into() });
    }

    /// The game is about to exit, its own state saved: saves the console's state for the next game and, unless gmode
    /// asked for this exit ([`Event::SaveAndQuit`]), tells gmode the player quit, which stops gmode too. Waits
    /// for the queued messages to be written (a few milliseconds), then hangs up. Inert, or a second call: nothing.
    pub fn exit(&mut self) {
        if !self.is_active() || self.exited {
            return;
        }
        self.exited = true;
        self.save_ui();
        if let Some(mut conn) = self.conn.take() {
            if !self.quit {
                conn.send(FromGame::Quit);
            }
            conn.close();
        }
    }

    /// Keeps the console's own state (open, the view, F2, the unsent input) for the next game.
    fn save_ui(&self) {
        let Some(dir) = &self.dir else { return };
        let ui = UiState {
            open: self.view.open,
            attach: self.view.attach,
            input: self.view.input.clone(),
            cursor: Some(self.view.cursor),
            view: self.view.tab,
            busy_since: self.view.busy_since,
        };
        let _ = std::fs::write(
            dir.join(UI_FILE),
            serde_json::to_string(&ui).unwrap_or_default(),
        );
    }

    // ---- pages to draw ----

    /// The transcript lines that fit in `rows` lines `width` wide by `measure`, at the scroll position. Remembers
    /// `rows` for PageUp and PageDown.
    pub fn transcript_page(
        &mut self,
        width: f32,
        rows: usize,
        measure: &dyn Fn(&str) -> f32,
    ) -> Page<'_> {
        self.view.transcript.page_for(width, rows, measure)
    }

    /// The changelog's visible lines, as [`Client::transcript_page`] gives the transcript's.
    pub fn changes_page(
        &mut self,
        width: f32,
        rows: usize,
        measure: &dyn Fn(&str) -> f32,
    ) -> Page<'_> {
        self.view.changes.page_for(width, rows, measure)
    }

    /// The Beads list in `rows` lines, scrolled to keep the selection in view.
    pub fn beads_list_page(&mut self, rows: usize) -> ListPage<'_> {
        self.view.beads.list_page(rows)
    }

    /// The opened bead in `rows` lines `width` wide (body lines `indent` narrower: [`beads::INDENT`] in the
    /// reference console), or None when no bead is open.
    pub fn beads_detail_page(
        &mut self,
        width: f32,
        indent: f32,
        rows: usize,
        measure: &dyn Fn(&str) -> f32,
    ) -> Option<DetailPage<'_>> {
        self.view.beads.detail_page(width, indent, rows, measure)
    }

    // ----

    fn send_or_complain(&mut self, msg: FromGame) {
        match &self.conn {
            Some(conn) if self.view.connected() => conn.send(msg),
            _ => self.push(LineKind::Error, "Not connected to gmode."),
        }
    }

    /// Adds the console's own line to the transcript (an inert console has none).
    fn push(&mut self, kind: LineKind, text: &str) {
        if !self.is_active() {
            return;
        }
        self.view.transcript.push(Line::new(kind, text));
        self.changed();
    }

    fn changed(&mut self) {
        self.revision += 1;
    }
}

#[cfg(test)]
mod tests;
