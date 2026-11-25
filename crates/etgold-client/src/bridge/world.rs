//! Live world presentation from cgame render events: interpolated entity sync (players,
//! projectiles, `.md3` game models), inline brush movers, and the first-person camera.
//!
//! Players are drawn as team-colored capsules until skeletal `.char` / `.mdm` characters are
//! driven by the animation scripts.

use std::collections::{HashMap, HashSet};
use std::f32::consts::FRAC_PI_2;
use std::sync::Arc;

use bevy::prelude::*;
use bevy::window::{CursorGrabMode, CursorOptions, PrimaryWindow};
use etgold_cgame::{CGameRenderEvent, Team as CgTeam};
use etgold_models::Md3Model;
use etgold_vfs::Vfs;
use tracing::debug;

use super::ClientGameSession;
use super::net_loop::LiveFrame;
use crate::audio::ClearLoopingSoundsEvent;
use crate::input::InputState;
use crate::render::{
    FreeCamController, InlineBrushModel, MapVfsResource, TextureCache, et_angles_to_bevy_quat,
    et_to_bevy_pos, evaluated_mesh_to_bevy_mesh,
};

/// `entityType_t::ET_GENERAL`.
pub const ET_GENERAL: i32 = 0;
/// `ET_PLAYER`.
pub const ET_PLAYER: i32 = 1;
/// `ET_MISSILE`.
pub const ET_MISSILE: i32 = 3;
/// `ET_MOVER`.
pub const ET_MOVER: i32 = 4;
/// `ET_GAMEMODEL`.
pub const ET_GAMEMODEL: i32 = 19;

/// Player placeholder radius (bbox is 36 units wide).
const PLAYER_RADIUS: f32 = 15.0;
/// Capsule cylinder length so the total height is 72 units (`mins.z = -24`, `maxs.z = 48`).
const PLAYER_CAPSULE_LENGTH: f32 = 72.0 - 2.0 * PLAYER_RADIUS;
/// Capsule center above the entity origin (`(48 + -24) / 2`).
const PLAYER_CENTER_HEIGHT: f32 = 12.0;

/// Marks a spawned live world entity.
#[derive(Component, Debug, Clone, Copy, PartialEq, Eq)]
pub struct LiveEntity {
    /// Server entity number.
    pub entity_num: i32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum LiveVisual {
    Player(CgTeam),
    Missile,
    Model(String),
}

type ModelParts = Arc<Vec<(Handle<Mesh>, Handle<StandardMaterial>)>>;

#[derive(Default)]
struct LiveAssets {
    models: HashMap<String, Option<ModelParts>>,
    player_mesh: Option<Handle<Mesh>>,
    missile_mesh: Option<Handle<Mesh>>,
    missile_material: Option<Handle<StandardMaterial>>,
    team_materials: HashMap<CgTeam, Handle<StandardMaterial>>,
}

/// Spawned live entities and cached render assets.
#[derive(Resource, Default)]
pub struct LiveWorld {
    spawned: HashMap<i32, (Entity, LiveVisual)>,
    assets: LiveAssets,
    was_active: bool,
}

struct AssetCtx<'a> {
    meshes: &'a mut Assets<Mesh>,
    materials: &'a mut Assets<StandardMaterial>,
    images: &'a mut Assets<Image>,
    textures: &'a mut TextureCache,
    vfs: Option<&'a Vfs>,
}

/// Bevy rotation for a model whose local ET forward (`+X`) should face `angles_deg`.
#[must_use]
pub fn model_rotation(angles_deg: glam::Vec3) -> Quat {
    // `et_angles_to_bevy_quat` faces `-Z`; model space keeps ET forward on Bevy `+X`.
    et_angles_to_bevy_quat(angles_deg) * Quat::from_rotation_y(FRAC_PI_2)
}

/// Vertical FOV (radians) for a horizontal FOV (degrees) at `aspect` (width / height).
#[must_use]
pub fn vertical_fov_rad(fov_x_deg: f32, aspect: f32) -> f32 {
    let half_x = (fov_x_deg.clamp(1.0, 179.0) * 0.5).to_radians();
    2.0 * (half_x.tan() / aspect.max(0.01)).atan()
}

fn team_color(team: CgTeam) -> Color {
    match team {
        CgTeam::Axis => Color::srgb(0.70, 0.16, 0.12),
        CgTeam::Allies => Color::srgb(0.18, 0.34, 0.72),
        CgTeam::Spectator | CgTeam::Free => Color::srgb(0.5, 0.5, 0.5),
    }
}

fn load_md3_parts(path: &str, ctx: &mut AssetCtx<'_>) -> Option<ModelParts> {
    let vfs = ctx.vfs?;
    let model = Md3Model::load_from_vfs(vfs, path)
        .map_err(|err| debug!(path, %err, "failed to load live entity model"))
        .ok()?;
    let mut parts = Vec::new();
    for idx in 0..model.surfaces.len() {
        let Ok(eval) = model.evaluate_surface(idx, 0, 0, 0.0) else {
            continue;
        };
        let mesh = ctx.meshes.add(evaluated_mesh_to_bevy_mesh(&eval));
        let base_color_texture = model
            .resolve_shader(idx, None)
            .map(|shader| ctx.textures.load_diffuse(vfs, ctx.images, shader, false).0);
        let material = ctx.materials.add(StandardMaterial {
            base_color_texture,
            alpha_mode: AlphaMode::Mask(0.5),
            cull_mode: None,
            double_sided: true,
            ..default()
        });
        parts.push((mesh, material));
    }
    (!parts.is_empty()).then(|| Arc::new(parts))
}

