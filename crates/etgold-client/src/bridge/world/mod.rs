//! Live world presentation from cgame render events (`CG_AddCEntity`): interpolated entity sync
//! (skeletal players and corpses, items, projectiles, `.md3` / `.mdc` game models, mounted guns,
//! supply cabinets), inline brush movers / explosives / constructibles, and the first-person
//! camera.
//!
//! Players and corpses are animated skeletal `.char` characters carrying their held weapon
//! (`render::weapons`); a team-colored capsule stands in when the character cannot be loaded.
//! The local body is drawn while the cgame renders third person (`cg_thirdPerson`, death cam).

mod anim;
mod camera;
mod classify;
mod devtools;
mod lights_fade;
mod orientation;
mod spawn;
mod sync;
mod tags;
#[cfg(test)]
mod tests;

use std::collections::{HashMap, HashSet};

use bevy::ecs::system::SystemParam;
use bevy::prelude::*;

use crate::render::bsp_loader::LoadedMapAssets;
use crate::render::material::{ModelMaterialCache, Q3EnhancedMaterial, Q3MaterialAnimations};
use crate::render::presets::RenderSettings;
use crate::render::{InlineBrushModel, TextureCache};
use crate::ui::CvarStore;

pub use etgold_cgame::entity_const::{
    EF_SPINNING, ET_AAGUN, ET_AIRSTRIKE_PLANE, ET_ALARMBOX, ET_BEAM, ET_BEAM_2, ET_CABINET_A,
    ET_CABINET_H, ET_CONSTRUCTIBLE, ET_CONSTRUCTIBLE_MARKER, ET_CORONA, ET_CORPSE, ET_EF_SPOTLIGHT,
    ET_EXPLOSIVE, ET_FIRE_COLUMN_SMOKE, ET_FLAMEBARREL, ET_FLAMETHROWER_CHUNK, ET_GAMEMODEL,
    ET_GENERAL, ET_ITEM, ET_MG42_BARREL, ET_MISSILE, ET_MOVER, ET_PLAYER, ET_PROP, ET_SMOKER,
    ET_TRAP, STATE_UNDERCONSTRUCTION,
};

pub use anim::{
    FrameAnim, MdsModelInstance, ModelFrameLerp, VertexModelInstance, trap_flagpole_anim,
};
pub use camera::{
    DynamicMotionHistoryState, projection_fov_y_rad, sync_dynamic_motion_vectors_system,
    sync_live_camera_system,
};
pub use classify::{
    BATTLE_SENSE_MINE_REVEAL_DIST, BATTLE_SENSE_MINE_REVEAL_LEVEL, CABINET_INFINITE_STOCK,
    CONSTRUCTION_SHADER, EntityRenderModel, EntityVisualKind, ItemPresentation, LandmineLook,
    LandmineViewer, MAX_CABINET_TAGS, auto_angles_slow, cabinet_assets, cabinet_stock_count,
    constructible_stages, corpse_character, dropped_item_custom_shader, entity_model_scale,
    entity_type_name, entity_visual_kind, frame_screen_fade, frame_third_person,
    held_weapon_skin_team, is_mds_model_path, is_renderable_model_path, is_tag_file_path,
    is_vertex_model_path, landmine_look, mine_flag_slot, missile_team_skin, player_character,
    playerstate_powerup_bits, resolve_entity_render_model, resolve_item_presentation,
    resolve_stand_tag, stand_tag_name, uniform_team,
};
pub use devtools::{
    build_inspected_entities, draw_entity_bboxes_system, populate_devtools_inspector_system,
    unpack_entity_bbox,
};
pub use lights_fade::{FrameLight, collect_frame_lights, dynamite_light};
pub use orientation::{
    MountedFlashSpec, RifleGrenadeDirState, is_mortar_weapon, is_riflenade_weapon, mine_flag_axis,
    mine_flag_rotation, missile_axis_from_forward, missile_model_rotation, model_rotation,
    mounted_barrel_render_angles, mounted_flash_spec, vertical_fov_rad,
};
pub use sync::sync_live_entities_system;

