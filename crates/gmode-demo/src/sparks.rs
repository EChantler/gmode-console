//! Sparks: they flare up at random, fade, and go out unless the orb catches them.

use crate::orb::ORB_RADIUS;
use crate::state::{GameClock, Orb, Score, Spark, Spawner};
use crate::{FIELD, disc};
use bevy::prelude::*;

const SPARK_RADIUS: f32 = 9.0;
const MAX_SPARKS: usize = 9;
const COMMON: Color = Color::srgb(0.45, 0.8, 1.0);
const RARE: Color = Color::srgb(1.0, 0.78, 0.25);

pub struct SparksPlugin;

impl Plugin for SparksPlugin {
    fn build(&self, app: &mut App) {
        app.add_systems(
            Update,
            (
                spawn_sparks,
                age_sparks,
                catch_sparks,
                attach_spark_visuals,
                fade_sparks,
            )
                .chain(),
        );
    }
}

fn spawn_sparks(
    mut commands: Commands,
    time: Res<Time>,
    clock: Res<GameClock>,
    mut spawner: ResMut<Spawner>,
    existing: Query<(), With<Spark>>,
) {
    spawner.next_in -= time.delta_secs();
    if spawner.next_in > 0.0 {
        return;
    }
    // faster as the game goes on
    spawner.next_in = (1.3 - clock.elapsed * 0.01).max(0.45);
    if existing.iter().count() >= MAX_SPARKS {
        return;
    }
    let margin = Vec2::splat(40.0);
    let span = FIELD - 2.0 * margin;
    let position = margin + Vec2::new(spawner.next_f32() * span.x, spawner.next_f32() * span.y);
    let rare = spawner.next_f32() < 0.2;
    commands.spawn(Spark {
        position,
        age: 0.0,
        lifetime: if rare { 3.0 } else { 5.5 },
        value: if rare { 5 } else { 1 },
    });
}

fn age_sparks(mut commands: Commands, time: Res<Time>, mut q: Query<(Entity, &mut Spark)>) {
    for (e, mut s) in &mut q {
        s.age += time.delta_secs();
        if s.age >= s.lifetime {
            commands.entity(e).despawn();
        }
    }
}

fn catch_sparks(
    mut commands: Commands,
    mut score: ResMut<Score>,
    orbs: Query<&Orb>,
    sparks: Query<(Entity, &Spark)>,
) {
    for orb in &orbs {
        for (e, s) in &sparks {
            if orb.position.distance(s.position) < ORB_RADIUS + SPARK_RADIUS {
                score.current += s.value;
                score.best = score.best.max(score.current);
                commands.entity(e).despawn();
            }
        }
    }
}

/// A spark's look, attached to any `Spark` without it (restored ones too).
fn attach_spark_visuals(mut commands: Commands, new: Query<(Entity, &Spark), Added<Spark>>) {
    for (e, s) in &new {
        let color = if s.value > 1 { RARE } else { COMMON };
        commands
            .entity(e)
            .insert((disc(s.position, SPARK_RADIUS), BackgroundColor(color)));
    }
}

fn fade_sparks(mut q: Query<(&Spark, &mut BackgroundColor)>) {
    for (s, mut bg) in &mut q {
        let left = (1.0 - s.age / s.lifetime).clamp(0.0, 1.0);
        bg.0.set_alpha(0.15 + 0.85 * left);
    }
}
