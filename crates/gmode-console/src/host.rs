//! The supervisor: owns the `claude` process, `cargo build` and the game process, and serves the game and the CLI
//! subcommands over one local TCP socket (see the `gmode-protocol` crate).

use crate::autocompact;
use crate::changelog;
use crate::claude::{self, Action};
use crate::context;
use crate::project::Project;
use crate::upgrade::{self, Handover};
use crate::{beads, prompt, spend, usage, version};
use anyhow::{Context, Result, bail};
use gmode_protocol::{
    CliRequest, CliResponse, Entry, FromGame, GameInfo, Hello, HostState, Permission, ToGame,
};
use serde_json::Value;
use std::collections::{HashMap, VecDeque};
use std::io::{Read as _, Seek as _, Write as _};
use std::os::fd::{AsRawFd, FromRawFd, RawFd};
use std::os::unix::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::process::Command;
use tokio::sync::{Notify, mpsc, oneshot, watch};
use tokio::time::timeout;

/// Console lines kept for replay to a game that connects.
const TRANSCRIPT_CAP: usize = 500;
/// The game's output, in `.gmode/`: the game writes it straight there (no pipe through gmode, so a gmode replacing
/// itself doesn't cut the game off), and `gmode log` reads its tail.
const GAME_LOG: &str = "game.log";
/// How long claude gets to exit once its stdin is closed, before an upgrade's switch kills it.
const CLAUDE_GRACE: Duration = Duration::from_secs(3);
/// How long, after an upgrade, the new gmode waits for the game to reconnect before restarting it anyway (when it
/// was built against other protocol or console crates).
const RECONNECT_WAIT: Duration = Duration::from_secs(5);
/// claude stderr lines kept to explain an exit.
const STDERR_CAP: usize = 30;
/// How long a game gets to save and exit before it's killed.
const QUIT_GRACE: Duration = Duration::from_secs(3);
/// How long a new game gets to connect.
const HELLO_TIMEOUT: Duration = Duration::from_secs(20);
/// A game that dies this soon after connecting counts as a failed restart, not a crash later on.
const BOOT_GRACE: Duration = Duration::from_millis(800);

/// Claude's model when neither `--model` nor the gmode metadata says.
const DEFAULT_MODEL: &str = "sonnet";
/// Claude's permission mode when neither `--permission-mode`, `GMODE_PERMISSION_MODE` nor the gmode metadata says.
const DEFAULT_PERMISSION_MODE: &str = "auto";

#[derive(clap::Args, Clone, Debug)]
pub struct RunArgs {
    /// The Claude model for the agent [default: the gmode metadata's `model`, else sonnet].
    #[arg(long)]
    pub model: Option<String>,
    /// Claude's permission mode: auto (a classifier lets safe steps through and stops risky ones), acceptEdits
    /// (asks before every command but cargo, gmode and bd), bypassPermissions (never asks) or default [default: the
    /// gmode metadata's `permission-mode`, else auto].
    #[arg(long, env = "GMODE_PERMISSION_MODE")]
    pub permission_mode: Option<String>,
    /// The claude binary to run.
    #[arg(long, env = "GMODE_CLAUDE_BIN", default_value = "claude")]
    pub claude_bin: String,
    /// Don't build and launch the game at startup (the first `gmode restart` does).
    #[arg(long)]
    pub no_game: bool,
    /// Don't read the plan's quota from api.anthropic.com (so does GMODE_USAGE=off); claude's rate_limit_event
    /// lines still update it.
    #[arg(long)]
    pub no_usage: bool,
    /// The game's package, when the workspace has several (`gmode -p gmode-demo-raylib`): overrides every
    /// discovery rule, including the workspace's `[workspace.metadata.gmode] package`.
    #[arg(short = 'p', long = "package")]
    pub package: Option<String>,
    /// Compact an idle conversation of at least this many tokens shortly before its prompt cache expires; 0 never
    /// does [default: the gmode metadata's `autocompact-above`, else 100000].
    #[arg(long, env = "GMODE_AUTOCOMPACT_ABOVE", value_name = "TOKENS")]
    pub autocompact_above: Option<u64>,
    /// The bd binary the Beads view runs.
    #[arg(long, env = "GMODE_BD_BIN", default_value = "bd")]
    pub bd_bin: String,
}

impl RunArgs {
    /// Whether to read the usage endpoint: not with `--no-usage` or `GMODE_USAGE=off`.
    fn usage_endpoint(&self) -> bool {
        !self.no_usage && std::env::var("GMODE_USAGE").map_or(true, |v| v != "off")
    }

    /// Claude's model and permission mode: the flags, else the gmode metadata, else the defaults.
    fn model_and_mode(&self, project: &Project) -> (String, String) {
        let model = self
            .model
            .clone()
            .or_else(|| project.config.model.clone())
            .unwrap_or_else(|| DEFAULT_MODEL.into());
        let mode = self
            .permission_mode
            .clone()
            .or_else(|| project.config.permission_mode.clone())
            .unwrap_or_else(|| DEFAULT_PERMISSION_MODE.into());
        (model, mode)
    }
}

/// The `claude` command line gmode would start in the project around `cwd` (for checking, not run): the binary and
/// its arguments, each on a line, the system prompt last.
pub fn claude_command(args: &RunArgs, cwd: &Path) -> Result<String> {
    let project = Project::discover_package(cwd, args.package.as_deref())?;
    let (model, mode) = args.model_and_mode(&project);
    let prompt = prompt::system_prompt(&project, beads::has_beads(&project.root));
    let session = std::fs::read_to_string(project.root.join(".gmode/session")).ok();
    let launch = claude::Launch {
        bin: &args.claude_bin,
        model: &model,
        mode: &mode,
        prompt: "<the system prompt below>",
        resume: session.as_deref().map(str::trim).filter(|s| !s.is_empty()),
        root: &project.root,
        add_dirs: &project.add_dirs(),
        addr: "<gmode's address>",
    };
    Ok(format!(
        "in {}:\n{} {}\n\nthe system prompt:\n{prompt}",
        project.root.display(),
        launch.bin,
        launch
            .args()
            .iter()
            .map(|a| if a.contains([' ', '(', '*', '<']) {
                format!("'{a}'")
            } else {
                a.clone()
            })
            .collect::<Vec<_>>()
            .join(" ")
    ))
}

/// How often gmode looks whether the idle conversation is due for compaction.
const AUTOCOMPACT_EVERY: Duration = Duration::from_secs(5);

pub struct Host {
    root: PathBuf,
    dir: PathBuf,
    addr: String,
    port: u16,
    /// The listening socket, kept open across an upgrade's `exec`.
    listener_fd: RawFd,
    /// The binary this process runs, opened at startup: a build may replace the file it was started from, and an
    /// upgrade copies this one aside for a rollback.
    self_exe: Option<std::fs::File>,
    /// The installed copy (`~/.cargo/bin/gmode`) the first gmode of this session was started from, kept up to date
    /// by upgrades; None when it was started from a target dir.
    installed: Option<PathBuf>,
    args: RunArgs,
    /// Claude's model and permission mode: the flags, else the gmode metadata, else the defaults.
    model: String,
    permission_mode: String,
    /// The game as `cargo metadata` last described it: read at startup and again before each build.
    project: Mutex<Arc<Project>>,
    /// Where the Rust toolchain keeps the host's libraries (`libstd-*.dylib`), for games that link Rust dylibs
    /// (Bevy's `dynamic_linking`).
    sysroot_lib: Option<PathBuf>,
    inner: Mutex<Inner>,
    log: Mutex<GameLog>,
    restart_lock: tokio::sync::Mutex<()>,
    /// One `gmode upgrade` build at a time.
    upgrade_lock: tokio::sync::Mutex<()>,
    /// Counts game hellos, so a restart can wait for the new game's.
    hellos: watch::Sender<u64>,
    quit: Notify,
    /// gmode's own stdout, printed off the runtime so a slow terminal never stalls a reader loop.
    out: std::sync::mpsc::Sender<String>,
    /// The plan's quota.
    usage: Arc<usage::Meter>,
    /// bd's list, cached.
    beads: beads::Beads,
    /// Writes to `.gmode/` files, in order, off the reader loops.
    files: mpsc::UnboundedSender<FileOp>,
}

/// A write for the files task.
enum FileOp {
    Append(PathBuf, String),
    Write(PathBuf, String),
    /// Answers once everything before it is written.
    Flush(oneshot::Sender<()>),
}

#[derive(Default)]
struct Inner {
    transcript: VecDeque<Entry>,
    game_conn: Option<(u64, mpsc::UnboundedSender<String>)>,
    next_conn: u64,
    claude: Option<Claude>,
    next_gen: u64,
    session_id: Option<String>,
    busy: bool,
    /// User messages waiting for the running turn to end.
    queue: VecDeque<Value>,
    pending: Vec<Pending>,
    cost_usd: Option<f64>,
    restarting: bool,
    game: Option<GameProc>,
    /// How the last game ended when nobody asked it to, until a restart reports it.
    last_exit: Option<String>,
    next_shot: u64,
    shots: HashMap<u64, (u64, oneshot::Sender<Result<(), String>>)>,
    shutting_down: bool,
    /// The game said the player closed it: it has saved and is on its way out.
    game_quit: bool,
    /// The running claude process's turn, for its cost.
    turn: spend::Turn,
    /// The version of the build the game runs, for [`ToGame::Info`].
    version: Option<String>,
    /// What the turns cost, by conversation and day.
    ledger: spend::Ledger,
    /// How full the conversation is.
    context: context::Meter,
    /// The versions built.
    changelog: changelog::Changelog,
    /// The prompt of the running turn: what a build during it is for, unless `gmode restart -m` says.
    asked: Option<String>,
    /// A gmode built by `gmode upgrade`, to switch to when Claude's turn ends.
    switch: Option<Next>,
    /// The switch is under way: prompts wait for the new gmode.
    switching: bool,
    /// What the running game's protocol and console crates were built from (see [`version::dirs_hash`]).
    client_hash: Option<String>,
}