use orientation::MountedFlashState;
use spawn::{LiveAssets, LiveVisual};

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

/// Marks the pooled point light of a scripted `CS_DLIGHTS` light style.
#[derive(Component, Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScriptedDlight {
    /// Server entity number carrying the light.
    pub entity_num: i32,
}

/// Marks the full-screen `CS_SCREENFADE` overlay (`CG_DrawFlashFade`).
#[derive(Component, Debug, Clone, Copy, Default)]
pub struct ScreenFadeOverlay;

/// Reusable per-frame scratch buffers for [`sync_live_entities_system`].
#[derive(Default)]
pub struct LiveSyncScratch {
    pub(super) interpolated: HashMap<i32, usize>,
    pub(super) seen: HashSet<i32>,
    /// `(inline model index, entity number, pose)` of every brush drawn this frame.
    pub(super) brush_poses: Vec<(usize, i32, Transform)>,
    /// Pose of the BSP-placed (pre-spawned) [`InlineBrushModel`] parts by model index.
    pub(super) placed_brush_poses: HashMap<usize, Transform>,
    /// `EntitySync` index by entity number.
    pub(super) syncs: HashMap<i32, usize>,
    /// Resolved `CS_TAGCONNECTS` poses (`None`: hidden, like `CG_AddEntityToTag` failing).
    pub(super) attached: HashMap<i32, Option<(glam::Vec3, glam::Vec3)>>,
    /// Entities with a scripted dlight this frame.
    pub(super) lit: HashSet<i32>,
    /// `(model index, entity number, pose)` of brushes drawn with [`CONSTRUCTION_SHADER`].
    pub(super) construction_brushes: Vec<(usize, i32, Transform)>,
    /// Animated vertex model frames drawn this frame (swapped into [`LiveWorld`]).
    pub(super) model_frames: HashMap<i32, (i32, i32, f32)>,
    /// `(entity number, ET origin, effect1Time)` of dynamite this frame.
    pub(super) dynamite: Vec<(i32, glam::Vec3, i32)>,
    /// Scripted (`CS_DLIGHTS`) and dynamite (`CG_DynamiteTrail`) lights this frame.
    pub(super) lights: Vec<FrameLight>,
    /// Rifle grenade entity numbers seen this frame (prunes [`LiveWorld::rifle_grenade_dirs`]).
    pub(super) seen_riflenades: HashSet<i32>,
}

/// Spawned live entities and cached render assets.
#[derive(Resource, Default)]
pub struct LiveWorld {
    spawned: HashMap<i32, (Entity, LiveVisual)>,
    /// Pooled scripted `CS_DLIGHTS` point lights by entity number.
    pub(super) dlights: HashMap<i32, Entity>,
    /// ET origin each live entity's `PvsCluster` was last computed at.
    pub(super) pvs_anchors: HashMap<i32, glam::Vec3>,
    /// Live-only inline brush instances by `(entity number, model index)`: extra entities sharing
    /// a `*N` submodel, or `*N` models without a BSP-lump placement.
    pub(super) brush_instances: HashMap<(i32, usize), Vec<Entity>>,
    /// Map (`Arc<BspMap>` address) [`Self::brush_instances`] were spawned for.
    pub(super) brush_instances_map: usize,
    /// Cached model indices with pre-spawned [`InlineBrushModel`] parts on the current map.
    pub(super) placed_brushes: HashSet<usize>,
    /// Map (`Arc<BspMap>` address) [`Self::placed_brushes`] was built for.
    pub(super) placed_brushes_map: Option<usize>,
    /// Reusable scratch key set for O(N + M) `retain` in brush sync helpers.
    pub(super) active_brush_keys: HashSet<(i32, usize)>,
    assets: LiveAssets,
    pub(super) was_active: bool,
    /// `(old_frame, frame, backlerp)` of every animated vertex model drawn last frame, for the
    /// `CS_TAGCONNECTS` children riding its tags.
    pub(super) model_frames: HashMap<i32, (i32, i32, f32)>,
    /// [`CONSTRUCTION_SHADER`] overlays of constructible blueprint stages by
    /// `(entity number, model index)` (`CG_Constructible` `modelindex2` under construction).
    pub(super) construction_brushes: HashMap<(i32, usize), Entity>,
    /// `cg.time` each dynamite entity was first drawn (`cent->trailTime`).
    pub(super) dynamite_seen: HashMap<i32, i32>,
    /// Per-entity smoothed travel direction for rifle grenades (`CG_LerpRifleGrenadeDir`).
    pub(super) rifle_grenade_dirs: HashMap<i32, RifleGrenadeDirState>,
    /// Last airborne spin angles (`cent->lastLerpAngles`) of `EF_SPINNING` weapon items.
    pub(super) item_spin_angles: HashMap<i32, Option<glam::Vec3>>,
    /// Mounted 3D `mg42muzzleflash` + `MuzzleAnchor` child nodes for `ET_MG42_BARREL`,
    /// `ET_AAGUN`, and third-person `EF_MOUNTEDTANK` gunners.
    mounted_flashes: HashMap<i32, MountedFlashState>,
}

