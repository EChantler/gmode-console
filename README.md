# gmode-console

Develop a Rust game with Claude Code from inside the running game. Press ` in the game to open a console, type what
you want changed, and Claude edits the source; the game rebuilds and restarts itself without losing its state.

The `gmode` command is the supervisor: it runs `claude` as a child over two-way stream-json, builds
the game with cargo and restarts it, and talks to the game over one local TCP socket. The game links a small console
adapter for its engine; gmode itself knows no engine.

gmode-console is an independent project: it isn't affiliated with, endorsed by or supported by Anthropic. It drives
the `claude` command (Claude Code) you have installed and signed in to, and uses your own Claude account and plan.

## Layout

- `crates/gmode-console`: the supervisor binary. `gmode` (or `gmode run`) supervises; `gmode restart`, `gmode log`,
  `gmode screenshot` and `gmode upgrade` are the commands Claude runs.
- `crates/gmode-protocol`: the messages between gmode and its clients, as newline-delimited JSON.
- `crates/gmode-client`: the engine-free half of the console: the connection, the view model, the actions, text
  helpers. See its [README](crates/gmode-client/README.md) for writing an adapter.
- `crates/gmode-raylib`: the console for raylib games, on top of gmode-client (input and drawing only).
- `crates/gmode-bevy`: the console for Bevy games as one plugin, which also keeps the game's state across restarts
  (Bevy reflection) and answers screenshots. See its [README](crates/gmode-bevy/README.md).
- `crates/gmode-demo`: a small Bevy game on gmode-bevy, so that `gmode` run in this workspace has a game: gmode
  developing gmode (see [Developing gmode with gmode](#developing-gmode-with-gmode)).
- `crates/gmode-demo-raylib`: the same on raylib (Rock Dodge: a ship dodging falling rocks), run with `gmode -p
  gmode-demo-raylib`. Both demos share this workspace's `.gmode/`.

The game is never the parent of `claude`: restarting the game would kill Claude in the middle of the turn that asked
for the restart. gmode is the parent of both.

## Using it in a game

```sh
cargo install --path crates/gmode-console     # once
```

Add the adapter to the game's package and hook it up:

- raylib: `gmode-raylib = { path = ".../gmode/crates/gmode-raylib" }`, called from the main loop (the adapter's docs
  show the three calls);
- Bevy: `gmode-bevy = { path = ".../gmode/crates/gmode-bevy" }`, then

  ```rust
  App::new()
      .add_plugins(DefaultPlugins)
      .add_plugins(GmodePlugin)
      .persist_resource::<Score>()          // the state that survives a restart
      .persist_component::<Player>()
      .add_systems(Startup, spawn_player.run_if(gmode_bevy::fresh_start))
  ```

Then, anywhere in the game's Cargo project:

```sh
gmode                                   # builds and launches the game; Claude starts on your first prompt
gmode --model opus                      # the agent's model (default: sonnet)
gmode --permission-mode bypassPermissions   # never ask (default: auto)
gmode --no-usage                        # don't read the plan's quota from api.anthropic.com
gmode prompt "make the orb orange"      # from another terminal: a prompt as if typed in the console (scripts, a hidden window)
cargo run                                # the game alone: the console is inert, as in a shipped game
```

The first raylib build compiles raylib from source, which needs `cmake` (`brew install cmake`). gmode-bevy turns on
only features of Bevy's default set, so it doesn't change (or rebuild) the Bevy of a game on Bevy's defaults.

### Finding the game

gmode runs `cargo metadata` where it starts and works in the workspace root. The game is, in this order:

0. the package `-p/--package` names (`gmode -p <name>`, or `gmode run -p <name>`), above every rule below; an
   unknown package or one without a binary is an error that lists the games;
1. the package `[workspace.metadata.gmode] package = "..."` names;
2. the one member package with a `[package.metadata.gmode]` table (an empty one will do);
3. the one binary package that depends on a gmode adapter (a crate that ships a `gmode-prompt.md`, such as
   gmode-raylib);
4. the only binary package.

Anything else stops gmode with a message that lists the candidates and says how to name the game: `-p <name>` for one
run, or the workspace setting for every run. (This workspace has two games with a `[package.metadata.gmode]` table, so
it sets `package = "gmode-demo"`: a bare `gmode` runs the Bevy demo.) It builds with `cargo build -p <package> --bin
<bin> [--features ...]` and runs `<target dir>/debug/<bin>` in the workspace root, with `CARGO_MANIFEST_DIR` and the
dylib search path set as `cargo run` would set them (so Bevy finds `assets/` and `dynamic_linking` works).

### Settings

All optional, in the game's Cargo.toml as `[package.metadata.gmode]` or the root one as `[workspace.metadata.gmode]`
(the package's win key by key; an unknown key is an error):

```toml
[package.metadata.gmode]
bin = "game"                    # the game's binary, when the package has several
features = ["dev-tools"]        # cargo features to build it with
watch = ["assets"]              # more directories (from the workspace root) whose changes bump the version
model = "opus"                  # Claude's model when --model isn't given
permission-mode = "acceptEdits" # when --permission-mode and GMODE_PERMISSION_MODE aren't given
autocompact-above = 200000      # compact an idle conversation from this size (0: never); see Autocompaction
prompt = "The state is `GameState` in src/game.rs."   # appended to Claude's system prompt
```

`package = "..."` goes in the workspace table only.

### Environment

| Variable | Read by | Does |
| --- | --- | --- |
| `GMODE_ADDR` | the game, the CLI | where gmode listens; gmode sets it for the game and for Claude |
| `GMODE_DIR` | the game | gmode's data dir (`.gmode/`); gmode sets it for the game |
| `GMODE_HIDDEN=1` | the game's adapter | open the window hidden and unfocused (smoke tests); gmode passes it on |
| `GMODE_CLAUDE_BIN` | gmode | the `claude` to run (`--claude-bin`) |
| `GMODE_BD_BIN` | gmode | the `bd` the Beads view runs (`--bd-bin`) |
| `GMODE_PERMISSION_MODE` | gmode | Claude's permission mode (`--permission-mode`) |
| `GMODE_AUTOCOMPACT_ABOVE` | gmode | the size from which an idle conversation is compacted (`--autocompact-above`) |
| `GMODE_USAGE=off` | gmode | don't read the quota endpoint (`--no-usage`) |
| `GMODE_HANDOVER` | gmode | set by a gmode for the build it switches to (`gmode upgrade`): the handover file |
| `GMODE_UPGRADE_BIN` | gmode | `gmode upgrade` switches to this already-built gmode instead of building one (tests) |
| `GMODE_TEST_FAIL_STARTUP=1` | gmode | a gmode taking over from another panics during startup, to test the rollback |

Without `GMODE_ADDR` the game's console is inert: nothing drawn, no keys taken, no threads, no files.

### Files

gmode keeps its files in `.gmode/` in the workspace root, which holds a `.gitignore` of `*`, so the project's own
`.gitignore` needn't know about it:

| File | What it holds |
| --- | --- |
| `port` | the port gmode listens on (127.0.0.1), for `gmode log` and friends run outside Claude |
| `session` | Claude's session id, resumed by the next claude gmode starts |
| `state.json`, `state.ron` | the game's state, saved before a restart (the game writes it: JSON by the raylib convention, a Bevy scene by gmode-bevy) |
| `overlay.json` | whether the console was open, the view, and any unsent input |
| `game.log` | the game's stdout and stderr since gmode started (the game writes it directly), and gmode's `=== game started ===` lines |
| `handover.json` | during `gmode upgrade`'s switch only: what the old gmode hands the new one |
| `prev/gmode` | the gmode that ran before the last `gmode upgrade`, to go back to if the new one fails to start |
| `screenshot.png`, `attach.png` | the latest `gmode screenshot` and F2 attachment |
| `build.json` | the last successful build: the version, and each game's own source hash (a workspace with several games, such as this one, shares `.gmode/` and the version) |
| `spend.jsonl` | one row per finished Claude turn: `{ts, claude_session_id, model, cost_usd}` |
| `spend-total.json` | the last `total_cost_usd` claude reported for each conversation |

Closing the game window shuts gmode down too. Ctrl-C (or SIGTERM) asks the game to save and quit, then stops Claude.
To start the game with a fresh state, delete `.gmode/state.json` (`.gmode/state.ron` for Bevy); to start a new
conversation, delete `.gmode/session`.

## Starting a new game

```sh
gmode new raylib ~/Projects/rocks            # a raylib game, from the Rock Dodge sample
gmode new bevy ~/Projects/orbs --run         # a Bevy game, from the orb-and-sparks sample, started at once
cd ~/Projects/rocks && gmode
```

`gmode new <raylib|bevy> <path> [--name <crate name>] [--gmode <checkout dir>] [--own-target] [--run]` makes a
folder that is ready for `gmode`:

- `src/` is copied from the sample (`crates/gmode-demo-raylib` or `crates/gmode-demo`) in the gmode checkout this
  binary was built from (or `--gmode`), as the sample is now, so edits made to a sample from inside gmode show in the
  next new game. The window title is the crate's name.
- `Cargo.toml` comes from a template (`crates/gmode-console/templates/<engine>/`; a unit test keeps its dependencies equal to
  the sample's): the package (the folder's name made into a crate name, or `--name`; names gmode's own crates use are
  refused), the sample's dependencies, the adapter as a path dependency on the checkout (relative when the two share a
  parent directory), a `[package.metadata.gmode] prompt`, the same dev profiles as this workspace, and for Bevy a
  `dev` feature (`bevy/dynamic_linking`).
- `.cargo/config.toml` points `target-dir` at the checkout's `target/`, and `Cargo.lock` starts as the checkout's (cargo
  trims it), so the game builds with the versions gmode is tested with and reuses what is compiled there: a new Bevy
  game takes seconds instead of a ~13 min, ~5 GB first build. `--own-target` skips the config file (and the sharing).
  gmode finds the binary through `cargo metadata`'s `target_directory`, so it doesn't care where it is.
- `.gitignore`, a `README.md`, a `CLAUDE.md` for Claude sessions outside gmode, and a `git init` unless the folder is
  already in a git work tree. Nothing is committed.

The folder must not exist or must be empty. With `--run` gmode changes into the folder and starts as a bare `gmode`
there would.

## The console

| Key | Does |
| --- | --- |
| ` or F1 | open or close the console (while it's open the game is paused) |
| Tab | step through the Console, Beads and Changes views |
| Enter | send the prompt |
| Backspace | delete the character before the cursor |
| Left / Right | move the cursor in the prompt; with Alt (Option on macOS), by a word |
| Up / Down | cycle through the prompts you've sent; Down past the newest brings back what you were typing |
| Esc | interrupt Claude while it's working; close the console when it's idle |
| F2 | attach a screenshot of the game to the next prompt |
| F5 | rebuild and restart the game |
| Shift+F5 | build gmode itself and switch to it (`gmode upgrade`) |
| y / n | answer a permission prompt (`Allow Bash: ...? [y/n]`) |
| Mouse wheel, PageUp, PageDown | scroll the transcript |

The console shows your prompts, Claude's replies, its tool calls as dimmed one-liners (`Edit src/game.rs`,
`Bash: gmode restart`), gmode's status lines, and the cost of each turn. Prompts you send while Claude is working
wait until its turn ends. When the console is closed, a hint in the bottom right says when there's something new or
Claude is working, and the game's version shows small in the bottom left. While Claude works, the status line and
that hint show for how long (`Claude is working 2m 05s`).

