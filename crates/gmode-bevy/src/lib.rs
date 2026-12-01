//! The gmode console for Bevy games: a panel over the game where you prompt Claude Code, which edits the game while
//! it runs under `gmode`, and the state that survives the rebuilds and restarts that follow. This crate is the Bevy
//! half (keys in, `bevy_ui` out, reflection for the state); the console itself is [`gmode_client`].
//!
//! A game adds the plugin, names what must survive a restart, and keeps the spawns that would duplicate restored
//! entities to a fresh start:
//!
//! ```no_run
//! use bevy::prelude::*;
//! use gmode_bevy::{PersistApp, GmodePlugin, fresh_start};
//!
//! #[derive(Component, Reflect, Default)]
//! #[reflect(Component)]
//! struct Player {
//!     position: Vec2,
//! }
//!
//! #[derive(Resource, Reflect, Default)]
//! #[reflect(Resource)]
//! struct Score(u32);
//!
//! fn main() {
//!     App::new()
//!         .add_plugins(DefaultPlugins)
//!         .add_plugins(GmodePlugin)
//!         .init_resource::<Score>()
//!         .persist_resource::<Score>()
//!         .persist_component::<Player>()
//!         .add_systems(Startup, spawn_player.run_if(fresh_start))
//!         .run();
//! }
//!
//! fn spawn_player(mut commands: Commands) {
//!     commands.spawn(Player::default());
//! }
//! ```
//!
//! Under gmode, the plugin:
//!
//! - **draws the console** with `bevy_ui` over everything else, and **takes the keyboard** while it's open (and on
//!   the frame its key opens it): it runs in `PreUpdate` after Bevy's input systems, then empties
//!   `ButtonInput<KeyCode>`, `ButtonInput<Key>` and the [`KeyboardInput`](bevy::input::keyboard::KeyboardInput)
//!   messages (and the mouse wheel and buttons), so the game's `Update` systems see no keys. While it's open the game
//!   is paused (`Time<Virtual>`); [`console_open`] is a run condition for games that want more;
//! - **keeps the game's state across restarts**: when gmode asks the game to save and quit (and on any other exit:
//!   the window closed, an `AppExit` of the game's) it saves the persisted resources, and the persisted components of
//!   the entities that have any, as a Bevy scene in `.gmode/state.ron` ([`STATE_FILE`]); at the next start it
//!   restores them in `PreStartup`, before the game's `Startup` systems, and [`fresh_start`] turns false. Restored
//!   entities get only their persisted components, so a game attaches visuals from them (an `Added<Player>` system).
//!   A saved state that no longer fits the game's types is left aside with a line in the console: the game starts
//!   fresh;
//! - **answers `gmode screenshot`** (and F2) with a PNG of the game without the console;
//! - **runs continuously** (`WinitSettings::continuous()`), so gmode's messages are handled while the window isn't
//!   focused: you're in another app while Claude works.
//!
//! Without gmode (`cargo run`, a shipped game) it does nothing at all: no UI, no keys taken, no threads or sockets,
//! no files; [`fresh_start`] is always true.
//!
//! `GMODE_HIDDEN=1` (with or without gmode) opens every window hidden and unfocused, runs continuously, and renders
//! the cameras that would draw to the primary window into an image of its size instead ([`Offscreen`]), since a
//! hidden window shows nothing: screenshots then come from that image. It's for tests and for Claude.

pub use bevy;
pub use gmode_client as client;

mod capture;
mod draw;
mod hidden;
mod input;
mod persist;

pub use hidden::Offscreen;
pub use persist::{PersistApp, Restored, STATE_FILE};

use bevy::app::OnAppExitSystems;
use bevy::input::InputSystems;
use bevy::prelude::*;
use bevy::ui::UiSystems;
use bevy::winit::WinitSettings;
use gmode_client::Client;
use std::path::{Path, PathBuf};

/// The gmode console and state keeping, for a game built with `DefaultPlugins`. Add it after `DefaultPlugins`.
///
/// It connects when gmode launched the game (`GMODE_ADDR` set); otherwise it adds nothing but an inert
/// [`Console`]. A [`Console`] resource inserted before the plugin is used instead of one from the environment (tests,
/// previews).
#[derive(Debug, Default, Clone, Copy)]
pub struct GmodePlugin;