fn spawn_visual(
    commands: &mut Commands,
    assets: &mut LiveAssets,
    ctx: &mut AssetCtx<'_>,
    visual: &LiveVisual,
    entity_num: i32,
    transform: Transform,
) -> Entity {
    let root = commands
        .spawn((
            Name::new(format!("LiveEntity_{entity_num}")),
            LiveEntity { entity_num },
            transform,
            Visibility::Inherited,
        ))
        .id();
    let children: Vec<(Handle<Mesh>, Handle<StandardMaterial>, Transform)> = match visual {
        LiveVisual::Player(team) => {
            let mesh = assets
                .player_mesh
                .get_or_insert_with(|| {
                    ctx.meshes
                        .add(Capsule3d::new(PLAYER_RADIUS, PLAYER_CAPSULE_LENGTH))
                })
                .clone();
            let material = assets
                .team_materials
                .entry(*team)
                .or_insert_with(|| {
                    ctx.materials.add(StandardMaterial {
                        base_color: team_color(*team),
                        perceptual_roughness: 0.8,
                        ..default()
                    })
                })
                .clone();
            vec![(
                mesh,
                material,
                Transform::from_xyz(0.0, PLAYER_CENTER_HEIGHT, 0.0),
            )]
        }
        LiveVisual::Missile => {
            let mesh = assets
                .missile_mesh
                .get_or_insert_with(|| ctx.meshes.add(Sphere::new(4.0)))
                .clone();
            let material = assets
                .missile_material
                .get_or_insert_with(|| {
                    ctx.materials.add(StandardMaterial {
                        base_color: Color::srgb(0.2, 0.2, 0.2),
                        emissive: LinearRgba::rgb(0.6, 0.35, 0.1),
                        ..default()
                    })
                })
                .clone();
            vec![(mesh, material, Transform::IDENTITY)]
        }
        LiveVisual::Model(path) => {
            let parts = match assets.models.get(path) {
                Some(cached) => cached.clone(),
                None => {
                    let loaded = load_md3_parts(path, ctx);
                    assets.models.insert(path.clone(), loaded.clone());
                    loaded
                }
            };
            parts
                .map(|parts| {
                    parts
                        .iter()
                        .map(|(m, mat)| (m.clone(), mat.clone(), Transform::IDENTITY))
                        .collect()
                })
                .unwrap_or_default()
        }
    };
    commands.entity(root).with_children(|parent| {
        for (mesh, material, local) in children {
            parent.spawn((Mesh3d(mesh), MeshMaterial3d(material), local));
        }
    });
    root
}