A footer strip at the bottom of the console shows, left to right:

- the game's version (`v0.1.5`), as gmode built it, and the version of gmode itself (`gmode 0.1.0`); gmode tells
  the game both over the protocol;
- the tokens in context and their share of the model's context window: `context 84k · 42%`, amber from 80% and red
  from 95%. gmode asks Claude Code when it starts claude, after each turn and after a compaction, and follows each
  message in between; it keeps the last count for the next start. `context ...` until there is one;
- the Claude plan's quota: `5h 23% · resets 14:10` and `week 41% · resets Fri 09:00`, in local time, amber from 80%
  and red from 95%. It says `quota: signed out` when Claude Code has no valid token, `quota: off` with `--no-usage`
  until claude reports it, and `quota: ...` when it's unknown or out of date;
- what Claude has cost: `spend  session $0.42 · today $1.10 · week $6.30 · all $12.90` (the conversation in use, since
  local midnight, since Monday 00:00, everything).

A window too narrow for one line gets two.

### The Beads view

Tab shows the project's beads (bd issues), grouped as In progress, Ready, Blocked (open, but something it depends on
isn't done), Deferred and Closed (the last 7 days), one per line as `id  P2  type  title`.

| Key | Does |
| --- | --- |
| Up / Down, PageUp / PageDown, mouse wheel | select a bead |
| Enter | open it: title, status, priority, type, description, design, acceptance criteria, notes, dependencies |
| Up / Down (in a bead) | scroll |
| c (in a bead) | switch to the console with `Work on <id>: <title>` in the input, to edit and send |
| Esc or Backspace (in a bead) | back to the list |
| Esc (in the list) | close the console |

