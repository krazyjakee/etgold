//! Live world presentation from cgame render events (`CG_AddCEntity`): interpolated entity sync
//! (skeletal players and corpses, items, projectiles, `.md3` / `.mdc` game models, mounted guns,
//! supply cabinets), inline brush movers / explosives / constructibles, and the first-person
//! camera.
//!
//! Players and corpses are animated skeletal `.char` characters carrying their held weapon
//! (`render::weapons`); a team-colored capsule stands in when the character cannot be loaded.
//! The local body is drawn while the cgame renders third person (`cg_thirdPerson`, death cam).

use std::collections::{HashMap, HashSet};
use std::f32::consts::FRAC_PI_2;

use bevy::prelude::*;
use etgold_cgame::{
    CGameModule, CGameRenderEvent, InterpolatedEntity, ItemType, Team as CgTeam, item_by_index,
};
use etgold_models::character_file;
use etgold_physics::{PERS_TEAM, STAT_PLAYER_CLASS};
use tracing::debug;

use super::ClientGameSession;
use super::net_loop::LiveFrame;
use crate::audio::ClearLoopingSoundsEvent;
use crate::render::models::et_scale_to_bevy;
use crate::render::weapons::{EF_NODRAW, WeaponAssetCache};
use crate::render::{
    CharacterAnimState, CharacterCache, DEFAULT_CAMERA_NEAR, FreeCamController, InlineBrushModel,
    MapVfsResource, ModelAssetCtx, SkyPortalCamera, TextureCache, et_angles_to_bevy_quat,
    et_to_bevy_pos, spawn_player_character, tag_transform_to_bevy,
};

/// `entityType_t::ET_GENERAL`.
pub const ET_GENERAL: i32 = 0;
/// `ET_PLAYER`.
pub const ET_PLAYER: i32 = 1;
/// `ET_ITEM`.
pub const ET_ITEM: i32 = 2;
/// `ET_MISSILE`.
pub const ET_MISSILE: i32 = 3;
/// `ET_MOVER`.
pub const ET_MOVER: i32 = 4;
/// `ET_EXPLOSIVE` (breakable brush / model).
pub const ET_EXPLOSIVE: i32 = 14;
/// `ET_ALARMBOX`.
pub const ET_ALARMBOX: i32 = 16;
/// `ET_TRAP`.
pub const ET_TRAP: i32 = 18;
/// `ET_GAMEMODEL`.
pub const ET_GAMEMODEL: i32 = 19;
/// `ET_FLAMEBARREL`.
pub const ET_FLAMEBARREL: i32 = 21;
/// `ET_PROP`.
pub const ET_PROP: i32 = 28;
/// `ET_CONSTRUCTIBLE`.
pub const ET_CONSTRUCTIBLE: i32 = 33;
/// `ET_CONSTRUCTIBLE_MARKER`.
pub const ET_CONSTRUCTIBLE_MARKER: i32 = 34;
/// `ET_CORPSE` (dead / revivable player body).
pub const ET_CORPSE: i32 = 41;
/// `ET_MG42_BARREL`.
pub const ET_MG42_BARREL: i32 = 44;
/// `ET_AAGUN`.
pub const ET_AAGUN: i32 = 50;
/// `ET_CABINET_H` (health supply stand).
pub const ET_CABINET_H: i32 = 51;
/// `ET_CABINET_A` (ammo supply stand).
pub const ET_CABINET_A: i32 = 52;

/// `PW_OPS_DISGUISED`.
const PW_OPS_DISGUISED: i32 = 7;
/// `PW_OPS_CLASS_1`.
const PW_OPS_CLASS_1: i32 = 8;
/// `SOLID_BMODEL`.
const SOLID_BMODEL: i32 = 0x00FF_FFFF;
/// `cgs.media.flamebarrel`.
const FLAMEBARREL_MODEL: &str = "models/furniture/barrel/barrel_a.md3";
/// Objective fallback when a dropped `IT_TEAM` item carries no `modelindex2`.
const OBJECTIVE_MODEL: &str = "models/multiplayer/secretdocs/secretdocs.md3";
/// `cabinetInfo[CT_HEALTH].modelName`.
const CABINET_HEALTH_MODEL: &str = "models/mapobjects/supplystands/stand_health.md3";
/// `cabinetInfo[CT_AMMO].modelName`.
const CABINET_AMMO_MODEL: &str = "models/mapobjects/supplystands/stand_ammo.md3";

