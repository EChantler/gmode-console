//! gmode's demo game: steer a glowing orb around a dark field and catch the sparks that flare up and fade. Blue
//! sparks are worth 1, rare gold ones 5 and fade sooner. It's a workspace member so that `gmode`, started in gmode's
//! own workspace, has a game to run: gmode developing gmode (see the README, "Developing gmode with gmode").
//!
//! It draws with `bevy_ui` nodes only, because it turns on no Bevy features beyond gmode-bevy's (which has no
//! sprites or meshes): building it never rebuilds Bevy. Its state is in `state.rs`; gmode-bevy keeps it across
//! restarts.

// a debug build of a whole Bevy app has more unwind info than the macOS linker's compact table holds: harmless
#![allow(linker_messages)]

mod hud;
mod orb;
mod sparks;
mod state;

use bevy::prelude::*;
use bevy::window::WindowResolution;
use gmode_bevy::GmodePlugin;

/// The playing field in logical pixels, from the window's top-left corner: the whole window.
pub const FIELD: Vec2 = Vec2::new(1024.0, 680.0);

fn main() {
    App::new()
        .add_plugins(DefaultPlugins.set(WindowPlugin {
            primary_window: Some(Window {
                // the crate's name, so a game copied from this sample (`gmode new`) shows its own
                title: env!("CARGO_PKG_NAME").into(),
                resolution: WindowResolution::new(FIELD.x as u32, FIELD.y as u32),
                resizable: false,
                ..default()
            }),
            ..default()
        }))
        .add_plugins(GmodePlugin)
        .insert_resource(ClearColor(Color::srgb(0.035, 0.03, 0.08)))
        .add_plugins((
            state::StatePlugin,
            orb::OrbPlugin,
            sparks::SparksPlugin,
            hud::HudPlugin,
        ))
        .add_systems(Startup, spawn_camera)
        .run();
}

fn spawn_camera(mut commands: Commands) {
    commands.spawn(Camera2d);
}

/// A circle of `radius` centred on `center` (field coordinates), as a UI node.
pub fn disc(center: Vec2, radius: f32) -> Node {
    Node {
        position_type: PositionType::Absolute,
        left: px(center.x - radius),
        top: px(center.y - radius),
        width: px(2.0 * radius),
        height: px(2.0 * radius),
        border_radius: BorderRadius::MAX,
        ..default()
    }
}