gmode runs, concurrently and in the workspace root, `bd list --json --flat --brief -n 0`, `bd ready --json -n 0` and
`bd list ... --status closed --closed-after <7 days ago>`, and `bd show <id> --json` for one bead. A bd older than 1.3.0, without `--brief` and `--brief-deps`, is run again without them. It caches the list for 10 s, and reads it when the view opens, every 10 s while it's open, and after
each Claude turn. A bd that fails shows as one line: `bd: ...` or `bd not installed`. A project without a `.beads/`
at its root has no beads database: the view says so and how to start one (`bd init`), and Claude's system prompt
leaves bd out.

### The Changes view

The changelog: each version gmode built, with when (local time) and what it was for, newest at the bottom. The note is
`gmode restart -m "..."`'s message, which Claude's system prompt asks for; without one, the prompt Claude was working
on, or `Rebuilt with F5` / `Built when gmode started`. Only a build that makes a new version adds a line, so a change
to gmode's own crates, which leaves the game's version alone, doesn't. Up / Down, PageUp / PageDown and the mouse
wheel scroll. gmode keeps it in `.gmode/changelog.jsonl` and shows the last 200 versions.

### Autocompaction

Claude's prompt cache expires when a conversation sits idle (after an hour, or 5 minutes, as its messages say). A
prompt sent later writes the whole history to the cache again. So gmode sends `/compact` once, shortly before that: 5
minutes before an hour's cache expires, 1 minute before a 5-minute one. The console says so, and the next prompt works
from the summary.