/// Player placeholder radius (bbox is 36 units wide).
const PLAYER_RADIUS: f32 = 15.0;
/// Capsule cylinder length so the total height is 72 units (`mins.z = -24`, `maxs.z = 48`).
const PLAYER_CAPSULE_LENGTH: f32 = 72.0 - 2.0 * PLAYER_RADIUS;
/// Capsule center above the entity origin (`(48 + -24) / 2`).
const PLAYER_CENTER_HEIGHT: f32 = 12.0;

/// How `CG_AddCEntity` draws an `entityType_t`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntityVisualKind {
    /// Not drawn (triggers, indicators, speakers, beams, flame chunks, ...).
    Hidden,
    /// `CG_Player` (`ET_PLAYER`, `ET_CORPSE`).
    Character,
    /// `CG_Item`.
    Item,
    /// `CG_Missile` (`ET_MISSILE`, `ET_FLAMEBARREL`).
    Missile,
    /// `CG_General` / `CG_Mover` / `CG_Explosive` / `CG_Trap` / `CG_Prop`: game model and / or
    /// inline brush.
    Model,
    /// `CG_Constructible`: inline brushes only (`modelindex`, `modelindex2`).
    Constructible,
    /// `CG_Cabinet`: supply stand model (`true` = health).
    Cabinet(bool),
}

/// [`EntityVisualKind`] for an `entityType_t`.
#[must_use]
pub const fn entity_visual_kind(e_type: i32) -> EntityVisualKind {
    match e_type {
        ET_PLAYER | ET_CORPSE => EntityVisualKind::Character,
        ET_ITEM => EntityVisualKind::Item,
        ET_MISSILE | ET_FLAMEBARREL => EntityVisualKind::Missile,
        ET_GENERAL
        | ET_MOVER
        | ET_EXPLOSIVE
        | ET_ALARMBOX
        | ET_TRAP
        | ET_GAMEMODEL
        | ET_PROP
        | ET_CONSTRUCTIBLE_MARKER
        | ET_MG42_BARREL
        | ET_AAGUN => EntityVisualKind::Model,
        ET_CONSTRUCTIBLE => EntityVisualKind::Constructible,
        ET_CABINET_H => EntityVisualKind::Cabinet(true),
        ET_CABINET_A => EntityVisualKind::Cabinet(false),
        _ => EntityVisualKind::Hidden,
    }
}

/// `.char` for a live player (`CG_CharacterForClientinfo`), honouring a Covert Ops disguise
/// (`PW_OPS_DISGUISED`: opposite team, class from `PW_OPS_CLASS_*` bits).
#[must_use]
pub fn player_character(team: CgTeam, class: usize, powerups: i32) -> Option<String> {
    // `BG_GetCharacter`: anything but Axis uses the Allied set; spectators have no body.
    if team == CgTeam::Spectator {
        return None;
    }
    let mut axis = team == CgTeam::Axis;
    let mut class = class;
    if powerups & (1 << PW_OPS_DISGUISED) != 0 {
        axis = !axis;
        class = ((powerups >> PW_OPS_CLASS_1) & 7) as usize;
    }
    character_file(axis, class)
}

/// `.char` for an `ET_CORPSE` (`modelindex` = team, `+4` when gibbed-able; `modelindex2` =
/// class).
#[must_use]
pub fn corpse_character(modelindex: i32, modelindex2: i32) -> Option<String> {
    let team = if modelindex < 4 {
        modelindex
    } else {
        modelindex - 4
    };
    character_file(team == CgTeam::Axis as i32, modelindex2.max(0) as usize)
}

/// `WP_LANDMINE`.
const WP_LANDMINE: i32 = 26;

