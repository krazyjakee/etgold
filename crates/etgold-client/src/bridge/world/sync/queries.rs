//! Bevy query/resource bundles and per-frame scratch/view types for [`super::sync_live_entities_system`].

use std::collections::{HashMap, HashSet};

use bevy::ecs::system::SystemParam;
use bevy::prelude::*;
use etgold_bsp::BspMap;
use etgold_cgame::InterpolatedEntity;
use etgold_net::{EntityState, PlayerState};
use etgold_vfs::Vfs;

use super::super::anim::{FrameAnim, MdsModelInstance, VertexModelInstance};
use super::super::assets::LiveVisual;
use super::super::lights::FrameLight;
use super::super::missiles::LandmineViewer;
use super::super::mounted::TankBitsFrame;
use super::super::{EntityIndexMap, EntitySeenSet, LiveEntity};
use super::pool::CharacterRigPool;
use crate::bridge::ClientGameSession;
use crate::render::CharacterAnimState;
use crate::render::bsp_loader::LoadedMapAssets;
use crate::render::characters::CharacterRig;
use crate::render::material::ModelMaterialCache;
use crate::render::model_fade::ModelFade;
use crate::render::models::Q3ModelAssetParams;
use crate::ui::CvarStore;
use crate::vfx::arty_flight::ArtyFlights;

/// Reusable per-frame scratch buffers for [`super::sync_live_entities_system`].
#[derive(Default)]
pub struct LiveSyncScratch {
    pub(super) interpolated: EntityIndexMap,
    pub(super) seen: EntitySeenSet,
    /// `(inline model index, entity number, pose)` of every brush drawn this frame.
    pub(super) brush_poses: Vec<(usize, i32, Transform)>,
    /// Pose of the BSP-placed (pre-spawned) `InlineBrushModel` parts by model index.
    pub(super) placed_brush_poses: HashMap<usize, Transform>,
    /// `EntitySync` index by entity number.
    pub(super) syncs: EntityIndexMap,
    /// Resolved `CS_TAGCONNECTS` poses (`None`: hidden, like `CG_AddEntityToTag` failing).
    pub(super) attached: HashMap<i32, Option<(glam::Vec3, glam::Vec3)>>,
    /// Entities with a scripted dlight this frame.
    pub(super) lit: HashSet<i32>,
    /// `(model index, entity number, pose)` of brushes drawn with `CONSTRUCTION_SHADER`.
    pub(super) construction_brushes: Vec<(usize, i32, Transform)>,
    /// Animated vertex model frames drawn this frame (swapped into `LiveWorld`).
    pub(super) model_frames: HashMap<i32, (i32, i32, f32)>,
    /// `(entity number, ET origin, effect1Time)` of dynamite this frame.
    pub(super) dynamite: Vec<(i32, glam::Vec3, i32)>,
    /// Scripted (`CS_DLIGHTS`) and dynamite (`CG_DynamiteTrail`) lights this frame.
    pub(super) lights: Vec<FrameLight>,
    /// Rifle grenade entity numbers seen this frame (prunes `LiveWorld::rifle_grenade_dirs`).
    pub(super) seen_riflenades: HashSet<i32>,
    /// Tank-top MG nests resolved this frame.
    pub(super) tank_bits: Vec<TankBitsFrame>,
    /// Scratch buffer of entity numbers absent from this frame's snapshot.
    pub(super) missing_entities: Vec<i32>,
    /// Scratch buffer of grace-expired / retired character rigs processed at end of frame.
    pub(super) expired_rigs: Vec<(Entity, LiveVisual)>,
    /// PVS grace hidden rigs and bounded per-`.char` character rig reuse pool.
    pub(super) rig_pool: CharacterRigPool,
}

/// Character rig and visibility queries bundled so [`super::sync_live_entities_system`] stays
/// within Bevy's 16-parameter system tuple limit while managing PVS grace hiding and rig pooling.
#[derive(SystemParam)]
pub struct LiveCharacterRigQueries<'w, 's> {
    pub(super) anim_states: Query<'w, 's, &'static mut CharacterAnimState>,
    pub(super) rigs: Query<'w, 's, &'static mut CharacterRig>,
    pub(super) visibilities: Query<'w, 's, &'static mut Visibility, With<LiveEntity>>,
    pub(super) time: Option<Res<'w, Time>>,
}

