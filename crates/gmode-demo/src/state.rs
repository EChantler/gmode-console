//! The gameplay state that matters across a restart: plain `Reflect` data, which gmode-bevy saves when gmode
//! restarts the game and restores before `Startup`. The visuals live in the other modules and are attached to these.

use bevy::prelude::*;
use gmode_bevy::PersistApp;

/// The orb: where it is (field coordinates, y down) and how fast it moves. Spawned once.
#[derive(Component, Reflect, Clone, Debug)]
#[reflect(Component)]
pub struct Orb {
    pub position: Vec2,
    pub velocity: Vec2,
}

impl Default for Orb {
    fn default() -> Self {
        Self {
            position: crate::FIELD / 2.0,
            velocity: Vec2::ZERO,
        }
    }
}

/// A spark to catch. It ages, fades and goes out after `lifetime` seconds.
#[derive(Component, Reflect, Clone, Debug)]
#[reflect(Component)]
pub struct Spark {
    pub position: Vec2,
    /// Seconds since it flared up.
    pub age: f32,
    /// Seconds until it goes out uncaught.
    pub lifetime: f32,
    /// Points for catching it.
    pub value: u32,
}

/// The score and the best one.
#[derive(Resource, Reflect, Clone, Debug, Default)]
#[reflect(Resource)]
pub struct Score {
    pub current: u32,
    pub best: u32,
}

/// Seconds of play (game time: it stops while the console is open).
#[derive(Resource, Reflect, Clone, Debug, Default)]
#[reflect(Resource)]
pub struct GameClock {
    pub elapsed: f32,
}

/// When the next spark flares up, and the random sequence (kept, so a restored game goes on with the same one).
#[derive(Resource, Reflect, Clone, Debug)]
#[reflect(Resource)]
pub struct Spawner {
    pub next_in: f32,
    pub rng_state: u64,
}

impl Default for Spawner {
    fn default() -> Self {
        Self {
            next_in: 0.8,
            rng_state: 0x2545_F491_4F6C_DD1D,
        }
    }
}

impl Spawner {
    /// xorshift64*: a float in [0, 1).
    pub fn next_f32(&mut self) -> f32 {
        let mut x = self.rng_state;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.rng_state = x;
        (x.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 40) as f32 / (1u64 << 24) as f32
    }
}

pub struct StatePlugin;

impl Plugin for StatePlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<Score>()
            .init_resource::<GameClock>()
            .init_resource::<Spawner>()
            // what survives gmode's restarts
            .persist_component::<Orb>()
            .persist_component::<Spark>()
            .persist_resource::<Score>()
            .persist_resource::<GameClock>()
            .persist_resource::<Spawner>()
            .add_systems(Update, tick_clock);
    }
}

fn tick_clock(time: Res<Time>, mut clock: ResMut<GameClock>) {
    clock.elapsed += time.delta_secs();
}