/// `CG_Missile` landmine visibility: spectators see none; armed enemy mines (`effect1Time 1`)
/// only once spotted (`modelindex2`) or when planted by the viewer. (The Battle Sense
/// trap-awareness skill reveal is not modelled.)
#[must_use]
pub fn landmine_visible(
    effect1_time: i32,
    mine_team: i32,
    viewer_team: i32,
    spotted: bool,
    owned_by_viewer: bool,
) -> bool {
    if viewer_team == CgTeam::Spectator as i32 {
        return false;
    }
    if effect1_time == 1 && mine_team != viewer_team {
        return spotted || owned_by_viewer;
    }
    true
}

/// Zoom / view flags from the latest `CameraUpdate`, for HUD overlays (scope, binoculars).
#[derive(Resource, Debug, Clone, Copy, PartialEq, Default)]
pub struct ZoomOverlayState {
    /// Sniper scope overlay active (`cg.zoomed`).
    pub scoped: bool,
    /// Binocular overlay active (`cg.zoomedBinoc`).
    pub binoculars: bool,
    /// Third-person or death camera (`cg.renderingThirdPerson`).
    pub third_person: bool,
    /// Mouse sensitivity multiplier (`cg.zoomSensitivity`).
    pub zoom_sensitivity: f32,
}

/// Marks first-person viewmodel (weapon / hands) entities, hidden in third person.
#[derive(Component, Debug, Clone, Copy, Default)]
pub struct FirstPersonViewModel;

