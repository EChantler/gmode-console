//! The orb: steered with the arrow keys or WASD, drawn as a disc with a soft halo.

use crate::state::Orb;
use crate::{FIELD, disc};
use bevy::prelude::*;
use gmode_bevy::fresh_start;

const ACCEL: f32 = 1500.0;
const MAX_SPEED: f32 = 380.0;
const DRAG: f32 = 3.2;
pub const ORB_RADIUS: f32 = 15.0;
const HALO: f32 = 2.3;

pub struct OrbPlugin;

impl Plugin for OrbPlugin {
    fn build(&self, app: &mut App) {
        // a restored orb is already there
        app.add_systems(Startup, spawn_orb.run_if(fresh_start))
            .add_systems(Update, (steer, attach_orb_visuals, place_orb).chain());
    }
}

fn spawn_orb(mut commands: Commands) {
    commands.spawn(Orb::default());
}

fn steer(keys: Res<ButtonInput<KeyCode>>, time: Res<Time>, mut orbs: Query<&mut Orb>) {
    let mut dir = Vec2::ZERO;
    for (keys_for, d) in [
        ([KeyCode::ArrowLeft, KeyCode::KeyA], Vec2::NEG_X),
        ([KeyCode::ArrowRight, KeyCode::KeyD], Vec2::X),
        ([KeyCode::ArrowUp, KeyCode::KeyW], Vec2::NEG_Y),
        ([KeyCode::ArrowDown, KeyCode::KeyS], Vec2::Y),
    ] {
        if keys.any_pressed(keys_for) {
            dir += d;
        }
    }
    let dt = time.delta_secs();
    for mut orb in &mut orbs {
        orb.velocity += dir.normalize_or_zero() * ACCEL * dt;
        orb.velocity *= (1.0 - DRAG * dt).max(0.0);
        orb.velocity = orb.velocity.clamp_length_max(MAX_SPEED);
        let next = orb.position + orb.velocity * dt;
        let lo = Vec2::splat(ORB_RADIUS);
        let clamped = next.clamp(lo, FIELD - lo);
        // stop against the edges rather than sliding along them forever
        if clamped.x != next.x {
            orb.velocity.x = 0.0;
        }
        if clamped.y != next.y {
            orb.velocity.y = 0.0;
        }
        orb.position = clamped;
    }
}

/// The orb's look, attached to any `Orb` without it (a restored one too): the disc, and the halo as its child.
fn attach_orb_visuals(mut commands: Commands, new: Query<(Entity, &Orb), Added<Orb>>) {
    for (e, orb) in &new {
        let halo = commands
            .spawn((
                disc(Vec2::splat(ORB_RADIUS), ORB_RADIUS * HALO),
                BackgroundColor(Color::srgba(1.0, 0.45, 0.8, 0.16)),
            ))
            .id();
        commands
            .entity(e)
            .insert((
                disc(orb.position, ORB_RADIUS),
                BackgroundColor(Color::srgb(1.0, 0.75, 0.9)),
            ))
            .add_child(halo);
    }
}

fn place_orb(mut q: Query<(&Orb, &mut Node)>) {
    for (orb, mut node) in &mut q {
        node.left = px(orb.position.x - ORB_RADIUS);
        node.top = px(orb.position.y - ORB_RADIUS);
    }
}
