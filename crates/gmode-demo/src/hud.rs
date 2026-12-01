//! The score line, top left, and the frame rate, top right.

use crate::state::{GameClock, Score};
use bevy::prelude::*;
use bevy::text::FontSize;

pub struct HudPlugin;

impl Plugin for HudPlugin {
    fn build(&self, app: &mut App) {
        app.add_systems(Startup, spawn_hud)
            .add_systems(Update, (update_hud, update_fps));
    }
}

#[derive(Component)]
struct ScoreLine;

#[derive(Component)]
struct FpsLine;

fn spawn_hud(mut commands: Commands) {
    commands.spawn((
        Text::new(""),
        TextFont {
            font_size: FontSize::Px(24.0),
            ..default()
        },
        TextColor(Color::srgb(0.88, 0.92, 1.0)),
        Node {
            position_type: PositionType::Absolute,
            top: px(10.0),
            left: px(14.0),
            ..default()
        },
        ScoreLine,
    ));
    commands.spawn((
        Text::new(""),
        TextFont {
            font_size: FontSize::Px(18.0),
            ..default()
        },
        TextColor(Color::srgb(0.6, 0.65, 0.8)),
        Node {
            position_type: PositionType::Absolute,
            top: px(10.0),
            right: px(14.0),
            ..default()
        },
        FpsLine,
    ));
}

fn update_hud(score: Res<Score>, clock: Res<GameClock>, mut q: Query<&mut Text, With<ScoreLine>>) {
    for mut t in &mut q {
        t.0 = format!(
            "Sparks {}   Best {}   Time {:.0}s",
            score.current, score.best, clock.elapsed
        );
    }
}

/// How long frames are counted before the frame rate is shown again: long enough that it holds still.
const FPS_WINDOW: f32 = 1.0;

/// Frames over real time, so it carries on while the console pauses the game.
fn update_fps(
    time: Res<Time<Real>>,
    mut window: Local<(u32, f32)>,
    mut q: Query<&mut Text, With<FpsLine>>,
) {
    let (frames, seconds) = &mut *window;
    *frames += 1;
    *seconds += time.delta_secs();
    if *seconds < FPS_WINDOW {
        return;
    }
    for mut t in &mut q {
        t.0 = format!("{:.0} FPS", *frames as f32 / *seconds);
    }
    *window = (0, 0.0);
}
