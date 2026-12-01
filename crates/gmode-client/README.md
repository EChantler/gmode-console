# gmode-client

The engine-free half of a gmode console: the connection to gmode, the console's view model and actions, and the
text helpers an engine adapter needs to draw it. `gmode-raylib` is the reference adapter; read its `src/lib.rs` next
to this.

A game doesn't use this crate directly: it calls its engine's adapter. An adapter does three things with a `Client`:

1. once a frame, `poll()` it and serve what it asks for (`Event::Capture`, `Event::SaveAndQuit`);
2. translate the engine's keys into an `Input` and pass it to `input()`, which says whether the console has the
   keyboard;
3. draw `view()`, with the page helpers for the transcript and the Beads view.

## Minimal adapter loop

```rust
use gmode_client::{Client, Event, Input};

let mut client = Client::from_env(); // inert unless gmode launched the game

// every frame:
for event in client.poll() {
    match event {
        // a PNG of the game without the console, to `capture.path`; answer when it's written, even frames later
        Event::Capture(capture) => {
            let result = save_frame_without_console(&capture.path); // Result<(), String>, the engine's job
            client.screenshot_done(capture.id, result);
        }
        // gmode is replacing the game with a new build; `client.quit_requested()` is true from now on
        Event::SaveAndQuit => {}
    }
}
let input = Input {
    toggle: key_pressed(Grave) || key_pressed(F1),
    enter: key_pressed(Enter),
    chars: typed_chars_if(client.view().open), // leave the game's text input alone while the console is closed
    ..Input::default()
};
let console_has_keys = client.input(&input);

if client.quit_requested() {
    // the game saves its state (to client.data_dir()), then:
    client.exit();
    // ...and the process exits
}

// draw the game, then the console from client.view() (nothing at all when !client.is_active())
```

On the way out for any other reason (the window closed), the game saves its state and calls `client.exit()` too:
that tells gmode the player quit, and gmode stops.

## What an adapter must know

- **Inert without gmode.** `Client::from_env()` without `GMODE_ADDR` starts no threads and touches no files;
  `is_active()` is false, `input()` returns false, `poll()` returns nothing. Draw nothing then.
- **`Send + Sync`, never blocking.** The client fits in an ECS resource. I/O runs on two background threads; every
  method returns at once. `revision()` goes up when the view may have changed, for retained UIs.
- **Screenshots are answered later.** `Event::Capture { id, path }` comes from `gmode screenshot` or from an F2 prompt
  (the client decides which; the adapter doesn't care). Save the frame *without* the console to `path`, overwriting
  it, then call `screenshot_done(id, Ok(()))` or `Err(reason)`. Frames later is fine; after 5 s the client gives up
  (an F2 prompt is then sent without its screenshot, and gmode reports the failure to Claude).
- **Save-and-quit is the game's.** `Event::SaveAndQuit` (and `quit_requested()`) means: save the game's state, call
  `exit()`, exit the process. gmode kills a game that hasn't exited 3 s after asking. `exit()` keeps the console's
  own state (`overlay.json`: open or closed, the view, F2, the unsent input) for the next game.
- **The data dir.** `data_dir()` is `GMODE_DIR` (`.gmode/` in the workspace root): where the game should keep the
  state that survives a restart. It's None without gmode, so a shipped game keeps nothing there.
- **Hidden windows.** `hidden_requested()` is true for `GMODE_HIDDEN=1` (smoke tests that mustn't take the screen):
  open the window hidden and unfocused, with or without gmode.
- **It reconnects.** When the connection ends, the client connects again at once (and keeps trying for 2 s): `gmode
  upgrade` replaces gmode's process image while the game runs, keeping the listening socket, and the new gmode
  replays the transcript. Meanwhile `view().link` is `Connecting`. It doesn't reconnect after `exit()`, nor after
  gmode said another game took the console over (`ToGame::Replaced`).
- **The version shown is gmode's**, from `view().game.version` (gmode's `Info` message), never the adapter's
  `CARGO_PKG_VERSION`.
- **Identical behaviour.** Map the keys as the `Input` docs say; the client implements what each does (permission
  y/n, Esc interrupting or closing, the Beads view's keys, F2/F5, Shift+F5 as `Input::upgrade` rather than
  `restart`, scrolling). Text width comes from the engine:
  `transcript_page`, `beads_detail_page`, `View::footer` and the `text` helpers take a `measure` closure. Colours are
  in `style`, `LineKind::color`, `footer::Tone::color` and `beads`.
- **The prompt file.** Ship a `gmode-prompt.md` next to the adapter's Cargo.toml (and in its package `include`):
  gmode finds it through `cargo metadata` in the crates the game depends on, adds it to Claude's system prompt, and
  takes the crate depending on it as the game. Say which engine, how the game's state survives a restart in that
  engine, and which calls Claude must leave alone.