impl Plugin for GmodePlugin {
    fn build(&self, app: &mut App) {
        if gmode_client::hidden_requested() {
            hidden::setup(app);
        }
        let console = app
            .world_mut()
            .remove_resource::<Console>()
            .unwrap_or_else(Console::from_env);
        let active = console.is_active();
        app.insert_resource(console)
            .init_resource::<persist::Persisted>();
        if !active {
            return;
        }
        app.init_resource::<input::Keys>()
            .init_resource::<capture::Captures>()
            .add_systems(PreStartup, persist::restore_state)
            .add_systems(Startup, draw::spawn_canvas)
            .add_systems(
                PreUpdate,
                (input::console_input, capture::run_captures)
                    .chain()
                    .after(InputSystems)
                    .before(UiSystems::Focus),
            )
            .add_systems(PostUpdate, draw::draw_console.before(UiSystems::Prepare))
            .add_systems(Last, persist::save_on_exit.in_set(OnAppExitSystems));
    }

    fn finish(&self, app: &mut App) {
        // After every plugin and the game's own `insert_resource`s: under gmode the console must keep up with gmode
        // while the game is in the background, and a hidden window is never focused.
        let active = app.world().resource::<Console>().is_active();
        if (active || gmode_client::hidden_requested())
            && app.world().contains_resource::<WinitSettings>()
        {
            app.insert_resource(WinitSettings::continuous());
        }
    }
}

/// The console: the game's [`Client`] of gmode. Inert (and never drawn) when the game runs without gmode.
#[derive(Resource)]
pub struct Console {
    client: Client,
}

impl Console {
    /// A console over `client`. Insert it before adding [`GmodePlugin`] to use it instead of
    /// [`Console::from_env`].
    pub fn new(client: Client) -> Console {
        Console { client }
    }

    /// Connects to gmode when it launched the game, else an inert console.
    pub fn from_env() -> Console {
        Console::new(Client::from_env())
    }

    pub fn client(&self) -> &Client {
        &self.client
    }

    pub fn client_mut(&mut self) -> &mut Client {
        &mut self.client
    }

    /// Whether the game runs under gmode.
    pub fn is_active(&self) -> bool {
        self.client.is_active()
    }

    /// Whether the console is open (and has the keyboard, and the game is paused).
    pub fn is_open(&self) -> bool {
        self.client.is_active() && self.client.view().open
    }

    /// Where gmode keeps the game's files (`.gmode/` in the workspace root). None without gmode.
    pub fn data_dir(&self) -> Option<&Path> {
        self.client.data_dir()
    }

    /// Where the game's state is saved between restarts ([`STATE_FILE`] in the data dir). None without gmode.
    pub fn state_path(&self) -> Option<PathBuf> {
        self.data_dir().map(|d| d.join(STATE_FILE))
    }
}

/// Run condition: no saved state was restored at startup, so `Startup` systems should spawn the game's entities. Always
/// true without gmode. Gate the spawns that a restored state would duplicate (the player, the level), not the
/// camera or the UI:
///
/// ```no_run
/// # use bevy::prelude::*;
/// # fn spawn_player() {}
/// # App::new()
/// .add_systems(Startup, spawn_player.run_if(gmode_bevy::fresh_start))
/// # ;
/// ```
pub fn fresh_start(restored: Option<Res<Restored>>) -> bool {
    restored.is_none()
}

/// Run condition: the console is open. The plugin already keeps the keyboard from the game and pauses
/// `Time<Virtual>` then; this is for games that want to stop more (music, a real-time clock).
pub fn console_open(console: Option<Res<Console>>) -> bool {
    console.is_some_and(|c| c.is_open())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn without_gmode_the_console_is_inert() {
        let console = Console::new(Client::from_vars(|_| None));
        assert!(!console.is_active() && !console.is_open());
        assert!(console.data_dir().is_none() && console.state_path().is_none());
    }

    #[test]
    fn the_prompt_paragraph_names_the_engine_and_the_hooks() {
        let prompt = include_str!("../gmode-prompt.md");
        for needle in [
            "Bevy 0.20",
            "GmodePlugin",
            "persist_resource::<T>()",
            "persist_component::<T>()",
            "run_if(fresh_start)",
            "Added<T>",
            "#[reflect(default)]",
            ".gmode/state.ron",
            "gmode screenshot",
            "F5",
        ] {
            assert!(prompt.contains(needle), "{needle}");
        }
        assert!(prompt.contains(STATE_FILE));
    }
}
