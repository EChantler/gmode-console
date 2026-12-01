//! `GMODE_HIDDEN=1`: windows open hidden and unfocused, and the cameras that would draw to the primary window draw
//! into an image of its size, which screenshots capture (a hidden window's own surface shows nothing).

use bevy::camera::RenderTarget;
use bevy::prelude::*;
use bevy::render::render_resource::TextureFormat;
use bevy::ui::IsDefaultUiCamera;
use bevy::window::{PrimaryWindow, WindowRef};

/// In hidden mode (`GMODE_HIDDEN=1`), the image the cameras that would draw to the hidden primary window draw into,
/// as big as the window (in logical pixels). `gmode screenshot` captures it; tests and previews can too
/// (`Screenshot::image(offscreen.image.clone())`). Absent until a camera has been moved onto it.
#[derive(Resource, Clone, Debug)]
pub struct Offscreen {
    pub image: Handle<Image>,
}

pub(crate) fn setup(app: &mut App) {
    // the primary window exists already when the plugin comes after `DefaultPlugins`; any other is caught as it's
    // spawned, before winit creates it
    let world = app.world_mut();
    let mut windows = world.query::<&mut Window>();
    for mut w in windows.iter_mut(world) {
        hide(&mut w);
    }
    app.add_observer(|add: On<Add<Window>>, mut windows: Query<&mut Window>| {
        if let Ok(mut w) = windows.get_mut(add.entity) {
            hide(&mut w);
        }
    })
    .add_systems(First, offscreen_cameras);
}

fn hide(w: &mut Window) {
    w.visible = false;
    w.focused = false;
}

/// Moves every camera that draws to the primary window onto the [`Offscreen`] image, and makes the last of them the
/// UI's camera (the UI otherwise looks for a camera drawing to the primary window, and there's none left).
fn offscreen_cameras(
    mut commands: Commands,
    mut cameras: Query<(Entity, &Camera, &mut RenderTarget)>,
    primary: Query<(Entity, &Window), With<PrimaryWindow>>,
    ui_camera: Query<(), With<IsDefaultUiCamera>>,
    offscreen: Option<Res<Offscreen>>,
    images: Option<ResMut<Assets<Image>>>,
) {
    let Ok((primary, window)) = primary.single() else {
        return;
    };
    let draws_to_window = |t: &RenderTarget| match t {
        RenderTarget::Window(WindowRef::Primary) => true,
        RenderTarget::Window(WindowRef::Entity(e)) => *e == primary,
        _ => false,
    };
    let mut moved: Vec<(isize, Entity)> = Vec::new();
    let mut image = offscreen.map(|o| o.image.clone());
    let mut images = images;
    for (entity, camera, mut target) in &mut cameras {
        if !draws_to_window(&target) {
            continue;
        }
        let handle = match &image {
            Some(h) => h.clone(),
            None => {
                let Some(images) = images.as_mut() else {
                    return;
                };
                let (w, h) = (
                    window.resolution.width().round().max(1.0) as u32,
                    window.resolution.height().round().max(1.0) as u32,
                );
                let handle = images.add(Image::new_target_texture(
                    w,
                    h,
                    TextureFormat::Bgra8UnormSrgb,
                    None,
                ));
                commands.insert_resource(Offscreen {
                    image: handle.clone(),
                });
                image = Some(handle.clone());
                handle
            }
        };
        *target = RenderTarget::Image(handle.into());
        moved.push((camera.order, entity));
    }
    if ui_camera.is_empty()
        && let Some((_, camera)) = moved.iter().max()
    {
        commands.entity(*camera).insert(IsDefaultUiCamera);
    }
}
