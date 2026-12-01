//! Missing-model marker (#27): a camera-facing "ERROR" billboard drawn wherever a model the game
//! asked for could not be loaded (missing or unparsable `.md3` / `.mdc` / `.mds` / `.char`).
//!
//! ET:Legacy draws nothing for a model that fails to register; etgold shows the marker instead,
//! so missing server or mod content is visible rather than an empty space. It is presentation
//! only (nothing on the wire changes) and `r_showMissingModels 0` hides it.
//!
//! Every spawn path routes through [`spawn_missing_model_marker`], which shares one quad mesh and
//! one material from [`super::material::ModelMaterialCache`]. [`face_missing_model_markers_system`]
//! turns each marker about the vertical axis to face the main camera, so the text stays upright.

use bevy::asset::RenderAssetUsages;
use bevy::light::NotShadowCaster;
use bevy::prelude::*;
use bevy::render::render_resource::{Extent3d, TextureDimension, TextureFormat};

use super::coords::et_to_bevy_pos;
use super::image_quality::RenderCvarState;
use super::models::{Q3ModelAssetCtx, missing_model_placeholder};
use super::sky::SkyPortalCamera;

/// Default marker width in game units (world entities, map models).
pub const MARKER_WIDTH: f32 = 40.0;
/// Marker width for small attachments (held weapons).
pub const SMALL_MARKER_WIDTH: f32 = 16.0;
/// Width / height of the marker texture and quad.
pub const MARKER_ASPECT: f32 = MARKER_IMAGE_WIDTH as f32 / MARKER_IMAGE_HEIGHT as f32;

const MARKER_IMAGE_WIDTH: u32 = 256;
const MARKER_IMAGE_HEIGHT: u32 = 80;
/// Pixels per glyph cell.
const CELL: u32 = 7;
/// Border thickness in pixels.
const BORDER: u32 = 3;
/// 5x7 glyphs of "ERROR" (`#` = lit cell), drawn for this marker.
const GLYPH_E: [&str; 7] = [
    "#####", "#....", "#....", "####.", "#....", "#....", "#####",
];
const GLYPH_R: [&str; 7] = [
    "####.", "#...#", "#...#", "####.", "#.#..", "#..#.", "#...#",
];
const GLYPH_O: [&str; 7] = [
    ".###.", "#...#", "#...#", "#...#", "#...#", "#...#", ".###.",
];
const TEXT: [&[&str; 7]; 5] = [&GLYPH_E, &GLYPH_R, &GLYPH_R, &GLYPH_O, &GLYPH_R];

const BACKGROUND: [u8; 4] = [20, 4, 4, 215];
const FRAME: [u8; 4] = [220, 24, 24, 255];
const INK: [u8; 4] = [255, 40, 32, 255];
const SHADOW: [u8; 4] = [0, 0, 0, 255];

/// Marks an "ERROR" billboard child; [`face_missing_model_markers_system`] keeps it facing the
/// camera and applies `r_showMissingModels`.
#[derive(Component, Debug, Clone, Copy, Default)]
pub struct MissingModelMarker;

/// RGBA8 pixels of the marker texture: dark plate, red frame, red "ERROR" with a drop shadow.
#[must_use]
pub fn marker_pixels() -> Vec<u8> {
    let (w, h) = (MARKER_IMAGE_WIDTH, MARKER_IMAGE_HEIGHT);
    let mut px = vec![0u8; (w * h * 4) as usize];
    let mut put = |x: u32, y: u32, c: [u8; 4]| {
        if x < w && y < h {
            let i = ((y * w + x) * 4) as usize;
            px[i..i + 4].copy_from_slice(&c);
        }
    };
    for y in 0..h {
        for x in 0..w {
            let edge = x < BORDER || y < BORDER || x >= w - BORDER || y >= h - BORDER;
            put(x, y, if edge { FRAME } else { BACKGROUND });
        }
    }
    // 5 glyphs of 5 cells with 1-cell gaps = 29 cells wide, 7 tall, centred.
    let text_w = (TEXT.len() as u32 * 6 - 1) * CELL;
    let text_h = 7 * CELL;
    let x0 = (w - text_w) / 2;
    let y0 = (h - text_h) / 2;
    for (shadow, colour) in [(true, SHADOW), (false, INK)] {
        let offset = if shadow { 2 } else { 0 };
        for (g, glyph) in TEXT.iter().enumerate() {
            for (row, line) in glyph.iter().enumerate() {
                for (col, ch) in line.bytes().enumerate() {
                    if ch != b'#' {
                        continue;
                    }
                    let cx = x0 + (g as u32 * 6 + col as u32) * CELL + offset;
                    let cy = y0 + row as u32 * CELL + offset;
                    for dy in 0..CELL {
                        for dx in 0..CELL {
                            put(cx + dx, cy + dy, colour);
                        }
                    }
                }
            }
        }
    }
    px
}

/// The marker texture as a Bevy [`Image`] (sRGB, main-world copy dropped after upload).
#[must_use]
pub fn marker_image() -> Image {
    Image::new(
        Extent3d {
            width: MARKER_IMAGE_WIDTH,
            height: MARKER_IMAGE_HEIGHT,
            depth_or_array_layers: 1,
        },
        TextureDimension::D2,
        marker_pixels(),
        TextureFormat::Rgba8UnormSrgb,
        RenderAssetUsages::RENDER_WORLD,
    )
}