- Only conversations of at least 100000 tokens: compacting costs a request of its own. Change it with
  `--autocompact-above TOKENS`, `GMODE_AUTOCOMPACT_ABOVE` or `autocompact-above` in the gmode metadata; 0 switches it
  off. A change to the metadata counts from the next restart.
- Never during a turn or while a permission question or a prompt waits, and not again until you've sent a prompt.
- Not once the cache has expired (the computer slept, gmode wasn't running).

## Restarts and state

`gmode restart`, F5 and gmode's own startup all do the same thing, one at a time:

1. Read the project again (`cargo metadata`), decide the version (see below), then build the game.
2. If the build fails, the old game keeps running. `gmode restart` prints the compiler errors and exits with
   status 1, so Claude sees them in its Bash tool result and fixes them.
3. If the build succeeds, gmode sends the game `{"type":"save_and_quit"}`. The game saves its state and exits. After
   3 s gmode kills it.
4. gmode starts the new binary, which loads its state, and waits for it to connect. `gmode restart` prints
   `restarted 0.1.4 → 0.1.5` (or `restarted 0.1.5 (no changes)`), or the log tail if the new game crashed while
   starting. The console's transcript says the same.

How the state survives is the game's: the adapter's `gmode-prompt.md` tells Claude its engine's convention (for
raylib: a serde struct saved as JSON in the console's data dir on `quit_requested()`; for Bevy: the resources and
components named with `persist_resource`/`persist_component`, which gmode-bevy saves and restores itself).

### Versions

