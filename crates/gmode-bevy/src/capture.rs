//! Screenshots for gmode (`gmode screenshot`, F2): the console is hidden for a frame, then the game is captured
//! (the primary window, or in hidden mode the [`Offscreen`] image) and saved as a PNG, and the console comes back.

use crate::Console;
use crate::draw::Canvas;
use crate::hidden::Offscreen;
use bevy::prelude::*;
use bevy::render::view::screenshot::{Screenshot, ScreenshotCaptured};
use bevy::window::PrimaryWindow;
use gmode_client::{Capture, CaptureId};
use std::path::Path;
use std::time::{Duration, Instant};

/// How long a capture may take before the console comes back anyway (the client gives up on it after 5 s too).
const GIVE_UP: Duration = Duration::from_secs(5);

/// The captures asked for and under way.
#[derive(Resource, Default)]
pub(crate) struct Captures {
    asked: Vec<Capture>,
    /// The console was hidden on an earlier frame: the next frame drawn is the game alone.
    hidden: bool,
    under_way: Vec<(CaptureId, Instant)>,
}

impl Captures {
    pub(crate) fn ask(&mut self, c: Capture) {
        self.asked.push(c);
    }
}

/// `PreUpdate`, after the console's input: hides the console, captures the game on the next frame, shows the console
/// again once every capture is saved.
pub(crate) fn run_captures(
    mut commands: Commands,
    mut captures: ResMut<Captures>,
    mut console: ResMut<Console>,
    canvas: Option<Res<Canvas>>,
    mut visibility: Query<&mut Visibility>,
    offscreen: Option<Res<Offscreen>>,
    window: Query<&Window, With<PrimaryWindow>>,
) {
    let c = &mut *captures;
    c.under_way.retain(|(_, at)| at.elapsed() < GIVE_UP);
    // one at a time: Bevy drops a second screenshot of the same target in the same frame
    if c.hidden && c.under_way.is_empty() && !c.asked.is_empty() {
        let capture = c.asked.remove(0);
        match start(
            &mut commands,
            &capture,
            offscreen.as_deref(),
            window.single().ok(),
        ) {
            Ok(()) => c.under_way.push((capture.id, Instant::now())),
            Err(e) => console.client_mut().screenshot_done(capture.id, Err(e)),
        }
    }
    let hide = !c.asked.is_empty() || !c.under_way.is_empty();
    c.hidden = hide;
    if let Some(canvas) = canvas
        && let Ok(mut v) = visibility.get_mut(canvas.root)
    {
        v.set_if_neq(if hide {
            Visibility::Hidden
        } else {
            Visibility::Inherited
        });
    }
}

/// Spawns the screenshot of the game for `capture`, saved when it comes back.
fn start(
    commands: &mut Commands,
    capture: &Capture,
    offscreen: Option<&Offscreen>,
    window: Option<&Window>,
) -> Result<(), String> {
    let (screenshot, size) = if gmode_client::hidden_requested() {
        let Some(o) = offscreen else {
            return Err(
                "no camera draws the game (hidden mode renders the window's cameras offscreen)"
                    .into(),
            );
        };
        (Screenshot::image(o.image.clone()), None)
    } else {
        let Some(w) = window else {
            return Err("the game has no window".into());
        };
        // a window's frame is in physical pixels; the PNG is in logical ones, as the game is laid out
        let size = UVec2::new(w.width().round() as u32, w.height().round() as u32);
        (Screenshot::primary_window(), Some(size))
    };
    let (id, path) = (capture.id, capture.path.clone());
    commands.spawn(screenshot).observe(
        move |captured: On<ScreenshotCaptured>,
              mut console: ResMut<Console>,
              mut captures: ResMut<Captures>| {
            let result = save_png(&captured.image, &path, size);
            if let Err(e) = &result {
                warn!("gmode: screenshot not saved: {e}");
            }
            captures.under_way.retain(|(i, _)| *i != id);
            console.client_mut().screenshot_done(id, result);
        },
    );
    Ok(())
}

/// Saves `image` as an RGB PNG at `path`, scaled down to `fit` when it's bigger (a Retina window's frame).
fn save_png(image: &Image, path: &Path, fit: Option<UVec2>) -> Result<(), String> {
    let dynamic = image
        .clone()
        .try_into_dynamic()
        .map_err(|e| format!("the frame isn't an image: {e}"))?;
    let mut rgb = dynamic.to_rgb8();
    if let Some(size) = fit
        && size.x > 0
        && size.y > 0
        && (rgb.width() > size.x || rgb.height() > size.y)
    {
        rgb = image::imageops::resize(&rgb, size.x, size.y, image::imageops::FilterType::Triangle);
    }
    let _ = std::fs::remove_file(path);
    rgb.save_with_format(path, image::ImageFormat::Png)
        .map_err(|e| format!("couldn't write {}: {e}", path.display()))
}