/// Marker of a live-only inline brush submodel part spawned during brush synchronization.
#[derive(Component, Debug, Clone, Copy, PartialEq, Eq)]
pub struct LiveBrushInstance {
    /// Server entity number drawing the submodel.
    pub entity_num: i32,
    /// Inline model index (`*N`).
    pub model_index: usize,
}

/// Transforms of [`LiveBrushInstance`] parts (disjoint from every other live query).
pub(super) type LiveBrushInstanceQuery<'w, 's> = Query<
    'w,
    's,
    (&'static LiveBrushInstance, &'static mut Transform),
    (
        Without<LiveEntity>,
        Without<InlineBrushModel>,
        Without<ScriptedDlight>,
    ),
>;

/// Inline BSP brush queries bundled so [`sync_live_entities_system`] stays within Bevy's
/// 16-parameter system tuple limit while tracking newly spawned [`InlineBrushModel`]s.
#[derive(SystemParam)]
pub struct LiveBrushQueries<'w, 's> {
    pub(super) placed: Query<
        'w,
        's,
        (
            &'static InlineBrushModel,
            &'static mut Transform,
            &'static mut Visibility,
        ),
        Without<LiveEntity>,
    >,
    pub(super) added: Query<'w, 's, (), (Added<InlineBrushModel>, Without<LiveEntity>)>,
    pub(super) instances: LiveBrushInstanceQuery<'w, 's>,
}

/// Bundled asset resources for [`sync_live_entities_system`].
#[derive(SystemParam)]
pub struct WorldModelAssets<'w> {
    pub(super) meshes: ResMut<'w, Assets<Mesh>>,
    pub(super) materials: ResMut<'w, Assets<StandardMaterial>>,
    pub(super) q3_materials: ResMut<'w, Assets<Q3EnhancedMaterial>>,
    pub(super) material_animations: ResMut<'w, Q3MaterialAnimations>,
    pub(super) images: ResMut<'w, Assets<Image>>,
    pub(super) textures: ResMut<'w, TextureCache>,
    pub(super) settings: Res<'w, RenderSettings>,
    pub(super) material_cache: ResMut<'w, ModelMaterialCache>,
    /// BSP for live entity PVS clusters.
    pub(super) loaded_map: Option<Res<'w, LoadedMapAssets>>,
    /// `r_dynamiclight`.
    pub(super) render_cvars: Option<Res<'w, crate::render::image_quality::RenderCvarState>>,
    /// `cg_drawAirstrikePlanes`.
    pub(super) cvars: Option<Res<'w, CvarStore>>,
}

/// Per-entity animated model instances of [`sync_live_entities_system`].
#[derive(SystemParam)]
pub struct LiveModelInstances<'w, 's> {
    pub(super) mds: Query<'w, 's, (&'static mut MdsModelInstance, &'static InheritedVisibility)>,
    pub(super) vertex: Query<
        'w,
        's,
        (
            &'static mut VertexModelInstance,
            &'static InheritedVisibility,
        ),
    >,
}
