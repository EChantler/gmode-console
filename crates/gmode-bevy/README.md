# gmode-bevy

The gmode console for Bevy 0.20 games: one plugin that draws the console with `bevy_ui`, keeps the game's state across
gmode's rebuilds and restarts, and answers `gmode screenshot`. The console's behaviour is
[gmode-client](../gmode-client/README.md)'s; this crate translates Bevy's input and draws.

## In a game

```toml
[dependencies]
gmode-bevy = { path = ".../gmode/crates/gmode-bevy" }
```

```rust
use gmode_bevy::{PersistApp, GmodePlugin, fresh_start};

App::new()
    .add_plugins(DefaultPlugins)
    .add_plugins(GmodePlugin)
    .persist_resource::<Score>()          // survives a restart
    .persist_component::<Player>()        // every entity with a Player, with its persisted components only
    // spawns a restored state would duplicate run on a fresh start only:
    .add_systems(Startup, spawn_player.run_if(fresh_start))
    .run();
```

That's all: run `gmode` in the game's project. A plain `cargo run` (or a shipped game) is the game alone: the plugin
adds no UI, takes no keys, opens no sockets and reads or writes no files, and `fresh_start` is always true.

The persisted types derive `Reflect` (`persist_*` registers them and their `ReflectResource`/`ReflectComponent`).
Restored entities get their persisted components and nothing else, so attach visuals (meshes, sprites, transforms,
children) in a system on `Added<Player>` rather than where the player is spawned; then a restored player gets them
too.

## What the plugin does under gmode

- **The console.** `` ` `` or F1 opens it over the bottom two thirds of the window, over all the game's UI (a
  `GlobalZIndex` of `i32::MAX`). The keys are the reference console's (gmode's README); the text is Bevy's default
  font, Fira Mono, which has ASCII glyphs only.
- **Keys.** The plugin reads the keyboard in `PreUpdate` after Bevy's input systems. While the console is open, and
  on the frame its key opens or closes it, it then empties `ButtonInput<KeyCode>`, `ButtonInput<Key>` and the
  `KeyboardInput` messages (and while it's open the mouse wheel and buttons), so the game's systems in `Update` and
  later see no keys. Typed characters stay the game's while it's closed.
- **Pause.** While the console is open `Time<Virtual>` is paused (a pause of the game's own is left alone). The
  `console_open` run condition is there for games that want more.
- **State.** When gmode asks the game to save and quit (before each restart), and on any other way out (the window
  closed, an `AppExit` of the game's), the plugin saves the persisted resources and components as a Bevy
  scene (RON, through reflection) in `.gmode/state.ron`. At the next start it restores them in `PreStartup`, before
  the game's `Startup` systems, and inserts `Restored` (so `fresh_start` is false). A resource the game already has
  (`init_resource`) gets the saved fields set on it. If the saved state no longer fits the game's types (a renamed or
  removed field or type, a component field added without `#[reflect(default)]`), it logs why, shows it as a line in the
  console and starts fresh; the next save replaces the file. Saving takes milliseconds; gmode kills a game that
  hasn't exited 3 s after asking.
- **Screenshots.** For `gmode screenshot` and F2, the console hides for a frame, the primary window is captured, saved
  as a PNG (scaled to the window's logical size) and the console shows again.
- **Frame pacing.** Under gmode the app runs `WinitSettings::continuous()` (set in the plugin's `finish`, after
  the game's own settings), so gmode's messages are handled while you're in another app: Bevy's default updates an
  unfocused window only on a timer, which macOS stretches to a second or two for a window in the background.

`GMODE_HIDDEN=1` (with or without gmode) opens every window hidden and unfocused and runs continuously. A hidden
window's surface is never shown, so the plugin moves the cameras that draw to the primary window onto an image of
its size (`Offscreen`), makes the last of them the default UI camera, and captures screenshots from that image.

## Checking the drawing

```sh
GMODE_HIDDEN=1 cargo run -p gmode-bevy --example bevy_console_preview -- /tmp/preview
```

saves the console over a stand-in game as PNGs: closed, the Console view, a permission prompt, the Beads list and an
open bead, from a scripted gmode.

## Building

The `bevy` dependency enables only features in Bevy's default set, with `default-features = false`, so a game on
Bevy's defaults builds its Bevy exactly as before; `image` and `ron` likewise. A game that turns Bevy's defaults off
needs at least those features (see Cargo.toml).