/// `PostUpdate`: spawns, moves, and despawns live entities and brush movers from
/// `CGameRenderEvent::EntitySync`.
#[allow(clippy::too_many_arguments)]
pub fn sync_live_entities_system(
    mut commands: Commands,
    frame: Res<LiveFrame>,
    session: Res<ClientGameSession>,
    vfs: Option<Res<MapVfsResource>>,
    mut world: ResMut<LiveWorld>,
    mut meshes: ResMut<Assets<Mesh>>,
    mut materials: ResMut<Assets<StandardMaterial>>,
    mut images: ResMut<Assets<Image>>,
    mut textures: ResMut<TextureCache>,
    mut transforms: Query<&mut Transform, With<LiveEntity>>,
    mut brushes: Query<(&InlineBrushModel, &mut Transform, &mut Visibility), Without<LiveEntity>>,
    mut clear_loops: MessageWriter<ClearLoopingSoundsEvent>,
) {
    let world = &mut *world;
    if !frame.active {
        if world.was_active {
            for (_, (entity, _)) in world.spawned.drain() {
                commands.entity(entity).despawn();
            }
            for (_, _, mut vis) in &mut brushes {
                *vis = Visibility::Inherited;
            }
            clear_loops.write(ClearLoopingSoundsEvent);
            world.was_active = false;
        }
        return;
    }
    world.was_active = true;

    let mut ctx = AssetCtx {
        meshes: &mut *meshes,
        materials: &mut *materials,
        images: &mut *images,
        textures: &mut *textures,
        vfs: vfs.as_ref().map(|r| &*r.vfs),
    };
    let mut seen = HashSet::new();
    let mut brush_poses: HashMap<usize, Transform> = HashMap::new();

    for ev in &frame.output.render {
        let CGameRenderEvent::EntitySync {
            entity_num,
            origin,
            angles_deg,
            inline_model,
            model_path,
            e_type,
            ..
        } = ev
        else {
            continue;
        };
        let translation = et_to_bevy_pos(*origin);
        if let Some(index) = inline_model {
            brush_poses.insert(
                *index,
                Transform::from_translation(translation)
                    .with_rotation(et_angles_to_bevy_quat(*angles_deg)),
            );
            continue;
        }
        if *entity_num == frame.local_client_num {
            continue;
        }
        let (visual, rotation) = match *e_type {
            ET_PLAYER => {
                let team = session
                    .cgame
                    .state
                    .players
                    .get(entity_num)
                    .map_or(CgTeam::Free, |p| p.team);
                if team == CgTeam::Spectator {
                    continue;
                }
                let yaw_only = glam::Vec3::new(0.0, angles_deg.y, 0.0);
                (LiveVisual::Player(team), model_rotation(yaw_only))
            }
            ET_MISSILE => (LiveVisual::Missile, model_rotation(*angles_deg)),
            ET_GENERAL | ET_MOVER | ET_GAMEMODEL => match model_path {
                Some(path) if path.to_ascii_lowercase().ends_with(".md3") => {
                    (LiveVisual::Model(path.clone()), model_rotation(*angles_deg))
                }
                _ => continue,
            },
            _ => continue,
        };
        let transform = Transform::from_translation(translation).with_rotation(rotation);
        seen.insert(*entity_num);

        let needs_spawn = match world.spawned.get(entity_num) {
            Some((entity, existing)) if *existing == visual => {
                if let Ok(mut t) = transforms.get_mut(*entity) {
                    *t = transform;
                }
                false
            }
            Some((entity, _)) => {
                commands.entity(*entity).despawn();
                true
            }
            None => true,
        };
        if needs_spawn {
            let entity = spawn_visual(
                &mut commands,
                &mut world.assets,
                &mut ctx,
                &visual,
                *entity_num,
                transform,
            );
            world.spawned.insert(*entity_num, (entity, visual));
        }
    }

    world.spawned.retain(|num, (entity, _)| {
        let keep = seen.contains(num);
        if !keep {
            commands.entity(*entity).despawn();
        }
        keep
    });

    // Brush entities only render while present in the snapshot, at their networked pose.
    for (brush, mut transform, mut vis) in &mut brushes {
        if let Some(pose) = brush_poses.get(&brush.model_index) {
            *transform = *pose;
            *vis = Visibility::Inherited;
        } else {
            *vis = Visibility::Hidden;
        }
    }
}

/// `PostUpdate`: drives the 3D camera from `CGameRenderEvent::CameraUpdate` while live, holds
/// the free-cam, and locks the cursor while gameplay input is captured.
#[allow(clippy::type_complexity)]
pub fn sync_live_camera_system(
    frame: Res<LiveFrame>,
    input: Res<InputState>,
    mut cameras: Query<
        (
            &mut Transform,
            &mut Projection,
            Option<&mut FreeCamController>,
        ),
        (With<Camera3d>, Without<LiveEntity>),
    >,
    mut cursor: Query<&mut CursorOptions, With<PrimaryWindow>>,
    mut live_camera: Local<bool>,
) {
    if !frame.active {
        if *live_camera {
            for (_, _, controller) in &mut cameras {
                if let Some(mut controller) = controller {
                    controller.enabled = true;
                }
            }
            if let Ok(mut options) = cursor.single_mut() {
                options.grab_mode = CursorGrabMode::None;
                options.visible = true;
            }
            *live_camera = false;
        }
        return;
    }
    *live_camera = true;

    if let Ok(mut options) = cursor.single_mut() {
        let capture = input.capture_gameplay_input;
        let mode = if capture {
            CursorGrabMode::Locked
        } else {
            CursorGrabMode::None
        };
        if options.grab_mode != mode {
            options.grab_mode = mode;
            options.visible = !capture;
        }
    }

    let camera = frame.output.render.iter().rev().find_map(|ev| match ev {
        CGameRenderEvent::CameraUpdate {
            origin,
            angles_deg,
            fov_x_deg,
            ..
        } => Some((*origin, *angles_deg, *fov_x_deg)),
        _ => None,
    });
    for (mut transform, mut projection, controller) in &mut cameras {
        if let Some(mut controller) = controller {
            controller.enabled = false;
        }
        let Some((origin, angles, fov_x)) = camera else {
            continue;
        };
        transform.translation = et_to_bevy_pos(origin);
        transform.rotation = et_angles_to_bevy_quat(angles);
        if let Projection::Perspective(perspective) = &mut *projection {
            perspective.fov = vertical_fov_rad(fov_x, perspective.aspect_ratio);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn model_rotation_keeps_et_forward_on_the_view_direction() {
        let forward_et = glam::Vec3::new(0.0, 1.0, 0.0); // yaw 90 faces +Y (north)
        let q = model_rotation(glam::Vec3::new(0.0, 90.0, 0.0));
        let model_forward = q * Vec3::X;
        let expected = et_to_bevy_pos(forward_et);
        assert!((model_forward - expected).length() < 1e-5);
    }

    #[test]
    fn horizontal_fov_converts_to_vertical() {
        let fov_y = vertical_fov_rad(90.0, 4.0 / 3.0);
        assert!((fov_y.to_degrees() - 73.74).abs() < 0.01);
    }
}