/// The shared marker quad (`MARKER_ASPECT` : 1, unit width, facing +Z) and its unlit material.
pub fn build_marker_assets(
    meshes: &mut Assets<Mesh>,
    materials: &mut Assets<StandardMaterial>,
    images: &mut Assets<Image>,
) -> (Handle<Mesh>, Handle<StandardMaterial>) {
    let mesh = meshes.add(Rectangle::new(1.0, 1.0 / MARKER_ASPECT));
    let material = materials.add(StandardMaterial {
        base_color_texture: Some(images.add(marker_image())),
        unlit: true,
        alpha_mode: AlphaMode::Blend,
        double_sided: true,
        cull_mode: None,
        fog_enabled: false,
        ..default()
    });
    (mesh, material)
}

/// Spawns an "ERROR" billboard `width` units wide under `parent`, its bottom edge at `local`'s
/// origin lifted slightly so it stands on the entity origin. Returns the marker entity.
pub fn spawn_missing_model_marker(
    commands: &mut Commands,
    ctx: &mut Q3ModelAssetCtx<'_>,
    parent: Entity,
    local: Transform,
    width: f32,
) -> Entity {
    let (mesh, material) = missing_model_placeholder(ctx);
    let width = if width.is_finite() && width > 0.0 {
        width
    } else {
        MARKER_WIDTH
    };
    let height = width / MARKER_ASPECT;
    // Lift along ET +Z so the quad's bottom edge sits just above `local`'s origin.
    let lift = et_to_bevy_pos(glam::Vec3::Z * (height * 0.5 + 2.0));
    let transform =
        Transform::from_translation(local.translation + lift).with_scale(Vec3::splat(width));
    commands
        .spawn((
            Name::new("MissingModelMarker"),
            MissingModelMarker,
            Mesh3d(mesh),
            MeshMaterial3d(material),
            transform,
            Visibility::Inherited,
            NotShadowCaster,
            ChildOf(parent),
        ))
        .id()
}

/// World yaw (about Bevy +Y) turning a +Z-facing quad at `marker` towards `camera`; `None` when
/// the camera is straight above / below it.
#[must_use]
pub fn facing_yaw(marker: Vec3, camera: Vec3) -> Option<Quat> {
    let d = camera - marker;
    let flat = Vec2::new(d.x, d.z);
    (flat.length_squared() > 1e-6).then(|| Quat::from_rotation_y(d.x.atan2(d.z)))
}

/// Turns every [`MissingModelMarker`] to face the main camera about the vertical axis and hides
/// them when `r_showMissingModels` is `0`. Runs before transform propagation, from last frame's
/// camera / parent poses (one frame of lag is invisible for a yaw-only billboard).
#[allow(clippy::type_complexity)]
pub fn face_missing_model_markers_system(
    cvars: Option<Res<RenderCvarState>>,
    cameras: Query<
        &GlobalTransform,
        (
            With<Camera3d>,
            Without<SkyPortalCamera>,
            Without<crate::render::multiview::MultiviewCamera>,
            Without<MissingModelMarker>,
        ),
    >,
    parents: Query<&GlobalTransform, Without<MissingModelMarker>>,
    mut markers: Query<
        (&mut Transform, &mut Visibility, &GlobalTransform, &ChildOf),
        With<MissingModelMarker>,
    >,
) {
    let show = cvars.is_none_or(|c| c.show_missing_models);
    let camera = cameras.iter().next().map(GlobalTransform::translation);
    for (mut transform, mut visibility, global, child_of) in &mut markers {
        visibility.set_if_neq(if show {
            Visibility::Inherited
        } else {
            Visibility::Hidden
        });
        let (Some(camera), true) = (camera, show) else {
            continue;
        };
        let Some(world) = facing_yaw(global.translation(), camera) else {
            continue;
        };
        let parent_rot = parents
            .get(child_of.parent())
            .map_or(Quat::IDENTITY, |p| p.compute_transform().rotation);
        let local = (parent_rot.inverse() * world).normalize();
        if transform.rotation.angle_between(local) > 1e-3 {
            transform.rotation = local;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn marker_texture_has_frame_plate_and_text() {
        let px = marker_pixels();
        assert_eq!(
            px.len(),
            (MARKER_IMAGE_WIDTH * MARKER_IMAGE_HEIGHT * 4) as usize
        );
        let at = |x: u32, y: u32| {
            let i = ((y * MARKER_IMAGE_WIDTH + x) * 4) as usize;
            [px[i], px[i + 1], px[i + 2], px[i + 3]]
        };
        assert_eq!(at(0, 0), FRAME);
        assert_eq!(at(BORDER + 1, BORDER + 1), BACKGROUND);
        assert!(px.as_chunks::<4>().0.contains(&INK));
    }

    #[test]
    fn facing_yaw_points_quad_normal_at_camera() {
        let rot = facing_yaw(Vec3::ZERO, Vec3::new(10.0, 5.0, 0.0)).expect("yaw");
        let normal = rot * Vec3::Z;
        assert!((normal - Vec3::X).length() < 1e-4);
        assert!(facing_yaw(Vec3::ZERO, Vec3::new(0.0, 50.0, 0.0)).is_none());
    }
}
