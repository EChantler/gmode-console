# Contributing to gmode-console

Issues and pull requests are welcome. gmode-console is MIT-licensed (see [LICENSE](LICENSE)); by contributing you agree
that your contribution is under that license.

- Start with [README.md](README.md) (what gmode does and how it's built) and [CLAUDE.md](CLAUDE.md) (where things live
  and the rules each crate keeps: the supervisor knows no engine, console behaviour lives in `gmode-client`, protocol
  fields stay `#[serde(default)]`). [crates/gmode-client/README.md](crates/gmode-client/README.md) is the guide for
  writing an adapter for another engine.
- Before you open a pull request, run:

  ```sh
  cargo fmt --check
  cargo test --workspace
  cargo clippy --workspace --all-targets -- -D warnings
  ```

  The tests use a fake claude, never reach the network (`GMODE_USAGE=off`) and never open a visible window
  (`GMODE_HIDDEN=1` for anything raylib or Bevy). The first build of `gmode-bevy` compiles Bevy and takes a while.
- Don't bump `[workspace.package] version` for an ordinary change: gmode bumps the patch itself when a build's sources
  changed. A minor or major bump is a deliberate change of its own.
- Keep a change to one thing, with tests next to the code it changes, and say in the pull request what it is for.