/// A gmode built and waiting to take over.
#[derive(Clone)]
struct Next {
    bin: PathBuf,
    version: String,
}

struct Claude {
    generation: u64,
    tx: mpsc::UnboundedSender<String>,
    kill: Option<oneshot::Sender<()>>,
    /// Turns true once the process has exited.
    exited: watch::Receiver<bool>,
    resumed: bool,
    got_init: bool,
}

impl Claude {
    fn send(&self, msg: &Value) {
        let _ = self.tx.send(format!("{msg}\n"));
    }
}

struct Pending {
    request_id: String,
    tool: String,
    summary: String,
    input: Value,
}

/// A game process gmode started (or took over from the gmode it replaced: it's this process's child either way).
/// `phase` says what its exit means. A thread of its own waits for it (`waitpid`), since a gmode that took it over
/// has no other handle on it.
struct GameProc {
    generation: u64,
    pid: u32,
    phase: Arc<AtomicU8>,
    exited: watch::Receiver<Option<String>>,
}

impl GameProc {
    /// Kills it (SIGKILL), unless it has exited already.
    fn kill(&self) {
        if self.exited.borrow().is_none() {
            // SAFETY: kill(2) on our own child's pid, which isn't reaped (and so not reused) while `exited` is None
            unsafe {
                libc::kill(self.pid as libc::pid_t, libc::SIGKILL);
            }
        }
    }
}

const STARTING: u8 = 0;
const RUNNING: u8 = 1;
const STOPPING: u8 = 2;

/// gmode's own lines in the game's log (`=== game started ===`), appended beside the game's output.
struct GameLog {
    path: PathBuf,
    file: Option<std::fs::File>,
}

pub fn run(args: RunArgs, taken: upgrade::Taken) -> Result<()> {
    if let Some(path) = &taken.handover {
        upgrade::arm(path);
    }
    let result = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(anyhow::Error::from)
        .and_then(|rt| rt.block_on(serve(args, &taken)));
    // a gmode taking over that couldn't start goes back to the one it replaced (this returns only if it can't)
    if let (Err(e), Some(path)) = (&result, &taken.handover)
        && upgrade::starting()
    {
        upgrade::rollback(path, &format!("{e:#}"));
    }
    result
}

async fn serve(args: RunArgs, taken: &upgrade::Taken) -> Result<()> {
    let handover = match &taken.handover {
        Some(path) => Some(Handover::read(path).map_err(anyhow::Error::msg)?),
        None => None,
    };
    if taken.fail_startup && handover.is_some() {
        panic!(
            "{} is set: this gmode fails its startup on purpose",
            upgrade::FAIL_STARTUP_ENV
        );
    }
    let project = Project::discover_package(&std::env::current_dir()?, args.package.as_deref())?;
    let root = project.root.clone();
    let dir = root.join(".gmode");
    std::fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
    // gmode's files ignore themselves, so the project's own .gitignore needn't know about them
    let ignore = dir.join(".gitignore");
    if !ignore.exists() {
        std::fs::write(&ignore, "*\n").with_context(|| format!("writing {}", ignore.display()))?;
    }
    let port_file = dir.join("port");
    let listener = match &handover {
        // the socket the gmode before this one listened on: the game reconnects to the same port
        Some(h) => {
            // SAFETY: the handover names the descriptor the previous image left open across exec for this
            let std_listener = unsafe { std::net::TcpListener::from_raw_fd(h.listener_fd) };
            upgrade::set_cloexec(h.listener_fd, true)
                .with_context(|| format!("the listening socket (descriptor {})", h.listener_fd))?;
            std_listener.set_nonblocking(true)?;
            let l = TcpListener::from_std(std_listener)?;
            let port = l.local_addr()?.port();
            if port != h.port {
                bail!(
                    "descriptor {} listens on port {port}, not {}",
                    h.listener_fd,
                    h.port
                );
            }
            l
        }
        None => {
            if let Some(port) = std::fs::read_to_string(&port_file)
                .ok()
                .and_then(|p| p.trim().parse::<u16>().ok())
                && std::net::TcpStream::connect(("127.0.0.1", port)).is_ok()
            {
                bail!(
                    "gmode is already running in {} (port {port})",
                    root.display()
                );
            }
            TcpListener::bind("127.0.0.1:0").await?
        }
    };
    let port = listener.local_addr()?.port();
    std::fs::write(&port_file, format!("{port}\n"))?;
    let session_id = std::fs::read_to_string(dir.join("session"))
        .ok()
        .map(|s| s.trim().to_string());
    let log_path = dir.join(GAME_LOG);
    if handover.is_none() {
        // a new session's log; a gmode taking over goes on with the one the game writes to
        let _ = std::fs::File::create(&log_path);
    }
    let log_file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_path)
        .ok();
    let ledger = spend::Ledger::load(&dir);
    let exe = std::env::current_exe().ok();
    let self_exe = exe.as_deref().and_then(|e| std::fs::File::open(e).ok());
    let installed = match &handover {
        Some(h) => h.installed.clone(),
        None => exe.as_deref().and_then(upgrade::installed_path),
    };

    let (out, out_rx) = std::sync::mpsc::channel::<String>();
    std::thread::spawn(move || {
        let mut stdout = std::io::stdout();
        for line in out_rx {
            let _ = writeln!(stdout, "{line}");
        }
    });

    let (files, files_rx) = mpsc::unbounded_channel::<FileOp>();
    let usage = Arc::new(usage::Meter::new(args.usage_endpoint()));
    let (model, permission_mode) = args.model_and_mode(&project);
    let sysroot_lib = sysroot_lib(&root);
    let mut inner = Inner {
        session_id: session_id.filter(|s| !s.is_empty()),
        ledger,
        changelog: changelog::Changelog::load(&dir),
        version: project.version.clone(),
        ..Default::default()
    };
    // the count belongs to the saved conversation: without one there is nothing in context
    if inner.session_id.is_some() {
        inner.context = context::Meter::load(&dir);
    }
    let beads = beads::Beads::default();
    if let Some(h) = &handover {
        inner.transcript = h.transcript.iter().cloned().collect();
        inner.queue = h.queue.iter().cloned().collect();
        inner.session_id = h.session_id.clone().or(inner.session_id);
        inner.cost_usd = h.cost_usd;
        inner.next_gen = h.next_gen;
        inner.version = h.game_version.clone();
        inner.last_exit = h.last_exit.clone();
        inner.client_hash = h.client_hash.clone();
        inner.context = h.context.clone();
        if let Some(u) = &h.usage {
            usage.restore(u);
        }
        if let Some(list) = &h.beads {
            beads.restore(list.clone());
        }
    }
    let host = Arc::new(Host {
        addr: format!("127.0.0.1:{port}"),
        port,
        listener_fd: listener.as_raw_fd(),
        self_exe,
        installed,
        root,
        dir,
        args,
        model,
        permission_mode,
        project: Mutex::new(Arc::new(project)),
        sysroot_lib,
        inner: Mutex::new(inner),
        log: Mutex::new(GameLog {
            path: log_path,
            file: log_file,
        }),
        restart_lock: Default::default(),
        upgrade_lock: Default::default(),
        hellos: watch::Sender::new(0),
        quit: Notify::new(),
        out,
        usage,
        beads,
        files,
    });
    tokio::spawn(write_files(host.clone(), files_rx));
    if let Some(game) = handover.as_ref().and_then(|h| h.game) {
        host.adopt_game(game);
    }
    {
        let p = host.project();
        let adapters: Vec<&str> = p.adapters.iter().map(|a| a.name.as_str()).collect();
        let took_over = match &handover {
            Some(h) => format!(
                "gmode {} ({}) took over from gmode {} in place (pid {})\n",
                env!("CARGO_PKG_VERSION"),
                exe.as_deref()
                    .map(|e| e.display().to_string())
                    .unwrap_or_default(),
                h.from_version,
                std::process::id()
            ),
            None => String::new(),
        };
        host.print(format!(
            "{took_over}gmode listening on {} in {} (model {}, permission mode {}); Ctrl-C to stop\nthe game: package \
             `{}`, binary `{}` ({}){}",
            host.addr,
            host.root.display(),
            host.model,
            host.permission_mode,
            p.package,
            p.bin,
            p.chosen,
            if adapters.is_empty() {
                "; no gmode adapter, so Claude's prompt has no engine notes".to_string()
            } else {
                format!("; engine notes from {}", adapters.join(", "))
            }
        ));
    }

    tokio::spawn(accept(host.clone(), listener));
    let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    let mut hup = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::hangup())?;
    // serving: from here on a failure is this gmode's own, not a failed upgrade
    upgrade::started();
    let (h, l) = (host.clone(), host.clone());
    usage::start(
        host.usage.clone(),
        move |u| h.send_game(ToGame::Usage(u)),
        move |line| l.print(line),
    );
    match handover {
        Some(h) => {
            if let Some(path) = &taken.handover {
                let _ = std::fs::remove_file(path);
            }
            let host = host.clone();
            tokio::spawn(async move { host.after_upgrade(h).await });
        }
        None if !host.args.no_game => {
            let h = host.clone();
            tokio::spawn(async move {
                if h.restart("startup", "Built when gmode started".into())
                    .await
                    .is_err()
                {
                    h.print(
                        "The game didn't start. Fix it and run `gmode restart` (or Ctrl-C).".into(),
                    );
                }
            });
        }
        None => {}
    }

    let idle = host.clone();
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(AUTOCOMPACT_EVERY);
        loop {
            tick.tick().await;
            idle.autocompact();
        }
    });

    tokio::select! {
        _ = tokio::signal::ctrl_c() => {}
        _ = term.recv() => {}
        _ = hup.recv() => {}
        _ = host.quit.notified() => {}
    }
    host.shutdown().await;
    let _ = std::fs::remove_file(&port_file);
    Ok(())
}

