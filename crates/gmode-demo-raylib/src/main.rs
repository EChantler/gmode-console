//! gmode's raylib demo: Rock Dodge, a small game on gmode-raylib. Run `gmode -p gmode-demo-raylib` in the
//! workspace; `cargo run -p gmode-demo-raylib` runs the game alone, without the console and without saved state.

mod game;

use game::{Game, HEIGHT, WIDTH};
use gmode_raylib::Console;
use raylib::prelude::*;

fn main() {
    // before the window opens: GMODE_HIDDEN=1 keeps it hidden and unfocused
    let mut console = Console::from_env();
    // under gmode the state survives restarts in its data dir (state.json, beside the Bevy demo's state.ron)
    let state_path = console.data_dir().map(|d| d.join("state.json"));
    let mut game = state_path.as_deref().map_or_else(Game::default, Game::load);

    let (mut rl, thread) = raylib::init()
        .size(WIDTH, HEIGHT)
        // the crate's name, so a game copied from this sample (`gmode new`) shows its own
        .title(env!("CARGO_PKG_NAME"))
        .log_level(TraceLogLevel::LOG_WARNING)
        .build();
    rl.set_target_fps(60);
    rl.set_exit_key(None); // Esc belongs to the console

    println!("game started");
    loop {
        let quit = rl.window_should_close();
        // gmode asks for a restart: save, then leave
        let console_has_keys = console.update(&mut rl);
        if quit || console.quit_requested() {
            if let Some(path) = &state_path {
                game.save(path);
            }
            console.exit();
            println!(
                "{}",
                if quit {
                    "window closed; state saved"
                } else {
                    "saved for a restart"
                }
            );
            return;
        }
        // the game is paused while the console is open
        if !console_has_keys {
            let dt = rl.get_frame_time().min(0.1);
            let steer = (rl.is_key_down(KeyboardKey::KEY_RIGHT)
                || rl.is_key_down(KeyboardKey::KEY_D)) as i32
                - (rl.is_key_down(KeyboardKey::KEY_LEFT) || rl.is_key_down(KeyboardKey::KEY_A))
                    as i32;
            game.update(dt, steer as f32, rl.is_key_pressed(KeyboardKey::KEY_SPACE));
        }
        let mut d = rl.begin_drawing(&thread);
        game.draw(&mut d);
        console.draw(&mut d, &thread); // last: screenshots show the game without the console
    }
}