/// Bundled asset resources for [`super::sync_live_entities_system`].
#[derive(SystemParam)]
pub struct WorldModelAssets<'w> {
    pub(super) assets: Q3ModelAssetParams<'w>,
    pub(super) material_cache: ResMut<'w, ModelMaterialCache>,
    /// BSP for live entity PVS clusters.
    pub(super) loaded_map: Option<Res<'w, LoadedMapAssets>>,
    /// `r_dynamiclight` / `r_modelOverrides`.
    pub(super) render_cvars: Option<Res<'w, crate::render::image_quality::RenderCvarState>>,
    /// `cg_drawAirstrikePlanes` / `cg_muzzleFlash`.
    pub(super) cvars: Option<Res<'w, CvarStore>>,
}

/// Per-entity animated model instances and fade components of [`super::sync_live_entities_system`].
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
    pub(super) fades: Query<'w, 's, &'static mut ModelFade, With<LiveEntity>>,
}

/// Per-frame read-only inputs shared by the per-type visual resolvers.
pub(in crate::bridge::world) struct FrameView<'a> {
    pub(in crate::bridge::world) session: &'a ClientGameSession,
    /// The predicted local / followed playerstate (`cg.predictedPlayerState`).
    pub(in crate::bridge::world) ps: &'a PlayerState,
    pub(in crate::bridge::world) cg_time_ms: i32,
    pub(in crate::bridge::world) legacy: bool,
    pub(in crate::bridge::world) vfs: Option<&'a Vfs>,
    pub(in crate::bridge::world) bsp: Option<&'a BspMap>,
    pub(in crate::bridge::world) arty: Option<&'a ArtyFlights>,
    pub(in crate::bridge::world) mine_viewer: LandmineViewer,
    /// `cg_drawAirstrikePlanes`.
    pub(in crate::bridge::world) draw_airstrike_planes: bool,
    /// `cg_muzzleFlash` (`0` off, `1` 1P+3P, `2` 3P only).
    pub(in crate::bridge::world) muzzle_flash: i32,
    /// `cg.renderingThirdPerson`.
    pub(in crate::bridge::world) third_person: bool,
}

/// One `EntitySync` being reconciled.
pub(in crate::bridge::world) struct SyncedEntity<'a> {
    pub(in crate::bridge::world) num: i32,
    pub(in crate::bridge::world) e_type: i32,
    /// ET render origin (tag-attached rider pose, or a gunner clamped behind their gun).
    pub(in crate::bridge::world) origin: glam::Vec3,
    pub(in crate::bridge::world) angles_deg: glam::Vec3,
    /// Bevy position of `origin`.
    pub(in crate::bridge::world) translation: Vec3,
    pub(in crate::bridge::world) ent: Option<&'a InterpolatedEntity>,
    pub(in crate::bridge::world) state: Option<&'a EntityState>,
    pub(in crate::bridge::world) e_flags: i32,
    /// The view body: the local client, or the followed player (`ps->clientNum`).
    pub(in crate::bridge::world) is_local: bool,
}

impl SyncedEntity<'_> {
    /// Whether this is the view body without a snapshot entity, drawn from the predicted
    /// playerstate (`BG_PlayerStateToEntityState`).
    pub(in crate::bridge::world) const fn predicted(&self) -> bool {
        self.is_local && self.ent.is_none()
    }
}

/// What a per-type visual resolver sets besides the visual and its rotation.
pub(in crate::bridge::world) struct VisualExtras {
    pub(in crate::bridge::world) scale: Vec3,
    /// Bevy translation replacing [`SyncedEntity::translation`].
    pub(in crate::bridge::world) translation: Option<Vec3>,
    /// ET velocity of an incoming artillery shell drawn on its visual arc.
    pub(in crate::bridge::world) bent_shell: Option<glam::Vec3>,
    pub(in crate::bridge::world) frame_anim: Option<FrameAnim>,
    pub(in crate::bridge::world) fade: Option<f32>,
    /// Team whose skin a character's held weapon wears.
    pub(in crate::bridge::world) character_team: Option<i32>,
    /// `effect1Time` of a dynamite stick (fuse light).
    pub(in crate::bridge::world) dynamite: Option<i32>,
}

impl Default for VisualExtras {
    fn default() -> Self {
        Self {
            scale: Vec3::ONE,
            translation: None,
            bent_shell: None,
            frame_anim: None,
            fade: None,
            character_team: None,
            dynamite: None,
        }
    }
}