async fn accept(host: Arc<Host>, listener: TcpListener) {
    loop {
        match listener.accept().await {
            Ok((stream, _)) => {
                tokio::spawn(connection(host.clone(), stream));
            }
            Err(e) => {
                host.print(format!("accept failed: {e}"));
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        }
    }
}

async fn connection(host: Arc<Host>, stream: TcpStream) {
    let (r, mut w) = stream.into_split();
    let mut lines = BufReader::new(r).lines();
    let Ok(Some(first)) = lines.next_line().await else {
        return;
    };
    match gmode_protocol::parse::<Hello>(&first) {
        Ok(Hello::Game) => {
            let (tx, mut rx) = mpsc::unbounded_channel::<String>();
            tokio::spawn(async move {
                while let Some(l) = rx.recv().await {
                    if w.write_all(l.as_bytes()).await.is_err() {
                        break;
                    }
                }
            });
            let conn = host.attach_game(tx);
            while let Ok(Some(l)) = lines.next_line().await {
                match gmode_protocol::parse::<FromGame>(&l) {
                    Ok(msg) => host.from_game(msg).await,
                    Err(e) => host.print(format!("bad line from the game ({e}): {l}")),
                }
            }
            host.detach_game(conn);
        }
        Ok(Hello::Cli(req)) => {
            let upgrade = req == CliRequest::Upgrade;
            let resp = host.cli(req).await;
            let _ = w.write_all(gmode_protocol::line(&resp).as_bytes()).await;
            let _ = w.shutdown().await;
            // the command has its answer: with no turn running, the new gmode takes over now
            if upgrade && resp.ok {
                host.switch_when_idle();
            }
        }
        Err(e) => {
            let resp = CliResponse {
                ok: false,
                output: format!("bad hello ({e}): {first}"),
            };
            let _ = w.write_all(gmode_protocol::line(&resp).as_bytes()).await;
        }
    }
}

impl Host {
    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn project(&self) -> Arc<Project> {
        self.project
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Reads the project again (Claude may have added a crate, a dependency or a gmode setting); if cargo can't
    /// read it now, the last good reading stays and the build says what's wrong.
    async fn refresh_project(&self) {
        let root = self.root.clone();
        let package = self.args.package.clone();
        let found = tokio::task::spawn_blocking(move || {
            Project::discover_package(&root, package.as_deref())
        })
        .await
        .map_err(|e| anyhow::anyhow!("{e}"))
        .and_then(|r| r);
        match found {
            Ok(p) if p.root == self.root => {
                *self.project.lock().unwrap_or_else(|e| e.into_inner()) = Arc::new(p);
            }
            Ok(p) => self.print(format!(
                "the workspace root moved to {}; keeping {} until gmode restarts",
                p.root.display(),
                self.root.display()
            )),
            Err(e) => self.print(format!("couldn't read the project again: {e:#}")),
        }
    }

    fn print(&self, line: String) {
        let _ = self.out.send(line);
    }

    /// Adds a transcript line, sends it to the game and echoes it on gmode's stdout.
    fn emit(&self, i: &mut Inner, entry: Entry) {
        let (tag, text) = match &entry {
            Entry::User { text, image: true } => ("you+img", text),
            Entry::User { text, .. } => ("you", text),
            Entry::Claude { text } => ("claude", text),
            Entry::Tool { summary } => ("tool", summary),
            Entry::Status { text } => ("gmode", text),
            Entry::Error { text } => ("error", text),
        };
        self.print(format!("[{tag}] {text}"));
        if let Some((_, tx)) = &i.game_conn {
            let _ = tx.send(gmode_protocol::line(&ToGame::Entry(entry.clone())));
        }
        i.transcript.push_back(entry);
        while i.transcript.len() > TRANSCRIPT_CAP {
            i.transcript.pop_front();
        }
    }

    fn status(&self, text: impl Into<String>) {
        let mut i = self.lock();
        self.emit(&mut i, Entry::Status { text: text.into() });
    }

    fn error(&self, text: impl Into<String>) {
        let mut i = self.lock();
        self.emit(&mut i, Entry::Error { text: text.into() });
    }

    fn state(i: &Inner) -> HostState {
        HostState {
            busy: i.busy,
            queued: i.queue.len(),
            permission: i.pending.first().map(|p| Permission {
                request_id: p.request_id.clone(),
                tool: p.tool.clone(),
                summary: p.summary.clone(),
            }),
            cost_usd: i.cost_usd,
            restarting: i.restarting,
        }
    }

    fn push_state(&self, i: &Inner) {
        Self::to_game(i, &ToGame::State(Self::state(i)));
    }

    /// Sends `msg` to the connected game, if there is one.
    fn to_game(i: &Inner, msg: &ToGame) {
        if let Some((_, tx)) = &i.game_conn {
            let _ = tx.send(gmode_protocol::line(msg));
        }
    }

    fn send_game(&self, msg: ToGame) {
        Self::to_game(&self.lock(), &msg);
    }

    fn push_context(i: &Inner) {
        Self::to_game(i, &ToGame::Context(i.context.snapshot()));
    }

    /// Keeps the count for a gmode started later, which has no claude to ask until the first prompt.
    fn save_context(&self, i: &Inner) {
        let path = self.dir.join(context::FILE);
        if let Ok(json) = serde_json::to_string(&i.context) {
            tokio::spawn(async move {
                let _ = tokio::fs::write(path, json).await;
            });
        }
    }

    /// What Claude has cost, by period, now.
    fn spend(i: &Inner) -> gmode_protocol::Spend {
        i.ledger
            .periods(i.session_id.as_deref(), &chrono::Local::now())
    }

    /// Reads bd's list (fresh: a new run; else one under 10 s old will do) in a task of its own and sends it to the
    /// game.
    fn refresh_beads(self: &Arc<Self>, fresh: bool) {
        let h = self.clone();
        tokio::spawn(async move {
            let list = h.beads.list(&h.args.bd_bin, &h.root, fresh).await;
            h.send_game(ToGame::Beads(list));
        });
    }

    // ---- the game connection ----

    /// Makes `tx` the game's connection (the newest game wins) and sends it what gmode knows about the game, then
    /// replays the transcript and state, the quota, the spend and the last beads list read, so a restarted game
    /// shows everything at once.
    fn attach_game(&self, tx: mpsc::UnboundedSender<String>) -> u64 {
        let package = self.project().package.clone();
        let id = {
            let mut i = self.lock();
            i.next_conn += 1;
            let info = GameInfo {
                package,
                version: i.version.clone(),
                gmode: Some(env!("CARGO_PKG_VERSION").into()),
            };
            let _ = tx.send(gmode_protocol::line(&ToGame::Info(info)));
            for e in &i.transcript {
                let _ = tx.send(gmode_protocol::line(&ToGame::Entry(e.clone())));
            }
            let _ = tx.send(gmode_protocol::line(&ToGame::State(Self::state(&i))));
            let _ = tx.send(gmode_protocol::line(&ToGame::Usage(self.usage.snapshot())));
            let _ = tx.send(gmode_protocol::line(&ToGame::Spend(Self::spend(&i))));
            let context = ToGame::Context(i.context.snapshot());
            let _ = tx.send(gmode_protocol::line(&context));
            let changes = ToGame::Changelog(i.changelog.snapshot());
            let _ = tx.send(gmode_protocol::line(&changes));
            if let Some(list) = self.beads.peek() {
                let _ = tx.send(gmode_protocol::line(&ToGame::Beads(list)));
            }
            // the game this one replaces shouldn't come back for the console (its connection ends after this)
            if let Some((_, old)) = &i.game_conn {
                let _ = old.send(gmode_protocol::line(&ToGame::Replaced));
            }
            i.game_conn = Some((i.next_conn, tx));
            i.next_conn
        };
        self.hellos.send_modify(|n| *n += 1);
        id
    }

    fn detach_game(&self, conn: u64) {
        let mut i = self.lock();
        if i.game_conn.as_ref().is_some_and(|(c, _)| *c == conn) {
            i.game_conn = None;
        }
        let gone: Vec<u64> = i
            .shots
            .iter()
            .filter(|(_, (c, _))| *c == conn)
            .map(|(id, _)| *id)
            .collect();
        for id in gone {
            if let Some((_, tx)) = i.shots.remove(&id) {
                let _ = tx.send(Err(
                    "The game disconnected before saving the screenshot.".into()
                ));
            }
        }
    }

    async fn from_game(self: &Arc<Self>, msg: FromGame) {
        match msg {
            FromGame::Prompt { text, screenshot } => self.prompt(text, screenshot).await,
            FromGame::Interrupt => self.interrupt(),
            FromGame::Restart => {
                let h = self.clone();
                tokio::spawn(async move {
                    let _ = h.restart("F5", "Rebuilt with F5".into()).await;
                });
            }
            FromGame::Upgrade => {
                let h = self.clone();
                tokio::spawn(async move {
                    if h.upgrade("Shift+F5").await.is_ok() {
                        h.switch_when_idle();
                    }
                });
            }
            FromGame::Answer { request_id, allow } => self.answer(&request_id, allow),
            FromGame::ScreenshotDone { id, error } => {
                if let Some((_, tx)) = self.lock().shots.remove(&id) {
                    let _ = tx.send(error.map_or(Ok(()), Err));
                }
            }
            FromGame::Quit => {
                {
                    let mut i = self.lock();
                    i.shutting_down = true;
                    i.game_quit = true;
                }
                self.print("The game window was closed; shutting down.".into());
                self.quit.notify_one();
            }
            FromGame::Beads => self.refresh_beads(false),
            FromGame::BeadDetail { id } => {
                let h = self.clone();
                tokio::spawn(async move {
                    let detail = h.beads.detail(&h.args.bd_bin, &h.root, &id).await;
                    h.send_game(ToGame::BeadDetail(detail));
                });
            }
        }
    }

    // ---- claude ----

    async fn prompt(self: &Arc<Self>, text: String, screenshot: Option<String>) {
        let mut blocks = vec![claude::text_block(&text)];
        let mut image = false;
        if let Some(path) = screenshot {
            match tokio::fs::read(&path).await {
                Ok(png) => {
                    blocks.push(claude::image_block(&png));
                    image = true;
                }
                Err(e) => self.error(format!("Couldn't attach the screenshot {path}: {e}")),
            }
        }
        let msg = claude::user_message(blocks);
        let mut i = self.lock();
        self.emit(&mut i, Entry::User { text, image });
        if i.switching || (i.switch.is_some() && !i.busy) {
            // a new gmode is about to take over: it sends this
            i.queue.push_back(msg);
            self.push_state(&i);
            return;
        }
        if let Err(e) = self.ensure_claude(&mut i) {
            self.emit(
                &mut i,
                Entry::Error {
                    text: format!("Couldn't start claude: {e:#}"),
                },
            );
            return;
        }
        if i.busy {
            i.queue.push_back(msg);
        } else {
            Self::give(&mut i, &msg);
        }
        self.push_state(&i);
    }

    /// Starts claude if it isn't running, resuming the saved session if there is one.
    fn ensure_claude(self: &Arc<Self>, i: &mut Inner) -> Result<()> {
        if i.claude.is_some() {
            return Ok(());
        }
        let resume = i.session_id.clone();
        let project = self.project();
        let prompt = prompt::system_prompt(&project, beads::has_beads(&self.root));
        let mut child = claude::command(&claude::Launch {
            bin: &self.args.claude_bin,
            model: &self.model,
            mode: &self.permission_mode,
            prompt: &prompt,
            resume: resume.as_deref(),
            root: &self.root,
            add_dirs: &project.add_dirs(),
            addr: &self.addr,
        })
        .spawn()
        .with_context(|| format!("running {}", self.args.claude_bin))?;
        i.next_gen += 1;
        let generation = i.next_gen;

        let (tx, mut rx) = mpsc::unbounded_channel::<String>();
        let mut stdin = child.stdin.take().expect("piped");
        tokio::spawn(async move {
            while let Some(line) = rx.recv().await {
                if stdin.write_all(line.as_bytes()).await.is_err() {
                    break;
                }
                let _ = stdin.flush().await;
            }
        });
        let stderr_tail: Arc<Mutex<VecDeque<String>>> = Default::default();
        let tail = stderr_tail.clone();
        let stderr = child.stderr.take().expect("piped");
        let stderr_task = tokio::spawn(async move {
            let mut lines = BufReader::new(stderr).lines();
            while let Ok(Some(l)) = lines.next_line().await {
                let mut q = tail.lock().unwrap_or_else(|e| e.into_inner());
                q.push_back(l);
                if q.len() > STDERR_CAP {
                    q.pop_front();
                }
            }
        });
        let (kill, mut killed) = oneshot::channel::<()>();
        let (exited_tx, exited) = watch::channel(false);
        let stdout = child.stdout.take().expect("piped");
        let host = self.clone();
        tokio::spawn(async move {
            let mut lines = BufReader::new(stdout).lines();
            loop {
                tokio::select! {
                    line = lines.next_line() => match line {
                        Ok(Some(l)) => host.on_claude_line(generation, &l),
                        _ => break,
                    },
                    _ = &mut killed => {
                        let _ = child.start_kill();
                        break;
                    }
                }
            }
            let status = child
                .wait()
                .await
                .map(|s| s.to_string())
                .unwrap_or_else(|e| e.to_string());
            let _ = timeout(Duration::from_secs(1), stderr_task).await;
            let tail: Vec<String> = stderr_tail
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .iter()
                .cloned()
                .collect();
            let _ = exited_tx.send(true);
            host.on_claude_exit(generation, &status, &tail);
        });

        let c = Claude {
            generation,
            tx,
            kill: Some(kill),
            exited,
            resumed: resume.is_some(),
            got_init: false,
        };
        // a new process: its total_cost_usd starts again (from 0, or from the conversation's cost when resumed)
        i.turn = spend::Turn::new(resume.is_some());
        c.send(&claude::control("initialize"));
        c.send(&claude::context_usage());
        i.claude = Some(c);
        let how = match &resume {
            Some(id) => format!("resuming {id}"),
            None => "new conversation".into(),
        };
        self.emit(
            i,
            Entry::Status {
                text: format!("Started claude ({}, {how}).", self.model),
            },
        );
        Ok(())
    }

    /// One stdout line from claude. Runs in its reader loop: nothing here may block or wait (files and bd run in
    /// tasks of their own).
    fn on_claude_line(self: &Arc<Self>, generation: u64, line: &str) {
        let Ok(msg) = serde_json::from_str::<Value>(line) else {
            return;
        };
        let actions = claude::map(&msg, &self.root);
        if actions.is_empty() {
            return;
        }
        let mut i = self.lock();
        if i.claude.as_ref().map(|c| c.generation) != Some(generation) {
            return;
        }
        let mut changed = false;
        let mut turn_ended = false;
        for action in actions {
            match action {
                Action::SessionId(id) => {
                    if let Some(c) = &mut i.claude {
                        c.got_init = true;
                    }
                    if i.session_id.as_deref() != Some(&id) {
                        let path = self.dir.join("session");
                        let contents = format!("{id}\n");
                        tokio::spawn(async move {
                            let _ = tokio::fs::write(path, contents).await;
                        });
                        i.session_id = Some(id);
                    }
                }
                Action::Entry(e) => self.emit(&mut i, e),
                Action::Spent(seen) => i.turn.message(seen),
                Action::Context {
                    model,
                    tokens,
                    cache_ttl,
                } => {
                    i.context.message(&model, tokens);
                    i.context.cache.used(autocompact::now(), cache_ttl);
                    Self::push_context(&i);
                }
                Action::ContextUsage {
                    model,
                    tokens,
                    window,
                } => {
                    i.context.message(&model, tokens);
                    i.context.windows(&[(model, window)]);
                    Self::push_context(&i);
                    self.save_context(&i);
                }
                Action::Windows(windows) => {
                    i.context.windows(&windows);
                    Self::push_context(&i);
                }
                Action::Compacted => {
                    i.context.clear();
                    Self::push_context(&i);
                    if let Some(c) = &i.claude {
                        c.send(&claude::context_usage());
                    }
                }
                Action::RateLimit(ev) => {
                    if let Some(u) = self.usage.on_event(ev) {
                        Self::to_game(&i, &ToGame::Usage(u));
                    }
                }
                Action::TurnEnded {
                    total_cost_usd,
                    session_id,
                    error,
                } => {
                    let cost = self.turn_cost(&mut i, total_cost_usd, session_id);
                    i.cost_usd = Some(cost);
                    match error {
                        Some(text) => self.emit(&mut i, Entry::Error { text }),
                        None => {
                            let text = format!("Done (${cost:.4}).");
                            self.emit(&mut i, Entry::Status { text });
                        }
                    }
                    turn_ended = true;
                    // before any queued prompt, so the count is the finished turn's
                    if let Some(c) = &i.claude {
                        c.send(&claude::context_usage());
                    }
                    // no tool waits for a y/n once its turn is over
                    i.pending.clear();
                    i.asked = None;
                    match i.queue.pop_front() {
                        // a new gmode takes over now: the queued prompts go to it
                        Some(next) if i.switch.is_some() => {
                            i.queue.push_front(next);
                            i.busy = false;
                        }
                        Some(next) => Self::give(&mut i, &next),
                        None => i.busy = false,
                    }
                    changed = true;
                }
                Action::Permission {
                    request_id,
                    tool,
                    summary,
                    input,
                } => {
                    self.emit(
                        &mut i,
                        Entry::Status {
                            text: format!("Claude asks to use {tool}: {summary}"),
                        },
                    );
                    i.pending.push(Pending {
                        request_id,
                        tool,
                        summary,
                        input,
                    });
                    changed = true;
                }
                Action::Cancel(rid) => {
                    i.pending.retain(|p| p.request_id != rid);
                    changed = true;
                }
                Action::Reply(v) => {
                    if let Some(c) = &i.claude {
                        c.send(&v);
                    }
                }
            }
        }
        if changed {
            self.push_state(&i);
        }
        if turn_ended {
            let switch = i.switch.is_some();
            drop(i);
            if switch {
                self.switch_when_idle();
            }
            // off the reader loop: the periods need the local time zone, and bd takes a while
            let h = self.clone();
            tokio::spawn(async move {
                let spend = Self::spend(&h.lock());
                h.send_game(ToGame::Spend(spend));
                // Claude may have changed the beads
                if h.lock().game_conn.is_some() {
                    let list = h.beads.list(&h.args.bd_bin, &h.root, true).await;
                    h.send_game(ToGame::Beads(list));
                }
            });
        }
    }

    /// A turn ended with claude's cumulative `total`: what it cost, added to the ledger (and written by the files
    /// task).
    fn turn_cost(&self, i: &mut Inner, total: Option<f64>, session_id: Option<String>) -> f64 {
        let conversation = session_id
            .or_else(|| i.session_id.clone())
            .unwrap_or_default();
        let kept = i.ledger.kept(&conversation);
        let ended = i.turn.ended(total, kept);
        let row = spend::Row {
            ts: spend::now_ts(),
            claude_session_id: conversation,
            model: ended.model.clone().unwrap_or_else(|| self.model.clone()),
            cost_usd: ended.cost,
        };
        let (line, totals) = i.ledger.record(row, total);
        let _ = self
            .files
            .send(FileOp::Append(self.dir.join(spend::LEDGER), line));
        if let Some(totals) = totals {
            let _ = self
                .files
                .send(FileOp::Write(self.dir.join(spend::TOTALS), totals));
        }
        let total = total.map_or_else(|| "none".to_string(), |t| format!("${t:.4}"));
        self.print(format!(
            "spend: ${:.4} this turn ({}; claude's total {total}; the messages' usage came to ${:.4})",
            ended.cost, ended.how, ended.estimated
        ));
        ended.cost
    }

    fn on_claude_exit(self: &Arc<Self>, generation: u64, status: &str, stderr: &[String]) {
        let mut i = self.lock();
        if i.claude.as_ref().map(|c| c.generation) != Some(generation) {
            return;
        }
        let c = i.claude.take().expect("checked");
        i.busy = false;
        i.pending.clear();
        if i.shutting_down {
            return;
        }
        if i.switch.is_some() {
            // the turn is over one way or another: the new gmode takes over, with the queued prompts
            drop(i);
            self.switch_when_idle();
            i = self.lock();
        } else {
            i.queue.clear();
        }
        if c.resumed && !c.got_init {
            // the saved conversation is gone or broken: don't fail the same way on every prompt
            let _ = std::fs::remove_file(self.dir.join("session"));
            let id = i.session_id.take().unwrap_or_default();
            i.context.clear();
            Self::push_context(&i);
            let _ = std::fs::remove_file(self.dir.join(context::FILE));
            self.emit(
                &mut i,
                Entry::Error {
                    text: format!(
                        "claude couldn't resume {id}; the next prompt starts a new conversation."
                    ),
                },
            );
        }
        let mut text = format!("claude exited ({status}).");
        if !stderr.is_empty() {
            text.push_str(" Its last stderr lines:\n");
            text.push_str(&stderr.join("\n"));
        }
        text.push_str("\nThe next prompt starts it again.");
        self.emit(&mut i, Entry::Error { text });
        self.push_state(&i);
    }

    fn interrupt(&self) {
        let mut i = self.lock();
        let Some(c) = &i.claude else { return };
        if !i.busy {
            return;
        }
        c.send(&claude::control("interrupt"));
        let dropped = i.queue.len();
        i.queue.clear();
        let text = match dropped {
            0 => "Interrupting...".to_string(),
            n => format!("Interrupting (and dropping {n} queued prompt(s))..."),
        };
        self.emit(&mut i, Entry::Status { text });
        self.push_state(&i);
    }

    fn answer(&self, request_id: &str, allow: bool) {
        let mut i = self.lock();
        let Some(pos) = i.pending.iter().position(|p| p.request_id == request_id) else {
            return;
        };
        let p = i.pending.remove(pos);
        if let Some(c) = &i.claude {
            c.send(&claude::permission_response(request_id, allow, &p.input));
        }
        let verb = if allow { "Allowed" } else { "Denied" };
        self.emit(
            &mut i,
            Entry::Status {
                text: format!("{verb} {}: {}", p.tool, p.summary),
            },
        );
        self.push_state(&i);
    }

    // ---- CLI subcommands ----

    async fn cli(self: &Arc<Self>, req: CliRequest) -> CliResponse {
        let result = match req {
            CliRequest::Restart { message } => {
                let note = message
                    .filter(|m| !m.trim().is_empty())
                    .or_else(|| self.lock().asked.clone())
                    .unwrap_or_else(|| "gmode restart".into());
                self.restart("gmode restart", note).await
            }
            CliRequest::Upgrade => self.upgrade("gmode upgrade").await,
            CliRequest::Log { lines } => Ok(self.log_tail(lines)),
            CliRequest::Screenshot => self.screenshot().await,
            CliRequest::Prompt { text } => {
                let text = text.trim().to_string();
                if text.is_empty() {
                    Err("gmode prompt: nothing to send".into())
                } else {
                    let queued = self.lock().busy;
                    self.prompt(text, None).await;
                    Ok(if queued {
                        "queued behind Claude's turn"
                    } else {
                        "sent"
                    }
                    .into())
                }
            }
        };
        match result {
            Ok(output) => CliResponse { ok: true, output },
            Err(output) => CliResponse { ok: false, output },
        }
    }

    async fn screenshot(&self) -> Result<String, String> {
        let path = self.dir.join("screenshot.png");
        // a game that runs but isn't connected may be reconnecting (gmode just replaced itself): give it a moment
        let reconnecting = {
            let i = self.lock();
            i.game_conn.is_none() && i.game.as_ref().is_some_and(|g| g.exited.borrow().is_none())
        };
        if reconnecting {
            let mut hellos = self.hellos.subscribe();
            let _ = timeout(RECONNECT_WAIT, async {
                while self.lock().game_conn.is_none() {
                    if hellos.changed().await.is_err() {
                        break;
                    }
                }
            })
            .await;
        }
        let rx = {
            let mut i = self.lock();
            let Some((conn, tx)) = i.game_conn.clone() else {
                let mut msg =
                    "The game isn't connected, so there's nothing to screenshot.".to_string();
                if let Some(exit) = &i.last_exit {
                    msg.push_str(&format!(
                        " It exited on its own ({exit}); `gmode log` shows why."
                    ));
                }
                return Err(msg);
            };
            i.next_shot += 1;
            let id = i.next_shot;
            let (otx, orx) = oneshot::channel();
            i.shots.insert(id, (conn, otx));
            let _ = tx.send(gmode_protocol::line(&ToGame::Screenshot {
                id,
                path: path.display().to_string(),
            }));
            orx
        };
        match timeout(Duration::from_secs(5), rx).await {
            Ok(Ok(Ok(()))) => Ok(path.display().to_string()),
            Ok(Ok(Err(e))) => Err(e),
            Ok(Err(_)) => Err("The game went away before saving the screenshot.".into()),
            Err(_) => Err("The game didn't save a screenshot within 5 s.".into()),
        }
    }

    // ---- the game process ----

    /// Rebuilds the game and, if that worked, swaps the running game for the new build. Serialised: a second
    /// restart waits for the first. The build bumps the game's patch version when its sources changed since the
    /// last successful build (see `version`). `Ok` says `restarted 0.1.4 → 0.1.5` or `restarted 0.1.5 (no
    /// changes)`; `Err` carries the compiler errors (the old game keeps running) or why the new game didn't come up.
    /// A build that makes a new version goes in the changelog with `note`.
    pub async fn restart(self: &Arc<Self>, why: &str, note: String) -> Result<String, String> {
        let _serial = self.restart_lock.lock().await;
        let exit_note = {
            let mut i = self.lock();
            i.restarting = true;
            self.emit(
                &mut i,
                Entry::Status {
                    text: format!("Rebuilding the game ({why})..."),
                },
            );
            self.push_state(&i);
            i.last_exit.take().map(|exit| {
                format!("note: the game had exited on its own ({exit}) before this restart; `gmode log` has its output.\n")
            })
        };
        self.refresh_project().await;
        let project = self.project();
        let sources = version::Sources::of(&project);
        let plan = self
            .version_step(&sources, version::prepare)
            .await
            .unwrap_or(version::Plan::Unversioned);
        // what the new game's protocol and console are built from, for a later `gmode upgrade` to compare
        let client_hash = client_hash(&project).await;
        let result = match cargo_build(&self.root, &project.build_args()).await {
            Err(errors) => {
                // so the next attempt bumps from the same base
                let bumped = plan.clone();
                self.version_step(&sources, move |src, _| version::undo(src, &bumped))
                    .await;
                self.error(format!(
                    "Build failed; the old game keeps running.\n{}",
                    head(&errors, 20)
                ));
                Err(errors)
            }
            Ok(()) => {
                let built = plan.clone();
                self.version_step(&sources, move |src, dir| version::built(src, dir, &built))
                    .await;
                if let version::Plan::First { version: new }
                | version::Plan::Bump { to: new, .. }
                | version::Plan::HandSet { to: new, .. } = &plan
                {
                    // before the new game connects, so it's told
                    self.record_change(changelog::change(new, &note)).await;
                }
                // what the new game will be told it is
                let running = {
                    let mut i = self.lock();
                    i.client_hash = client_hash;
                    let new = plan
                        .version()
                        .map(String::from)
                        .or_else(|| project.version.clone());
                    std::mem::replace(&mut i.version, new)
                };
                self.stop_game(true).await;
                match self.start_game(&project).await {
                    Ok(()) => {
                        let text = plan.restarted_from(running.as_deref());
                        self.status(text.clone());
                        Ok(text)
                    }
                    Err(e) => {
                        self.error(e.clone());
                        Err(e)
                    }
                }
            }
        };
        {
            let mut i = self.lock();
            i.restarting = false;
            self.push_state(&i);
        }
        let exit_note = exit_note.unwrap_or_default();
        result
            .map(|s| format!("{exit_note}{s}"))
            .map_err(|e| format!("{exit_note}{e}"))
    }

    async fn record_change(&self, change: gmode_protocol::Change) {
        self.lock().changelog.push(change.clone());
        let dir = self.dir.clone();
        let written = tokio::task::spawn_blocking(move || changelog::append(&dir, &change)).await;
        if let Ok(Err(e)) = written {
            self.error(format!("Changelog: can't write {}: {e}", changelog::FILE));
        }
    }

    /// Runs a step of the version bookkeeping off the runtime (it reads and writes files). A step that fails is
    /// said in the console and doesn't stop the build: the version just isn't bumped or recorded.
    async fn version_step<T: Send + 'static>(
        &self,
        sources: &version::Sources,
        step: impl FnOnce(&version::Sources, &Path) -> Result<T, String> + Send + 'static,
    ) -> Option<T> {
        let (sources, dir) = (sources.clone(), self.dir.clone());
        let result = tokio::task::spawn_blocking(move || step(&sources, &dir))
            .await
            .unwrap_or_else(|e| Err(format!("the version step panicked: {e}")));
        result.map_err(|e| self.error(format!("Version: {e}"))).ok()
    }

    /// Asks the running game to save and quit (unless `ask` is false: it's leaving already), and kills it if it
    /// hasn't exited within [`QUIT_GRACE`].
    async fn stop_game(&self, ask: bool) {
        let (proc, conn) = {
            let mut i = self.lock();
            (i.game.take(), i.game_conn.clone())
        };
        let Some(mut proc) = proc else {
            // a game gmode didn't start (`--no-game`): ask it to quit and wait for it to hang up
            if let Some((id, tx)) = conn.filter(|_| ask) {
                let _ = tx.send(gmode_protocol::line(&ToGame::SaveAndQuit));
                let _ = timeout(QUIT_GRACE, async {
                    while self
                        .lock()
                        .game_conn
                        .as_ref()
                        .is_some_and(|(c, _)| *c == id)
                    {
                        tokio::time::sleep(Duration::from_millis(50)).await;
                    }
                })
                .await;
            }
            return;
        };
        proc.phase.store(STOPPING, Ordering::SeqCst);
        if proc.exited.borrow().is_some() {
            return;
        }
        match conn {
            Some((_, tx)) if ask => {
                let _ = tx.send(gmode_protocol::line(&ToGame::SaveAndQuit));
            }
            None if ask => {
                // nothing to ask it through: waiting would only delay the kill
                self.status("The game isn't connected, so it can't save its state; killing it.");
                proc.kill();
            }
            _ => {}
        }
        if timeout(QUIT_GRACE, wait_exit(&mut proc.exited))
            .await
            .is_err()
        {
            self.status("The game didn't exit within 3 s; killing it.");
            proc.kill();
            let _ = timeout(QUIT_GRACE, wait_exit(&mut proc.exited)).await;
        }
    }

    /// Launches the built game and waits for its hello. The game finds gmode through `GMODE_ADDR` and keeps its
    /// files in `GMODE_DIR`; like `cargo run`, gmode sets `CARGO_MANIFEST_DIR` (where Bevy looks for `assets/`)
    /// and the library path for Rust dylibs.
    async fn start_game(self: &Arc<Self>, project: &Project) -> Result<(), String> {
        let bin = project.bin_path();
        let mut hellos = self.hellos.subscribe();
        let before = *hellos.borrow_and_update();
        // the game writes its output straight to the log file, so it never depends on a gmode reading a pipe (an
        // upgrade replaces gmode's image while the game runs on)
        let output = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.log_path())
            .map_err(|e| format!("can't open {}: {e}", self.log_path().display()))?;
        let stderr = output
            .try_clone()
            .map_err(|e| format!("can't open {}: {e}", self.log_path().display()))?;
        let mut cmd = std::process::Command::new(&bin);
        cmd.current_dir(&self.root)
            .env("GMODE_ADDR", &self.addr)
            .env("GMODE_DIR", &self.dir)
            .env("CARGO_MANIFEST_DIR", project.dir());
        if let Some((var, value)) = dylib_path(&project.target_dir, self.sysroot_lib.as_deref()) {
            cmd.env(var, value);
        }
        let child = cmd
            .stdin(Stdio::null())
            .stdout(output)
            .stderr(stderr)
            .process_group(0)
            .spawn()
            .map_err(|e| format!("couldn't start {}: {e}", bin.display()))?;
        let pid = child.id();
        // the waiting is the waiter thread's (waitpid), as for a game taken over from another gmode
        drop(child);
        self.log_line(format!("=== game started (pid {pid}) ==="));
        let phase = Arc::new(AtomicU8::new(STARTING));
        let (generation, mut exited) = {
            let mut i = self.lock();
            i.next_gen += 1;
            let generation = i.next_gen;
            (
                generation,
                self.watch_game(&mut i, pid, generation, phase.clone()),
            )
        };

        tokio::select! {
            ok = async { hellos.wait_for(|n| *n > before).await.is_ok() } => {
                if !ok {
                    return Err("gmode is shutting down".into());
                }
            }
            desc = wait_exit(&mut exited) => {
                return Err(format!(
                    "The new game exited before connecting ({desc}). Last log lines:\n{}",
                    self.log_tail(20)
                ));
            }
            _ = tokio::time::sleep(HELLO_TIMEOUT) => {
                return Err(format!(
                    "The new game didn't connect within {} s (it's still running). Last log lines:\n{}",
                    HELLO_TIMEOUT.as_secs(),
                    self.log_tail(20)
                ));
            }
        }
        if let Ok(desc) = timeout(BOOT_GRACE, wait_exit(&mut exited)).await {
            return Err(format!(
                "The new game exited right after connecting ({desc}). Last log lines:\n{}",
                self.log_tail(20)
            ));
        }
        if let Some(g) = self
            .lock()
            .game
            .as_ref()
            .filter(|g| g.generation == generation)
        {
            g.phase.store(RUNNING, Ordering::SeqCst);
        }
        Ok(())
    }

    /// Makes `pid` (this process's child) the game, and starts the thread that waits for it to exit.
    fn watch_game(
        self: &Arc<Self>,
        i: &mut Inner,
        pid: u32,
        generation: u64,
        phase: Arc<AtomicU8>,
    ) -> watch::Receiver<Option<String>> {
        let (exited_tx, exited) = watch::channel(None::<String>);
        i.game = Some(GameProc {
            generation,
            pid,
            phase: phase.clone(),
            exited: exited.clone(),
        });
        let host = self.clone();
        std::thread::Builder::new()
            .name(format!("gmode-game-{pid}"))
            .spawn(move || {
                let desc = wait_pid(pid);
                host.on_game_exit(generation, &desc, phase.load(Ordering::SeqCst));
                let _ = exited_tx.send(Some(desc));
            })
            .expect("spawning the game's waiter thread");
        exited
    }

    /// Takes over the game the gmode before this one ran (`gmode upgrade`): still this process's child.
    fn adopt_game(self: &Arc<Self>, game: upgrade::GameHandover) {
        let mut i = self.lock();
        i.next_gen = i.next_gen.max(game.generation);
        let phase = Arc::new(AtomicU8::new(RUNNING));
        self.watch_game(&mut i, game.pid, game.generation, phase);
    }

    fn on_game_exit(&self, generation: u64, desc: &str, phase: u8) {
        self.log_line(format!("=== game exited ({desc}) ==="));
        let mut i = self.lock();
        if i.game.as_ref().is_some_and(|g| g.generation == generation) {
            i.game = None;
        }
        if phase != RUNNING || i.shutting_down {
            return;
        }
        i.last_exit = Some(desc.to_string());
        self.emit(
            &mut i,
            Entry::Error {
                text: format!(
                    "The game exited on its own ({desc}). `gmode log` shows its output; `gmode restart` starts it again."
                ),
            },
        );
    }

    fn log_path(&self) -> PathBuf {
        self.log
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .path
            .clone()
    }

    /// One of gmode's own lines in the game's log.
    fn log_line(&self, line: String) {
        let mut log = self.log.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(f) = &mut log.file {
            let _ = writeln!(f, "{line}");
        }
    }

    /// The last `n` lines of the game's log.
    fn log_tail(&self, n: usize) -> String {
        tail(&self.log_path(), n)
    }

    // ---- gmode upgrade ----

    /// Builds gmode from its source and, if that worked, leaves the new binary to take over when Claude's turn ends
    /// ([`Host::switch_when_idle`]). `Err` carries the compiler errors; this gmode carries on unchanged.
    pub async fn upgrade(self: &Arc<Self>, why: &str) -> Result<String, String> {
        let Ok(_one) = self.upgrade_lock.try_lock() else {
            return Err("gmode upgrade: an upgrade is already being built".into());
        };
        let failed = |e: String| {
            self.error(format!("gmode upgrade: {e}"));
            Err(e)
        };
        self.status(format!("Building gmode ({why})..."));
        self.refresh_project().await;
        let project = self.project();
        let given = std::env::var_os(upgrade::UPGRADE_BIN_ENV)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from);
        let source = match &given {
            Some(_) => None,
            None => {
                let p = project.clone();
                match tokio::task::spawn_blocking(move || upgrade::source(&p)).await {
                    Ok(Ok(source)) => Some(source),
                    Ok(Err(e)) => return failed(e),
                    Err(e) => return failed(e.to_string()),
                }
            }
        };
        let inside = source.as_ref().is_some_and(|s| s.inside);
        // the running binary, for going back if the new one fails to start (the build may replace its file)
        let prev = upgrade::prev_bin(&self.dir);
        let kept = match self.self_exe.as_ref().map(|f| f.try_clone()) {
            Some(Ok(f)) => {
                let to = prev.clone();
                tokio::task::spawn_blocking(move || upgrade::copy_binary(&f, &to))
                    .await
                    .map_err(|e| std::io::Error::other(e.to_string()))
                    .and_then(|r| r)
            }
            Some(Err(e)) => Err(e),
            None => Err(std::io::Error::other("this gmode's binary isn't open")),
        };
        if let Err(e) = kept {
            return failed(format!(
                "can't keep a copy of the running gmode at {}: {e}",
                prev.display()
            ));
        }
        // in gmode's own workspace the demo's version counts the supervisor's sources too: a changed build bumps it,
        // as a game build would (and not at the same time as one)
        let _restart = match inside {
            true => Some(self.restart_lock.lock().await),
            false => None,
        };
        let sources = version::Sources::of(&project);
        let plan = match inside {
            true => self.version_step(&sources, version::prepare).await,
            false => None,
        };
        let built = match (given, &source) {
            (Some(bin), _) => Ok(bin),
            (None, Some(source)) => {
                let args = [
                    "build",
                    "-p",
                    crate::project::SUPERVISOR_CRATE,
                    "--message-format=short",
                ]
                .map(String::from);
                cargo_build(&source.root, &args)
                    .await
                    .map(|()| source.bin())
            }
            (None, None) => unreachable!("found above"),
        };
        let bin = match built {
            Ok(bin) => bin,
            Err(errors) => {
                if let Some(plan) = plan {
                    self.version_step(&sources, move |src, _| version::undo(src, &plan))
                        .await;
                }
                self.error(format!(
                    "gmode didn't build; this one carries on.\n{}",
                    head(&errors, 20)
                ));
                return Err(errors);
            }
        };
        if let Some(plan) = plan {
            self.version_step(&sources, move |src, dir| version::built(src, dir, &plan))
                .await;
        }
        let version = match upgrade::version_of(&bin).await {
            Ok(v) => v,
            Err(e) => return failed(e),
        };
        let busy = {
            let mut i = self.lock();
            i.switch = Some(Next {
                bin,
                version: version.clone(),
            });
            i.busy
        };
        let when = if busy {
            "switching after this turn"
        } else {
            "switching now"
        };
        self.status(format!("Built gmode {version}; {when}."));
        Ok(format!("built gmode {version}; {when}"))
    }

    /// Starts the switch to a built gmode if one is waiting and no turn is running.
    fn switch_when_idle(self: &Arc<Self>) {
        let ready = {
            let i = self.lock();
            i.switch.is_some() && !i.busy && !i.switching && !i.shutting_down
        };
        if ready {
            let h = self.clone();
            tokio::spawn(async move { h.switch().await });
        }
    }

    /// Replaces this process's image with the built gmode: claude stopped (between turns), the state written to the
    /// handover, the new binary asked whether it can take over, the listening socket left open, then `exec`. On
    /// any failure this gmode carries on and says why.
    async fn switch(self: &Arc<Self>) {
        // never in the middle of a restart
        let _serial = self.restart_lock.lock().await;
        let next = {
            let mut i = self.lock();
            if i.switching || i.busy || i.shutting_down {
                return;
            }
            let Some(next) = i.switch.take() else { return };
            i.switching = true;
            next
        };
        self.status(format!("Switching to gmode {}...", next.version));
        self.stop_claude().await;
        let (flushed, done) = oneshot::channel();
        if self.files.send(FileOp::Flush(flushed)).is_ok() {
            let _ = timeout(Duration::from_secs(2), done).await;
        }
        let path = self.dir.join(upgrade::HANDOVER_FILE);
        let handover = self.handover(&next);
        let ready = match handover.write(&path) {
            Ok(()) => upgrade::preflight(&next.bin, &path)
                .await
                .map_err(|e| format!("the new gmode can't take over: {e}")),
            Err(e) => Err(e),
        };
        if let Err(e) = ready {
            let _ = std::fs::remove_file(&path);
            self.error(format!("{e}; this gmode carries on."));
            self.resume();
            return;
        }
        // let the printer thread write what's queued: the new image goes on on the same stdout
        tokio::time::sleep(Duration::from_millis(50)).await;
        let _ = upgrade::set_cloexec(self.listener_fd, false);
        let err = upgrade::exec(&next.bin, &path);
        let _ = upgrade::set_cloexec(self.listener_fd, true);
        let _ = std::fs::remove_file(&path);
        self.error(format!(
            "Couldn't run the new gmode {} ({err}); this one carries on.",
            next.bin.display()
        ));
        self.resume();
    }

    /// A switch that didn't happen: prompts are this gmode's again, and any that waited go to Claude.
    fn resume(self: &Arc<Self>) {
        let mut i = self.lock();
        i.switching = false;
        self.send_queued(&mut i);
        self.push_state(&i);
    }

    /// Sends the first queued prompt, if any and no turn runs, starting claude for it.
    fn send_queued(self: &Arc<Self>, i: &mut Inner) {
        if i.busy || i.queue.is_empty() {
            return;
        }
        if let Err(e) = self.ensure_claude(i) {
            self.emit(
                i,
                Entry::Error {
                    text: format!("Couldn't start claude: {e:#}"),
                },
            );
            return;
        }
        if let Some(msg) = i.queue.pop_front() {
            Self::give(i, &msg);
        }
    }

    /// Sends a prompt to the running claude: a turn starts, or goes on with it.
    fn give(i: &mut Inner, msg: &Value) {
        let Some(c) = &i.claude else { return };
        c.send(msg);
        i.busy = true;
        i.asked = claude::prompt_text(msg);
        i.context.cache.rearm();
    }

    /// Compacts the conversation when it has sat idle until its prompt cache is about to expire. Never during a
    /// turn, with a prompt or a permission question waiting, or while a new gmode is on its way.
    fn autocompact(self: &Arc<Self>) {
        let above = self
            .args
            .autocompact_above
            .or(self.project().config.autocompact_above)
            .unwrap_or(autocompact::DEFAULT_ABOVE);
        let mut i = self.lock();
        let waiting = i.busy || !i.queue.is_empty() || !i.pending.is_empty();
        let leaving = i.switch.is_some() || i.switching || i.shutting_down;
        if waiting || leaving || i.session_id.is_none() {
            return;
        }
        let tokens = i.context.snapshot().tokens;
        let Some(left) = i.context.cache.due(autocompact::now(), tokens, above) else {
            return;
        };
        // once, whatever comes of it; kept at once, for a gmode started later
        i.context.cache.spend();
        self.save_context(&i);
        let size = tokens.unwrap_or_default() / 1000;
        let left = match left {
            60.. => format!("{} min", (left + 30) / 60),
            _ => format!("{left} s"),
        };
        self.emit(
            &mut i,
            Entry::Status {
                text: format!(
                    "Compacting the idle conversation ({size}k tokens): its prompt cache expires in {left}."
                ),
            },
        );
        if let Err(e) = self.ensure_claude(&mut i) {
            self.emit(
                &mut i,
                Entry::Error {
                    text: format!("Couldn't start claude: {e:#}"),
                },
            );
            return;
        }
        if let Some(c) = &i.claude {
            c.send(&claude::user_message(vec![claude::text_block("/compact")]));
            i.asked = None;
            i.busy = true;
        }
        self.push_state(&i);
    }

    /// Stops claude between turns: closes its stdin, so it exits on its own, and kills it if it hasn't within
    /// [`CLAUDE_GRACE`]. The conversation is in `.gmode/session` for the next claude to resume.
    async fn stop_claude(&self) {
        let Some(mut c) = self.lock().claude.take() else {
            return;
        };
        // dropping the kill sender would kill it at once: keep it until it's needed
        let kill = c.kill.take();
        let mut exited = c.exited.clone();
        drop(c);
        if timeout(CLAUDE_GRACE, exited.wait_for(|e| *e))
            .await
            .is_err()
        {
            self.print(format!(
                "claude didn't exit within {} s of its input closing; killing it",
                CLAUDE_GRACE.as_secs()
            ));
            if let Some(kill) = kill {
                let _ = kill.send(());
            }
            let _ = timeout(Duration::from_secs(2), exited.wait_for(|e| *e)).await;
        }
    }

    /// What the next gmode needs to carry on where this one is.
    fn handover(&self, next: &Next) -> Handover {
        let i = self.lock();
        Handover {
            format: upgrade::FORMAT,
            listener_fd: self.listener_fd,
            port: self.port,
            from_version: env!("CARGO_PKG_VERSION").into(),
            to_version: Some(next.version.clone()),
            rollback: Some(upgrade::prev_bin(&self.dir)),
            failed: None,
            installed: self.installed.clone(),
            transcript: i.transcript.iter().cloned().collect(),
            queue: i.queue.iter().cloned().collect(),
            session_id: i.session_id.clone(),
            cost_usd: i.cost_usd,
            game: i
                .game
                .as_ref()
                .filter(|g| g.exited.borrow().is_none())
                .map(|g| upgrade::GameHandover {
                    pid: g.pid,
                    generation: g.generation,
                }),
            next_gen: i.next_gen,
            game_version: i.version.clone(),
            last_exit: i.last_exit.clone(),
            client_hash: i.client_hash.clone(),
            usage: Some(self.usage.snapshot()),
            beads: self.beads.peek(),
            context: i.context.clone(),
        }
    }

    /// This gmode took over from `h` and is serving: says so, updates the installed copy, restarts the game if it
    /// was built against other protocol or console crates, and sends the prompts that waited.
    async fn after_upgrade(self: &Arc<Self>, h: Handover) {
        let now = env!("CARGO_PKG_VERSION");
        match &h.failed {
            Some(why) => {
                self.error(format!(
                    "The new gmode failed to start: {why}. Back on the old one ({now})."
                ));
            }
            None if h.from_version == now => {
                self.status(format!("gmode upgraded ({now}, rebuilt)."))
            }
            None => self.status(format!("gmode upgraded {} → {now}.", h.from_version)),
        }
        if h.failed.is_none()
            && let Some(dest) = h.installed.clone()
            && let Some(Ok(me)) = self.self_exe.as_ref().map(|f| f.try_clone())
        {
            let to = dest.clone();
            let copied = tokio::task::spawn_blocking(move || upgrade::copy_binary(&me, &to)).await;
            match copied {
                Ok(Ok(())) => {
                    self.print(format!("updated the installed gmode at {}", dest.display()))
                }
                Ok(Err(e)) => self.error(format!(
                    "Couldn't update the installed gmode at {}: {e}",
                    dest.display()
                )),
                Err(e) => self.error(format!(
                    "Couldn't update the installed gmode at {}: {e}",
                    dest.display()
                )),
            }
        }
        {
            let mut i = self.lock();
            self.send_queued(&mut i);
            self.push_state(&i);
        }
        // a game built against other protocol or console crates than this gmode's comes back rebuilt
        let running = self.lock().game.is_some();
        if h.failed.is_some() || !running || h.client_hash.is_none() {
            return;
        }
        let now_hash = client_hash(&self.project()).await;
        if now_hash == h.client_hash {
            return;
        }
        // through the normal restart, which asks the game to save first: once it has reconnected
        let mut hellos = self.hellos.subscribe();
        if self.lock().game_conn.is_none() {
            let _ = timeout(RECONNECT_WAIT, hellos.changed()).await;
        }
        let _ = self
            .restart(
                "gmode upgrade: the protocol or gmode-client changed",
                "Rebuilt after gmode upgrade".into(),
            )
            .await;
    }

    async fn shutdown(&self) {
        let ask = {
            let mut i = self.lock();
            i.shutting_down = true;
            !i.game_quit
        };
        self.stop_game(ask).await;
        let claude = self.lock().claude.take();
        if let Some(mut c) = claude
            && let Some(kill) = c.kill.take()
        {
            let _ = kill.send(());
        }
        let (flushed, done) = oneshot::channel();
        if self.files.send(FileOp::Flush(flushed)).is_ok() {
            let _ = timeout(Duration::from_secs(2), done).await;
        }
        self.print("gmode stopped.".into());
        // let the printer thread and the kill land
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// Writes `.gmode/` files in the order they're asked for.
async fn write_files(host: Arc<Host>, mut rx: mpsc::UnboundedReceiver<FileOp>) {
    while let Some(op) = rx.recv().await {
        let (path, result) = match op {
            FileOp::Append(path, text) => {
                let r = async {
                    let mut f = tokio::fs::OpenOptions::new()
                        .create(true)
                        .append(true)
                        .open(&path)
                        .await?;
                    f.write_all(text.as_bytes()).await?;
                    f.flush().await
                }
                .await;
                (path, r)
            }
            FileOp::Write(path, text) => {
                let r = tokio::fs::write(&path, text).await;
                (path, r)
            }
            FileOp::Flush(done) => {
                let _ = done.send(());
                continue;
            }
        };
        if let Err(e) = result {
            host.print(format!("can't write {}: {e}", path.display()));
        }
    }
}

/// The toolchain's library directory for the host (`rustc --print target-libdir`:
/// `<sysroot>/lib/rustlib/<host>/lib`, where `libstd-*.dylib` is), run in `root` so its rust-toolchain file counts.
fn sysroot_lib(root: &Path) -> Option<PathBuf> {
    let out = std::process::Command::new("rustc")
        .args(["--print", "target-libdir"])
        .current_dir(root)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()
        .filter(|o| o.status.success())?;
    let dir = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (!dir.is_empty()).then(|| PathBuf::from(dir))
}

/// The dynamic library search path `cargo run` gives a binary, so a game linking Rust dylibs (Bevy's
/// `dynamic_linking`) starts the same way under gmode: the build's `deps` and output directories and the
/// toolchain's libraries, ahead of what the variable already holds.
fn dylib_path(target_dir: &Path, sysroot_lib: Option<&Path>) -> Option<(&'static str, String)> {
    let var = if cfg!(target_os = "macos") {
        "DYLD_FALLBACK_LIBRARY_PATH"
    } else if cfg!(unix) {
        "LD_LIBRARY_PATH"
    } else {
        return None;
    };
    let debug = target_dir.join("debug");
    let mut dirs: Vec<String> = [
        Some(debug.join("deps")),
        Some(debug),
        sysroot_lib.map(Path::to_path_buf),
    ]
    .into_iter()
    .flatten()
    .map(|d| d.display().to_string())
    .collect();
    match std::env::var(var) {
        Ok(v) if !v.is_empty() => dirs.push(v),
        // dyld's own fallback when the variable is unset, which setting it would otherwise drop
        _ if var == "DYLD_FALLBACK_LIBRARY_PATH" => {
            if let Some(home) = std::env::var_os("HOME") {
                dirs.push(PathBuf::from(home).join("lib").display().to_string());
            }
            dirs.push("/usr/local/lib".into());
            dirs.push("/usr/lib".into());
        }
        _ => {}
    }
    Some((var, dirs.join(":")))
}

/// Waits for a game process to exit and says how it ended.
async fn wait_exit(exited: &mut watch::Receiver<Option<String>>) -> String {
    let _ = exited.wait_for(Option::is_some).await;
    exited.borrow().clone().unwrap_or_default()
}

/// Waits for the child `pid` to exit (blocking) and says how it ended: `exit status: 0`, `signal: 9 (SIGKILL)`.
fn wait_pid(pid: u32) -> String {
    use std::os::unix::process::ExitStatusExt;
    let mut status = 0;
    loop {
        // SAFETY: waitpid on a pid with a valid out-pointer
        let r = unsafe { libc::waitpid(pid as libc::pid_t, &mut status, 0) };
        if r == pid as libc::pid_t {
            return std::process::ExitStatus::from_raw(status).to_string();
        }
        let err = std::io::Error::last_os_error();
        if err.kind() != std::io::ErrorKind::Interrupted {
            // ECHILD: it ended while gmode was replacing itself, and the gmode before collected it
            return format!("ended while gmode was being replaced ({err})");
        }
    }
}

/// The last `n` lines of the file at `path` ("" when there's none), read from its end.
fn tail(path: &Path, n: usize) -> String {
    let Ok(mut f) = std::fs::File::open(path) else {
        return String::new();
    };
    let len = f.metadata().map(|m| m.len()).unwrap_or(0);
    let mut want: u64 = 64 * 1024;
    loop {
        let from = len.saturating_sub(want);
        let mut bytes = Vec::new();
        if f.seek(std::io::SeekFrom::Start(from)).is_err() || f.read_to_end(&mut bytes).is_err() {
            return String::new();
        }
        let text = String::from_utf8_lossy(&bytes);
        let lines: Vec<&str> = text.lines().collect();
        // the first line read may be cut off: it counts only when the read started at the beginning
        let whole = if from == 0 {
            lines.len()
        } else {
            lines.len().saturating_sub(1)
        };
        if whole >= n || from == 0 {
            let skip = lines.len() - whole.min(n);
            return lines[skip..].join("\n");
        }
        want *= 4;
    }
}

/// `cargo <args>` in `root`; Err carries the compiler's errors, without the progress lines.
pub(crate) async fn cargo_build(root: &Path, args: &[String]) -> Result<(), String> {
    let out = Command::new("cargo")
        .args(args)
        .env("CARGO_TERM_COLOR", "never")
        .current_dir(root)
        .stdin(Stdio::null())
        .kill_on_drop(true)
        .output()
        .await
        .map_err(|e| format!("couldn't run cargo: {e}"))?;
    if out.status.success() {
        return Ok(());
    }
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let noise = [
        "Compiling ",
        "Blocking ",
        "Building ",
        "Checking ",
        "Locking ",
        "Updating ",
        "Downloaded ",
    ];
    let kept: Vec<&str> = text
        .lines()
        .filter(|l| !noise.iter().any(|n| l.trim_start().starts_with(n)))
        .collect();
    let shown: Vec<&String> = args
        .iter()
        .filter(|a| !a.starts_with("--message"))
        .collect();
    Err(format!(
        "cargo {} failed ({}):\n{}",
        shown
            .iter()
            .map(|a| a.as_str())
            .collect::<Vec<_>>()
            .join(" "),
        out.status,
        kept.join("\n")
    ))
}

/// A hash of the protocol and console crates `project` builds (None when it builds none from source).
async fn client_hash(project: &Project) -> Option<String> {
    let dirs = project.client_dirs.clone();
    if dirs.is_empty() {
        return None;
    }
    tokio::task::spawn_blocking(move || version::dirs_hash(&dirs).ok())
        .await
        .ok()
        .flatten()
}

fn head(s: &str, n: usize) -> String {
    let lines: Vec<&str> = s.lines().collect();
    if lines.len() <= n {
        return s.to_string();
    }
    format!(
        "{}\n... ({} more lines)",
        lines[..n].join("\n"),
        lines.len() - n
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn a_dynamically_linked_game_finds_libstd() {
        // `bevy/dynamic_linking` games link the toolchain's libstd-*.dylib, which lives in the host's target libdir
        let dir = sysroot_lib(Path::new(".")).expect("rustc --print target-libdir");
        let libstd = std::fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .any(|e| e.file_name().to_string_lossy().starts_with("libstd-"));
        assert!(libstd, "no libstd in {}", dir.display());
        let (_, path) = dylib_path(Path::new("/w/target"), Some(&dir)).unwrap();
        assert!(
            path.starts_with(&format!(
                "/w/target/debug/deps:/w/target/debug:{}",
                dir.display()
            )),
            "{path}"
        );
    }
}
