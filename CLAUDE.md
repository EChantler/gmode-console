# gmode-console: notes for agents

gmode-console (command: `gmode`) lets a Rust game be developed with Claude Code from a console inside the running game. README.md explains it;
crates/gmode-client/README.md is the adapter author's guide.

- `crates/gmode-console` (the supervisor binary) knows no engine: engine knowledge lives in the adapters (`gmode-raylib`,
  `gmode-bevy`), including their paragraph of Claude's system prompt, `gmode-prompt.md`.
- `gmode new <engine> <path>` (`crates/gmode-console/src/new.rs`) copies a demo's `src/` at run time and writes a
  Cargo.toml from `crates/gmode-console/templates/<engine>/`; when a demo's dependencies change, a unit test says to change
  the template too. Demos take their window title from `CARGO_PKG_NAME`: keep demo-specific names out of their sources.
- `crates/gmode-protocol` is shared by gmode and every client: change a message on both sides, keep new fields
  `#[serde(default)]` so older games and gmode versions still parse, and extend the round-trip tests.
- `crates/gmode-client` holds all console behaviour (keys, views, texts, colours); adapters only translate input and
  draw. A behaviour change goes in the client so every adapter gets it.
- The reader loops never block: claude's stdout reader in `host.rs` hands files, bd and curl to tasks of their own,
  and the client's frame-side methods only touch channels.
- `gmode upgrade` (`upgrade.rs`, the `upgrade`/`switch`/`after_upgrade` part of `host.rs`) hands state from one
  gmode image to the next in `.gmode/handover.json`: something new in `Inner` that the user would miss after a
  switch goes in `Handover` too (`#[serde(default)]`, so an older or newer gmode still reads it). The game is
  tracked by pid (a `waitpid` thread) and writes its output to `.gmode/game.log` itself, so nothing about it may
  depend on a pipe, task or handle of the old image.
- The OAuth token (usage.rs) is read fresh, passed to curl on stdin, never refreshed, never logged or put in fixtures.
- Checks: `cargo test --workspace`, `cargo clippy --workspace --all-targets -- -D warnings` (without `--workspace`,
  `default-members` leaves out gmode-bevy, whose first build compiles Bevy). Tests never reach the network
  (`GMODE_USAGE=off`) and never open a visible window (`GMODE_HIDDEN=1` for anything raylib or Bevy).
  `GMODE_HIDDEN=1 cargo run -p gmode-raylib --example console_preview -- /tmp/preview` renders the console to PNGs;
  `-p gmode-bevy --example bevy_console_preview` renders the Bevy one.

## Working on gmode from inside its demo

When `gmode` runs in this workspace, the game is `crates/gmode-demo` (Bevy), or `crates/gmode-demo-raylib` (raylib)
when it was started as `gmode -p gmode-demo-raylib`; the console you're prompted from is the code you're editing.
Both demos share `.gmode/` (`state.ron` and `state.json` don't collide) and the Claude session.

- `gmode restart` rebuilds the running demo and everything it's built from (`gmode-bevy` or `gmode-raylib`,
  `gmode-client`, `gmode-protocol`) and restarts it with its state: that's how a console change (keys, views,
  texts, drawing) shows. The other demo isn't built; a change to the console crate only it uses shows when gmode is
  started with it.
- A change to the supervisor (`crates/gmode-console`) or the protocol needs `gmode upgrade`. It builds `-p gmode-console` (compiler
  errors and exit status 1 if that fails; the running gmode carries on), then, when your turn ends, the running
  gmode execs the new build: same pid and port, the game keeps running and reconnects, and the next prompt resumes
  this conversation. If the new build fails to start, the old one comes back and the console says why. A protocol or
  `gmode-client` change also restarts the game afterwards, since it was built against the old ones. So: run
  `gmode upgrade` last, then end your turn.
- gmode bumps `[workspace.package] version` (shared by every crate here, both demos included) once per build whose
  sources changed; don't bump it yourself. A bump recompiles every gmode crate: a restart takes about 20 s.
- Before saying you're done: `cargo test --workspace` and `cargo clippy --workspace --all-targets -- -D warnings`.
  Tests run gmode with a fake claude and never open a window or reach the network.
- What you change here also changes every game that uses this checkout by path.