/// Marks a spawned live world entity.
#[derive(Component, Debug, Clone, Copy, PartialEq, Eq)]
pub struct LiveEntity {
    /// Server entity number.
    pub entity_num: i32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum LiveVisual {
    Player(CgTeam),
    /// Skeletal character (`.char` path); falls back to the team capsule.
    Character(String),
    /// Projectile model (a small sphere when the model is missing).
    Missile(Option<String>),
    /// Vertex model.
    Model(String),
    /// Dropped weapon positioned on its stand model's `tag_stand` (`CG_Item`).
    OnStand {
        model: String,
        stand: String,
    },
}

#[derive(Default)]
struct LiveAssets {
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

/// Whether a server model path is a vertex model the bridge can load (`.md3`, or `.mdc`
/// which `Md3Model::load_from_vfs` falls back to).
#[must_use]
pub fn is_vertex_model_path(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    lower.ends_with(".md3") || lower.ends_with(".mdc")
}

/// Team capsule used when a character file cannot be loaded.
fn character_fallback_team(char_path: &str) -> CgTeam {
    if char_path.contains("/axis/") {
        CgTeam::Axis
    } else {
        CgTeam::Allies
    }
}

/// Model scale from `angles2` (`ET_GAMEMODEL`, scaled movers); `ONE` when unset.
#[must_use]
pub fn entity_model_scale(scale: glam::Vec3) -> Vec3 {
    if scale.x == 0.0 && scale.y == 0.0 && scale.z == 0.0 {
        Vec3::ONE
    } else {
        et_scale_to_bevy(scale)
    }
}

/// Static meshes of `path` as `(mesh, material, local transform)` children (empty when the
/// model is missing).
fn model_children(
    weapons: &mut WeaponAssetCache,
    ctx: &mut ModelAssetCtx<'_>,
    path: &str,
    local: Transform,
) -> Vec<(Handle<Mesh>, Handle<StandardMaterial>, Transform)> {
    weapons
        .static_parts(path, None, ctx)
        .map(|parts| {
            parts
                .iter()
                .map(|(m, mat)| (m.clone(), mat.clone(), local))
                .collect()
        })
        .unwrap_or_default()
}

#[allow(clippy::too_many_arguments)]
fn spawn_visual(
    commands: &mut Commands,
    assets: &mut LiveAssets,
    ctx: &mut ModelAssetCtx<'_>,
    cache: &mut CharacterCache,
    weapons: &mut WeaponAssetCache,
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
    let mut visual = visual;
    let fallback;
    if let LiveVisual::Character(path) = visual {
        if spawn_player_character(commands, ctx, cache, root, path, entity_num) {
            return root;
        }
        fallback = LiveVisual::Player(character_fallback_team(path));
        visual = &fallback;
    }
    let children: Vec<(Handle<Mesh>, Handle<StandardMaterial>, Transform)> = match visual {
        LiveVisual::Character(_) => Vec::new(),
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
        LiveVisual::Missile(path) => {
            let parts = path
                .as_deref()
                .map(|p| model_children(weapons, ctx, p, Transform::IDENTITY))
                .unwrap_or_default();
            if parts.is_empty() {
                let mesh = assets
                    .missile_mesh
                    .get_or_insert_with(|| ctx.meshes.add(Sphere::new(2.0)))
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
            } else {
                parts
            }
        }
        LiveVisual::Model(path) => model_children(weapons, ctx, path, Transform::IDENTITY),
        LiveVisual::OnStand { model, stand } => {
            // `CG_PositionEntityOnTag(&ent, &stand, "tag_stand")`.
            let local = ctx
                .vfs
                .and_then(|vfs| weapons.model(vfs, stand))
                .and_then(|m| m.interpolate_tag("tag_stand", 0, 0, 0.0))
                .map_or(Transform::IDENTITY, |tag| tag_transform_to_bevy(&tag));
            model_children(weapons, ctx, model, local)
        }
    };
    commands.entity(root).with_children(|parent| {
        for (mesh, material, local) in children {
            parent.spawn((Mesh3d(mesh), MeshMaterial3d(material), local));
        }
    });
    root
}

/// Third-person flag of the latest `CameraUpdate` in `render`.
#[must_use]
pub fn frame_third_person(render: &[CGameRenderEvent]) -> bool {
    render.iter().rev().find_map(|ev| match ev {
        CGameRenderEvent::CameraUpdate { third_person, .. } => Some(*third_person),
        _ => None,
    }) == Some(true)
}

/// Vertex model path for a `CS_MODELS` index.
fn cs_model(session: &ClientGameSession, index: i32) -> Option<String> {
    (index > 0)
        .then(|| session.cgame.state.models.get(&(index as usize)))
        .flatten()
        .filter(|p| is_vertex_model_path(p))
        .cloned()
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
    mut characters: ResMut<CharacterCache>,
    mut weapons: ResMut<WeaponAssetCache>,
    mut anim_states: Query<&mut CharacterAnimState>,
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

    if let Some(vfs) = &vfs {
        weapons.sync_vfs(&vfs.vfs);
    }
    let mut ctx = ModelAssetCtx {
        meshes: &mut meshes,
        materials: &mut materials,
        images: &mut images,
        textures: &mut textures,
        vfs: vfs.as_ref().map(|r| &*r.vfs),
        shaders: vfs.as_ref().map(|r| &*r.shaders),
    };
    let interpolated: HashMap<i32, &InterpolatedEntity> = session
        .cgame
        .interpolated_entities()
        .iter()
        .map(|e| (e.number, e))
        .collect();
    let ps = session.cgame.prediction.predicted_player_state();
    let third_person = frame_third_person(&frame.output.render);
    let mut seen = HashSet::new();
    let mut brush_poses: HashMap<usize, Transform> = HashMap::new();

    for ev in &frame.output.render {
        let CGameRenderEvent::EntitySync {
            entity_num,
            origin,
            angles_deg,
            inline_model,
            model_path,
            weapon,
            e_type,
        } = ev
        else {
            continue;
        };
        // The view body: the local client, or the followed player (`ps->clientNum`).
        let is_local = *entity_num == frame.local_client_num || *entity_num == ps.client_num;
        if is_local && !third_person {
            continue;
        }
        let ent = interpolated.get(entity_num).copied();
        let state = ent.map(|e| &e.state);
        let e_flags = ent.map_or(0, |e| e.e_flags);
        let translation = et_to_bevy_pos(*origin);
        let kind = entity_visual_kind(*e_type);

        // Inline brush models (`cgs.inlineDrawModel`): movers, explosives, constructibles.
        let brush_pose =
            Transform::from_translation(translation).with_rotation(model_rotation(*angles_deg));
        if let Some(index) = inline_model {
            brush_poses.insert(*index, brush_pose);
        }
        if kind == EntityVisualKind::Constructible {
            for index in state
                .into_iter()
                .flat_map(|s| [s.modelindex, s.modelindex2])
                .filter(|i| *i > 0)
            {
                brush_poses.insert(index as usize, brush_pose);
            }
            continue;
        }
        if e_flags & EF_NODRAW != 0 && kind != EntityVisualKind::Character {
            continue;
        }

        let mut scale = Vec3::ONE;
        let mut pending_translation = None;
        let (visual, rotation) = match kind {
            EntityVisualKind::Hidden | EntityVisualKind::Constructible => continue,
            EntityVisualKind::Character => {
                let (path, team) = if *e_type == ET_CORPSE {
                    let s = state.map_or((0, 0), |s| (s.modelindex, s.modelindex2));
                    let team = if s.0 % 4 == CgTeam::Axis as i32 {
                        CgTeam::Axis
                    } else {
                        CgTeam::Allies
                    };
                    (corpse_character(s.0, s.1), team)
                } else if is_local {
                    let team = match ps.persistant[PERS_TEAM] {
                        1 => CgTeam::Axis,
                        2 => CgTeam::Allies,
                        _ => continue,
                    };
                    let class = ps.stats[STAT_PLAYER_CLASS].max(0) as usize;
                    (player_character(team, class, 0), team)
                } else {
                    let player = session.cgame.state.players.get(entity_num);
                    let team = player.map_or(CgTeam::Free, |p| p.team);
                    if team == CgTeam::Spectator {
                        continue;
                    }
                    let class = player.map_or(0, |p| p.class as usize);
                    (
                        player_character(team, class, state.map_or(0, |s| s.powerups)),
                        team,
                    )
                };
                match path {
                    Some(path) => (LiveVisual::Character(path), Quat::IDENTITY),
                    None => {
                        let yaw_only = glam::Vec3::new(0.0, angles_deg.y, 0.0);
                        (LiveVisual::Player(team), model_rotation(yaw_only))
                    }
                }
            }
            EntityVisualKind::Item => {
                let Some(item) = state.and_then(|s| item_by_index(s.modelindex)) else {
                    continue;
                };
                let model2 = state.and_then(|s| cs_model(&session, s.modelindex2));
                let mut angles = *angles_deg;
                let visual = match (model2, item.item_type, ctx.vfs) {
                    (Some(path), ..) => LiveVisual::Model(path),
                    (None, ItemType::Weapon, Some(vfs)) => {
                        let assets = weapons.weapon(vfs, item.weapon as i32);
                        scale = Vec3::splat(1.5);
                        let pickup = assets.pickup_model().or(item.model()).map(str::to_owned);
                        match (pickup, assets.file.stand_model.clone()) {
                            (Some(model), Some(stand)) => LiveVisual::OnStand { model, stand },
                            (Some(model), None) => {
                                if assets.file.dropped_angles_hack {
                                    angles.z += 90.0;
                                }
                                LiveVisual::Model(model)
                            }
                            (None, _) => continue,
                        }
                    }
                    (None, ItemType::Team, _) => {
                        LiveVisual::Model(item.model().unwrap_or(OBJECTIVE_MODEL).to_owned())
                    }
                    (None, _, _) => match item.model() {
                        Some(path) => LiveVisual::Model(path.to_owned()),
                        None => continue,
                    },
                };
                (visual, model_rotation(angles))
            }
            EntityVisualKind::Missile => {
                let w = weapon.map_or_else(|| ent.map_or(0, |e| e.weapon), |w| w as i32);
                let mut translation = translation;
                if w == WP_LANDMINE
                    && let Some(e) = ent
                {
                    let viewer_team = i32::from(ps.persistant[PERS_TEAM]);
                    if !landmine_visible(
                        e.state.effect1_time,
                        e.team_num,
                        viewer_team,
                        e.state.modelindex2 != 0,
                        e.state.density - 1 == ps.client_num,
                    ) {
                        continue;
                    }
                    // Armed / buried mines sit 8 units into the ground.
                    if matches!(e.state.effect1_time, 1 | 2) {
                        translation.y -= 8.0;
                    }
                }
                let path = if *e_type == ET_FLAMEBARREL {
                    Some(FLAMEBARREL_MODEL.to_owned())
                } else {
                    ctx.vfs
                        .and_then(|vfs| weapons.weapon(vfs, w).file.missile_model.clone())
                };
                pending_translation = Some(translation);
                (LiveVisual::Missile(path), model_rotation(*angles_deg))
            }
            EntityVisualKind::Cabinet(health) => {
                let path = if health {
                    CABINET_HEALTH_MODEL
                } else {
                    CABINET_AMMO_MODEL
                };
                (
                    LiveVisual::Model(path.to_owned()),
                    model_rotation(*angles_deg),
                )
            }
            EntityVisualKind::Model => {
                let s = state;
                let modelindex2 = s.map_or(0, |s| s.modelindex2);
                let density = s.map_or(0, |s| s.density);
                // `CG_Mover` / `CG_Explosive`: `modelindex2` replaces the primary model.
                let secondary = matches!(
                    *e_type,
                    ET_MOVER | ET_ALARMBOX | ET_CONSTRUCTIBLE_MARKER | ET_EXPLOSIVE
                ) && !(*e_type != ET_EXPLOSIVE && density & 2 != 0);
                let path = secondary
                    .then(|| cs_model(&session, modelindex2))
                    .flatten()
                    .or_else(|| {
                        let bmodel =
                            inline_model.is_some() || s.is_some_and(|s| s.solid == SOLID_BMODEL);
                        (!bmodel)
                            .then(|| model_path.clone())
                            .flatten()
                            .filter(|p| is_vertex_model_path(p))
                    });
                let Some(path) = path else {
                    continue;
                };
                if let Some(s) = s
                    && (*e_type == ET_GAMEMODEL || (*e_type == ET_MOVER && density & 1 != 0))
                {
                    scale = entity_model_scale(s.angles2);
                }
                // Mounted guns track the local gunner's predicted view (`CG_General`).
                let angles = if matches!(*e_type, ET_MG42_BARREL | ET_AAGUN)
                    && s.is_some_and(|s| s.other_entity_num == frame.local_client_num)
                    && ps.viewlocked != 0
                {
                    ps.viewangles
                } else {
                    *angles_deg
                };
                (LiveVisual::Model(path), model_rotation(angles))
            }
        };
        let transform = Transform::from_translation(pending_translation.unwrap_or(translation))
            .with_rotation(rotation)
            .with_scale(scale);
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
                &mut characters,
                &mut weapons,
                &visual,
                *entity_num,
                transform,
            );
            debug!(entity_num, e_type, ?visual, "spawned live entity");
            world.spawned.insert(*entity_num, (entity, visual));
        }
        // Networked animation state for the character rig (inserted on spawn, so it is
        // available from the next frame). The local body comes from the predicted playerstate
        // (`BG_PlayerStateToEntityState`).
        if let Some((entity, LiveVisual::Character(_))) = world.spawned.get(entity_num)
            && let Ok(mut anim) = anim_states.get_mut(*entity)
        {
            if is_local && ent.is_none() {
                anim.set_entity_state(
                    ps.legs_anim,
                    ps.torso_anim,
                    ps.viewangles,
                    ps.movement_dir as f32,
                    ps.e_flags,
                    ps.weapon,
                    ps.velocity,
                );
            } else if let Some(ent) = ent {
                anim.set_entity_state(
                    ent.state.legs_anim,
                    ent.state.torso_anim,
                    *angles_deg,
                    ent.state.angles2.y,
                    ent.e_flags,
                    ent.weapon,
                    ent.velocity,
                );
            }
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

/// `PostUpdate`: drives the main 3D camera from `CGameRenderEvent::CameraUpdate` while live and
/// holds the free-cam (cursor grab is owned by `input/cursor.rs`).
#[allow(clippy::type_complexity)]
pub fn sync_live_camera_system(
    frame: Res<LiveFrame>,
    mut cameras: Query<
        (
            &mut Transform,
            &mut Projection,
            Option<&mut FreeCamController>,
        ),
        (
            With<Camera3d>,
            Without<LiveEntity>,
            Without<SkyPortalCamera>,
            Without<crate::render::multiview::MultiviewCamera>,
            Without<FirstPersonViewModel>,
        ),
    >,
    mut viewmodels: Query<&mut Visibility, With<FirstPersonViewModel>>,
    mut zoom: ResMut<ZoomOverlayState>,
    mut live_camera: Local<bool>,
) {
    if !frame.active {
        if *zoom != ZoomOverlayState::default() {
            *zoom = ZoomOverlayState::default();
        }
        if *live_camera {
            for (_, mut projection, controller) in &mut cameras {
                if let Some(mut controller) = controller {
                    controller.enabled = true;
                }
                if let Projection::Perspective(perspective) = &mut *projection {
                    perspective.near = DEFAULT_CAMERA_NEAR;
                }
            }
            *live_camera = false;
        }
        return;
    }
    *live_camera = true;

    let camera = frame.output.render.iter().rev().find_map(|ev| match ev {
        CGameRenderEvent::CameraUpdate {
            origin,
            angles_deg,
            fov_x_deg,
            fov_y_deg,
            scoped,
            binoculars,
            zoom_sensitivity,
            third_person,
            ..
        } => Some((
            *origin,
            *angles_deg,
            *fov_x_deg,
            *fov_y_deg,
            ZoomOverlayState {
                scoped: *scoped,
                binoculars: *binoculars,
                third_person: *third_person,
                zoom_sensitivity: *zoom_sensitivity,
            },
        )),
        _ => None,
    });
    if let Some((.., state)) = camera {
        if *zoom != state {
            *zoom = state;
        }
        let wanted = if state.third_person {
            Visibility::Hidden
        } else {
            Visibility::Inherited
        };
        for mut vis in &mut viewmodels {
            if *vis != wanted {
                *vis = wanted;
            }
        }
    }
    for (mut transform, mut projection, controller) in &mut cameras {
        if let Some(mut controller) = controller {
            controller.enabled = false;
        }
        let Some((origin, angles, fov_x, fov_y, _)) = camera else {
            continue;
        };
        transform.translation = et_to_bevy_pos(origin);
        transform.rotation = et_angles_to_bevy_quat(angles);
        if let Projection::Perspective(perspective) = &mut *projection {
            perspective.fov = projection_fov_y_rad(fov_x, fov_y, perspective.aspect_ratio);
            // The depth-compressed viewmodel (`render::viewmodel`) sits this close to the eye.
            perspective.near = crate::render::viewmodel::LIVE_CAMERA_NEAR;
        }
    }
}

/// Vertical projection FOV (radians): the cgame's `refdef.fov_y`, or the conversion of
/// `fov_x` at `aspect` when `fov_y` is unusable.
#[must_use]
pub fn projection_fov_y_rad(fov_x_deg: f32, fov_y_deg: f32, aspect: f32) -> f32 {
    if fov_y_deg.is_finite() && fov_y_deg > 0.0 && fov_y_deg < 180.0 {
        fov_y_deg.to_radians()
    } else {
        vertical_fov_rad(fov_x_deg, aspect)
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
    fn server_models_accept_md3_and_mdc() {
        assert!(is_vertex_model_path("models/mapobjects/tree.MD3"));
        assert!(is_vertex_model_path("models/mapobjects/flag.mdc"));
        assert!(!is_vertex_model_path("models/players/body.mds"));
        assert_eq!(
            character_fallback_team("characters/temperate/axis/medic.char"),
            CgTeam::Axis
        );
    }

    #[test]
    fn entity_types_map_to_cg_add_centity_visuals() {
        use EntityVisualKind as K;
        assert_eq!(entity_visual_kind(ET_PLAYER), K::Character);
        assert_eq!(entity_visual_kind(ET_CORPSE), K::Character);
        assert_eq!(entity_visual_kind(ET_ITEM), K::Item);
        assert_eq!(entity_visual_kind(ET_MISSILE), K::Missile);
        assert_eq!(entity_visual_kind(ET_FLAMEBARREL), K::Missile);
        assert_eq!(entity_visual_kind(ET_MG42_BARREL), K::Model);
        assert_eq!(entity_visual_kind(ET_AAGUN), K::Model);
        assert_eq!(entity_visual_kind(ET_EXPLOSIVE), K::Model);
        assert_eq!(entity_visual_kind(ET_GAMEMODEL), K::Model);
        assert_eq!(entity_visual_kind(ET_CONSTRUCTIBLE), K::Constructible);
        assert_eq!(entity_visual_kind(ET_CABINET_H), K::Cabinet(true));
        assert_eq!(entity_visual_kind(ET_CABINET_A), K::Cabinet(false));
        // ET_BEAM, ET_SPEAKER, ET_FLAMETHROWER_CHUNK, triggers.
        for hidden in [5, 7, 9, 10, 26, 46] {
            assert_eq!(entity_visual_kind(hidden), K::Hidden, "e_type {hidden}");
        }
    }

    #[test]
    fn characters_follow_team_class_disguise_and_corpse_state() {
        assert_eq!(
            player_character(CgTeam::Axis, 1, 0).as_deref(),
            Some("characters/temperate/axis/medic.char")
        );
        assert_eq!(player_character(CgTeam::Spectator, 0, 0), None);
        // Allied covert ops disguised as an Axis engineer.
        let disguise = (1 << PW_OPS_DISGUISED) | (2 << PW_OPS_CLASS_1);
        assert_eq!(
            player_character(CgTeam::Allies, 4, disguise).as_deref(),
            Some("characters/temperate/axis/engineer.char")
        );
        assert_eq!(
            corpse_character(1, 3).as_deref(),
            Some("characters/temperate/axis/fieldops.char")
        );
        assert_eq!(
            corpse_character(6, 0).as_deref(),
            Some("characters/temperate/allied/soldier.char")
        );
    }

    #[test]
    fn enemy_landmines_hidden_until_spotted() {
        // Friendly armed mine, enemy unarmed (being planted), enemy spotted.
        assert!(landmine_visible(1, 1, 1, false, false));
        assert!(landmine_visible(0, 2, 1, false, false));
        assert!(landmine_visible(1, 2, 1, true, false));
        assert!(!landmine_visible(1, 2, 1, false, false));
        assert!(!landmine_visible(1, 1, 3, true, false));
    }

    #[test]
    fn local_body_only_in_third_person_and_scaled_models() {
        let cam = |third_person| CGameRenderEvent::CameraUpdate {
            origin: glam::Vec3::ZERO,
            angles_deg: glam::Vec3::ZERO,
            fov_x_deg: 90.0,
            fov_y_deg: 73.0,
            leanf: 0.0,
            scoped: false,
            binoculars: false,
            zoom_sensitivity: 1.0,
            third_person,
        };
        assert!(frame_third_person(&[cam(false), cam(true)]));
        assert!(!frame_third_person(&[cam(true), cam(false)]));
        assert!(!frame_third_person(&[]));
        assert_eq!(entity_model_scale(glam::Vec3::ZERO), Vec3::ONE);
        assert_eq!(
            entity_model_scale(glam::Vec3::new(2.0, 3.0, 4.0)),
            Vec3::new(2.0, 4.0, 3.0)
        );
        // Brush / model poses at rest keep their world-space geometry.
        assert!(model_rotation(glam::Vec3::ZERO).angle_between(Quat::IDENTITY) < 1e-5);
    }

    #[test]
    fn projection_prefers_cgame_fov_y() {
        assert!((projection_fov_y_rad(90.0, 73.74, 16.0 / 9.0).to_degrees() - 73.74).abs() < 1e-4);
        let fallback = projection_fov_y_rad(90.0, 0.0, 4.0 / 3.0).to_degrees();
        assert!((fallback - 73.74).abs() < 0.01);
    }

    #[test]
    fn horizontal_fov_converts_to_vertical() {
        let fov_y = vertical_fov_rad(90.0, 4.0 / 3.0);
        assert!((fov_y.to_degrees() - 73.74).abs() < 0.01);
    }
}