The game's version is the `version` in its package's Cargo.toml (major.mid.minor), or, when the package inherits it
(`version.workspace = true`), the `version` of `[workspace.package]` in the root Cargo.toml, which every member that
inherits it shares. Before each build, gmode hashes what the game build is made of: the game package's directory, its
path dependencies inside the workspace root (not crates outside it, such as gmode's own), any `watch` directories, the
root `Cargo.toml` and `Cargo.lock`; without `target` or hidden files, and leaving out the version line and the
Cargo.lock versions of the packages that carry it. If that hash differs from the one in `.gmode/build.json`, gmode
bumps the patch (0.1.4 → 0.1.5) where the version is set and builds; cargo updates Cargo.lock. A build that fails puts
the previous version back, so each build that ships gets exactly one number. Nothing changed means no bump, and the
first build (no `build.json` yet, or none of this game's yet) is recorded as it is. The hash is kept per game and per
version home: with two games sharing `.gmode/` and the workspace version, switching between them never reads the other
game's hash as a change, so it doesn't bump, and a version the other game bumped meanwhile is simply the current one.

A bump of an inherited version changes `CARGO_PKG_VERSION` of every member that inherits it, so cargo recompiles them
all: in this workspace a demo restart with a change takes about 20 s (18 to 22 s measured on an M4), against 9 s to
rebuild the demo alone. Path dependencies that pin the version (`version = "0.1.0"` in
`[workspace.dependencies]`) match every patch bump; a mid or major bump by hand must update them too.

Mid and major bumps are made by hand: edit the version (to 0.2.0, say). A version that isn't the one last built is
built as it is, without a bump, and the next change goes on from it (0.2.1).

### Crashes

If the game crashes, gmode doesn't relaunch it in a loop. It records the exit status, tells the console, and the
next `gmode restart` reports it. gmode keeps the console transcript (the last 500 lines) and replays it to every
game that connects, so the console fills back in after a restart.

## Upgrading gmode in place

`gmode upgrade` (or Shift+F5 in the console) rebuilds gmode itself and replaces the running supervisor with the new
build without losing the game or the conversation. It's how a change to the supervisor or the protocol takes effect
while you develop gmode (see [Developing gmode with gmode](#developing-gmode-with-gmode)).

1. gmode finds its source: the workspace with the `gmode` package, which is the current project when it has it
   (gmode's demo), else the workspace of the gmode crates the game builds by path (found through `cargo metadata`).
   It copies the running binary to `.gmode/prev/gmode` (from a descriptor opened at startup, since the build may
   replace the file it started from) and runs `cargo build -p gmode-console` there. In gmode's own workspace that build
   counts for the shared version like a demo build: a change bumps it.
2. If the build fails, `gmode upgrade` prints the compiler errors and exits with status 1; the running gmode carries
   on unchanged. If it works, it answers `built gmode 0.1.4; switching after this turn` (Claude ran it inside a turn,
   so it gets its answer first), or `switching now` when no turn is running. Prompts sent meanwhile wait for the new
   gmode.
3. The switch, once the turn is over: gmode closes claude's input (claude exits; the next prompt resumes the
   conversation with `--resume`, as after any start), writes `.gmode/handover.json` (the transcript, the queued
   prompts, the session, the game's pid and generation, its version and what its protocol and console crates were
   built from, the last turn's cost, the quota, bd's list, the installed copy to update), asks the new binary to check
   it (`gmode check-handover <file>`, hidden), clears `FD_CLOEXEC` on the listening socket and `exec`s the new binary
   in the same process, with the same arguments and `GMODE_HANDOVER` set.
4. The new gmode takes the socket over (same port), adopts the game (still the same pid's child: its output goes to
   `.gmode/game.log` directly, so nothing depended on the old image), and says `gmode upgraded 0.1.3 → 0.1.4` in the
   console. The game's console reconnects at once: its connection lands in the socket's backlog while the new image
   starts, and is answered within a second or two (most of it the new image's `cargo metadata`). If the protocol's or
   gmode-client's sources changed since the game was built, the new gmode restarts the game through the normal path
   (the game saves and comes back); otherwise the game runs on untouched.
5. A new gmode that fails before it's serving (an error, or a panic: a hook catches those during startup) execs
   `.gmode/prev/gmode` with the same handover; the old gmode comes back on the same port, with the game, and the
   console says `The new gmode failed to start: ...; back on the old one`.
6. A gmode started from where `cargo install` puts binaries (`$CARGO_INSTALL_ROOT/bin`, `$CARGO_HOME/bin`,
   `~/.cargo/bin`) then replaces that copy with the new build (a temp file in the same directory, then a rename, so a
   gmode running from the old file elsewhere isn't touched), and the next `gmode` you start runs the new code. One
   started from a target dir leaves installed copies alone.

Unix only (macOS and Linux).

## Commands Claude runs

```sh
gmode restart [-m NOTE] # rebuild and restart, keeping state; compiler errors and exit status 1 on failure
gmode log [--lines N]   # the tail of the game's stdout and stderr, panics included
gmode screenshot        # saves a PNG of the game (without the console) and prints its absolute path
gmode upgrade           # rebuild gmode and switch to it after this turn; compiler errors and exit status 1 on failure
```

They find gmode through `GMODE_ADDR`, which gmode sets for its children, or else through `.gmode/port` in the
current directory or a parent. gmode puts its own directory first on Claude's `PATH`, so `gmode` resolves.

## How gmode drives Claude

```
claude --input-format stream-json --output-format stream-json --verbose --permission-prompt-tool=stdio \
  --model <model> --permission-mode <mode, default auto> --append-system-prompt <prompt> [--add-dir <dir>...] \
  --allowedTools "Bash(cargo:*)" "Bash(gmode:*)" "Bash(bd:*)" --disallowedTools AskUserQuestion [--resume <session id>]
```

The system prompt is gmode's engine-agnostic part (the game runs; restart, screenshot, log; the version; where
gmode's own source is; bd when there's a beads database), then each adapter's `gmode-prompt.md`, then the project's
`prompt`. `gmode claude-command`, run in a game's project, prints this command line and the prompt without starting
anything (it only runs `cargo metadata`).

Claude runs in the game's workspace root, so editing a crate outside it would ask for a y/n every time. gmode finds,
through `cargo metadata`, the path dependencies in the game's build (its dependency closure, dev-dependencies left
out) whose manifests are outside the root, groups them by their workspace root (the nearest directory above them with
a `[workspace]` Cargo.toml; for gmode's crates, the gmode checkout) and passes each directory with `--add-dir`. When
that's gmode's own checkout (it has `gmode-client`), the system prompt says so: the console is gmode's, a change to
`gmode-client` or the adapter shows after `gmode restart`, one to the supervisor or the protocol needs `gmode
upgrade`, and either affects every game using that checkout. Other outside crates get a line naming them.

- gmode starts `claude` on the first prompt, and again on the next prompt (with `--resume`) if it has exited. It
  runs in its own process group, without the `CLAUDECODE`, `CLAUDE_CODE_*` and `ANTHROPIC_MODEL` variables of any
  Claude Code session gmode was launched from.
- On stdin, gmode sends an `initialize` control request, then user messages (text, plus a base64 PNG for an F2
  screenshot), `interrupt` control requests, and `control_response`s to permission prompts. A dedicated writer task
  writes them, so the stdout reader never waits.
- On stdout, gmode reads `system`/`init` (the session id), `assistant` (text, tool calls and the message's `usage`),
  `rate_limit_event` (the plan's quota), `result` (the turn is over, with claude's `total_cost_usd`), and
  `control_request`s. A `can_use_tool` request becomes a y/n prompt in the console; any other subtype is answered with
  an error.
- If `claude` exits unexpectedly, the console shows its last 30 stderr lines.

Claude runs in `auto` permission mode by default: a classifier lets safe steps through and
stops risky ones. `cargo`, `gmode` and `bd` commands are always allowed. Anything that still needs your answer shows a
y/n prompt in the console, which opens by itself when one arrives.

### Quota and spend

The quota comes from the endpoint Claude Code's `/usage` reads, `https://api.anthropic.com/api/oauth/usage`. It is
undocumented, so it can change or be restricted without notice; the footer then shows no quota, and `GMODE_USAGE=off`
(`--no-usage`) never reads it. It is read about once a minute (never within 15 s of the last read, backing off on 429 and reading less often for a while after one),
and for free from claude's `rate_limit_event` lines between reads. The token is Claude Code's own: read fresh for each
request (from the Keychain's `Claude Code-credentials` on a Mac, else `~/.claude/.credentials.json`), passed to curl on
stdin so `ps` never shows it, never logged, and never refreshed (refreshing rotates the refresh token and can sign
Claude Code out).

A turn's cost is the rise in the result's `total_cost_usd`, which is cumulative per claude process. A process started
with `--resume` may restore the conversation's earlier cost into that total, so its first rise is read against the
conversation's last total (`spend-total.json`) and an estimate from the turn's messages' `usage`.

**Caveat:** the stream-json control protocol is the one the Agent SDK uses internally to talk to Claude Code. It isn't
a documented, stable API, so a Claude Code update can change it. The unit tests in `crates/gmode-console/src/claude.rs` pin
down the messages gmode relies on.

## Developing gmode with gmode

This workspace has two games of its own: `crates/gmode-demo` (a Bevy orb catching sparks, drawn with `bevy_ui` so it
needs no Bevy features beyond gmode-bevy's) and `crates/gmode-demo-raylib` (a raylib ship dodging rocks), so gmode
can be developed from inside a running gmode:

```sh
cd ~/Projects/gmode
gmode                         # the Bevy demo, named in [workspace.metadata.gmode]
gmode -p gmode-demo-raylib   # the raylib demo (its first build is cheap: raylib is built for gmode-raylib anyway)
```

Both keep their state in the shared `.gmode/` (`state.ron` for Bevy, `state.json` for raylib) and share the Claude
conversation; only one gmode runs per workspace (a second one is refused: "gmode is already running").

Prompt from its console as in any game. Claude runs in this workspace, so gmode's whole source is in reach:

- a change to the demo, to the console (`gmode-client`) or to the Bevy adapter (`gmode-bevy`) shows after `gmode
  restart` (F5), which rebuilds the demo and restarts it with its state;
- a change to the supervisor (`crates/gmode-console`) or the protocol (`gmode-protocol`) needs `gmode upgrade` (see
  below): the running gmode builds itself and replaces itself at the end of Claude's turn, keeping the game, the port
  and the conversation.

gmode's crates and the demos share `[workspace.package] version`, and each demo watches `crates/gmode-console`
(`[package.metadata.gmode] watch`), so the version counts changes anywhere in gmode: a restart or upgrade whose
sources changed bumps it once, for every crate. The beads here (`bd ready`) are gmode's own, local only (no push).

The same works from any game that points at this checkout by path: gmode gives Claude this
directory with `--add-dir`, and the prompt says a change here affects every game that uses it.

## Tests

```sh
cargo test --workspace                                                  # everything below but the real runs
cargo clippy --workspace --all-targets -- -D warnings
cargo test -p gmode-console --test real_claude -- --ignored --nocapture       # real haiku turns (costs a little)
cargo test -p gmode-console --test real_usage -- --ignored --nocapture        # one real read of the quota endpoint
GMODE_HIDDEN=1 cargo run -p gmode-raylib --example console_preview -- /tmp/preview   # the console, as PNGs
GMODE_HIDDEN=1 cargo run -p gmode-bevy --example bevy_console_preview -- /tmp/preview   # the Bevy one
```

`cargo test` without `--workspace` leaves gmode-bevy out (`default-members`): its first build compiles Bevy, which
takes minutes. The automated tests never reach the network: they run gmode with `GMODE_USAGE=off`.

- `gmode-protocol`: every message round-trips as the JSON shown in its docs.
- `gmode` unit tests: finding the game with `cargo metadata` (one package, a workspace with an adapter-dependent
  binary, several candidates, the metadata tables, no binary, no project); the system prompt's parts; how each
  stream-json line maps to console events; the version plan and the source hash; the quota; a turn's cost; bd's
  output (real bd 1.3.0 JSON in `tests/fixtures/bd`).
- `gmode/tests/claude_flow.rs`: gmode with a fake `claude` (`examples/fake_claude.rs`, through `GMODE_CLAUDE_BIN`)
  and the test acting as the game: the game's info (its version) first on connect, the system prompt with an
  adapter's and the project's paragraphs, prompts with screenshots, permissions, queued prompts, interrupts, claude
  exiting and being resumed, the transcript replay, the quota, the spend and the beads.
- `gmode/tests/restart.rs`: gmode supervising a tiny std-only fake game in a scratch workspace: builds, restarts
  keeping state, compiler errors, crashes, `log`, `screenshot`, SIGTERM, the version bumps and the version told to
  the game over the protocol.
- `gmode/tests/upgrade.rs`: `gmode upgrade` from a fake claude's turn, with a fake game that reconnects and copies
  of gmode as the new builds (`GMODE_UPGRADE_BIN`): the switch at the turn's end, the same pid and port, the same
  game reconnected and not restarted, the installed copy (in a scratch `CARGO_INSTALL_ROOT`) replaced, the next
  prompt resuming the conversation; a new gmode that panics at startup going back to the old one; one that can't run
  refused. Unit tests cover the handover round trip, picking the source workspace and the binary copies.
- `gmode-client`: against a scripted gmode on a local socket and without one (inert): keys, prompts, permissions,
  interrupts, scrolling, screenshots answered later, save-and-quit and exit, the Beads view, wrapping and the footer,
  the game's own notes, reconnecting after a dropped connection (but not after another game took over).
- `gmode-bevy`: Bevy's keys as the console's input, the console's layout, and headless apps (`MinimalPlugins`)
  against a scripted gmode: the state saved on save-and-quit and restored before `Startup` (`fresh_start`), saved
  states that no longer fit (a fresh start and a console line), the keys kept from the game and `Time<Virtual>`
  paused while the console is open, and a game without gmode (nothing taken, nothing saved).

## License

MIT: see [LICENSE](LICENSE).
