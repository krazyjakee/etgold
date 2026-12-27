//! Skeletal `.char` / `.mdm` / `.mdx` player characters driven by the networked
//! `legsAnim` / `torsoAnim` indices (`CG_Player`, `CG_PlayerAnimation`, `CG_PlayerAngles`).
//!
//! Integration: spawn with [`spawn_player_character`] under a live-entity root whose
//! `Transform` carries only the entity origin (rotation identity), then write the entity state
//! into [`CharacterAnimState`] every frame. [`animate_characters_system`] runs the lerp frames,
//! CPU-skins the `.mdm`, yaws the body and places the head and `md3_*` accessories on their tags.
//!
//! Skinning budget: the pose is only re-evaluated and re-uploaded when its quantized key
//! changes. `backlerp` is bucketed per animation frame with a step count chosen from the main
//! camera (full rate up close, coarser far away or when only a shadow cascade sees the rig), and
//! distant characters skin a continuous-LOD vertex prefix (`RB_CalcMDMLod` / `collapse_map`).

use std::collections::HashMap;
use std::sync::Arc;

use bevy::prelude::*;
use etgold_cgame::bg_public::{EF_AAGUN_ACTIVE, EF_MG42_ACTIVE, EF_MOUNTEDTANK, EF_PRONE};
use etgold_models::{
    LerpFrame, LoadedCharacter, MdmModel, PlayerAngles, SkeletonCache, TagPose, angles_to_axis,
};
use etgold_physics::EntityFlags;
use etgold_vfs::Vfs;
use tracing::{debug, warn};

use super::material::LightgridVariantKey;
use super::models::{evaluated_cpu_skinned_mesh_to_bevy_mesh, evaluated_static_mesh_to_bevy_mesh};
use super::ragdoll::RagdollSlot;

mod animate;
mod budget;
mod gpu_skin;
mod locomotion;
mod seated_pose;
mod spawn;

pub use animate::animate_characters_system;
#[cfg(test)]
pub(crate) use budget::select_nearest_entities;
use budget::{CharacterPoseKey, SkinCadenceRecord};
pub use gpu_skin::{
    ATTRIBUTE_MDM_BONE_INDICES, ATTRIBUTE_MDM_BONE_WEIGHTS, ATTRIBUTE_MDM_OFFSET_0,
    ATTRIBUTE_MDM_OFFSET_1, ATTRIBUTE_MDM_OFFSET_2, ATTRIBUTE_MDM_OFFSET_3,
    MDM_BONE_PALETTE_TEXTURE_HANDLE, MDM_GPU_SKIN_ENV, MDM_SKINNED_SHADER_HANDLE,
    MDM_SKINNED_SHADER_SOURCE, MdmBonePaletteAtlas, MdmGpuSkinningPlugin, MdmSkinnedMaterial,
    MdmSkinningExtension, et_bone_mat4_to_bevy_3x4, mdm_gpu_skinning_enabled,
    pack_mdm_bone_indices, register_mdm_skinned_shader, sync_mdm_skinned_lightgrid_system,
};
use gpu_skin::{GpuBodySurfaceSet, PendingGpuSurfaceMaterial, build_gpu_body_surface_set};
pub use spawn::{
    PREVIEW_CLIENT_NUM, player_capsule_material, rank_badge_shader, spawn_character_preview,
    spawn_player_character,
};

/// `EF_DEAD`.
pub const EF_DEAD: i32 = EntityFlags::DEAD.bits() as i32;
/// `EF_FIRING`.
pub const EF_FIRING: i32 = EntityFlags::FIRING.bits() as i32;
/// `EF_HEADSHOT`: shot in the head since respawning, so the helmet / rank badge are gone.
pub const EF_HEADSHOT: i32 = 0x0000_1000;
/// `STAT_LEAN_LEFT` (ET:Legacy `STAT_PS_FLAGS` bit networked in `constantLight`).
const STAT_LEAN_LEFT: i32 = 0x0000_0001;
/// `STAT_LEAN_RIGHT`.
const STAT_LEAN_RIGHT: i32 = 0x0000_0002;
/// `LEAN_MAX` (units).
const LEAN_MAX: f32 = 28.0;
/// `LEAN_TIME_TO` (ms to reach full lean).
const LEAN_TIME_TO: f32 = 200.0;
/// `LEAN_TIME_FR` (ms back from full lean).
const LEAN_TIME_FR: f32 = 300.0;
/// `cg_swingSpeed` default.
const DEFAULT_SWING_SPEED: f32 = 0.1;
/// Exponential smoothing time constant (ms) for character velocity feeding `travel_lean` and
/// locomotion playback speed, removing 20 Hz snapshot-boundary lean snaps.
const VELOCITY_SMOOTH_TAU_MS: f32 = 45.0;

/// Stock ET temperate classes of both teams, pre-warmed at map load so the first sight of each
/// class mid-combat does not parse `.char` / `.mdm` / `.anim` / `.script` on the main thread.
const STOCK_CHARACTERS: [&str; 10] = [
    "characters/temperate/axis/soldier.char",
    "characters/temperate/axis/medic.char",
    "characters/temperate/axis/engineer.char",
    "characters/temperate/axis/fieldops.char",
    "characters/temperate/axis/cvops.char",
    "characters/temperate/allied/soldier.char",
    "characters/temperate/allied/medic.char",
    "characters/temperate/allied/engineer.char",
    "characters/temperate/allied/fieldops.char",
    "characters/temperate/allied/cvops.char",
];

/// Stock ET desert and winter climate classes, pre-warmed alongside [`STOCK_CHARACTERS`] whenever
/// present in the mounted VFS so desert/winter maps do not stall mid-match.
const CLIMATE_STOCK_CHARACTERS: [&str; 20] = [
    "characters/desert/axis/soldier.char",
    "characters/desert/axis/medic.char",
    "characters/desert/axis/engineer.char",
    "characters/desert/axis/fieldops.char",
    "characters/desert/axis/cvops.char",
    "characters/desert/allied/soldier.char",
    "characters/desert/allied/medic.char",
    "characters/desert/allied/engineer.char",
    "characters/desert/allied/fieldops.char",
    "characters/desert/allied/cvops.char",
    "characters/winter/axis/soldier.char",
    "characters/winter/axis/medic.char",
    "characters/winter/axis/engineer.char",
    "characters/winter/axis/fieldops.char",
    "characters/winter/axis/cvops.char",
    "characters/winter/allied/soldier.char",
    "characters/winter/allied/medic.char",
    "characters/winter/allied/engineer.char",
    "characters/winter/allied/fieldops.char",
    "characters/winter/allied/cvops.char",
];

fn normalize_vfs_key(path: &str) -> String {
    path.replace('\\', "/").to_ascii_lowercase()
}

/// Pre-skinned frame-0 body template meshes (with MikkTSpace tangents already generated) and
/// frame-0 tag poses cached per `(lowercased .char path, undressed)` so spawning a new rig
/// clones the template meshes instead of re-running skinning and tangent generation.
#[derive(Clone)]
pub(super) struct BodyMeshTemplate {
    pub(super) surfaces: Vec<(usize, Mesh)>,
    pub(super) head_tag_idx: Option<usize>,
    pub(super) weapon_tag_idx: Option<usize>,
    pub(super) weapon_tag2_idx: Option<usize>,
    pub(super) gib_tag_indices: [Option<usize>; 9],
    pub(super) head_tag_base: Option<TagPose>,
    pub(super) gib_tags: [Option<TagPose>; 9],
}

/// Loaded characters keyed by lower-cased `.char` path (`None` = failed, don't retry), the
/// `.mdx`/`.mdm`/`.md3`/`.anim`/`.script` assets they share, shared immutable `RENDER_WORLD`
/// GPU-skinned discrete-LOD body meshes, compact CPU-skinned fallback templates,
/// plus shared GPU-only frame-0 mesh handles for static MD3 heads/helmets/backpacks/rank
/// badges keyed by normalized VFS path.
#[derive(Resource, Default)]
pub struct CharacterCache {
    characters: HashMap<String, Option<Arc<LoadedCharacter>>>,
    skeletons: SkeletonCache,
    static_md3_meshes: HashMap<(String, bool), Vec<(usize, Handle<Mesh>)>>,
    body_templates: HashMap<(String, bool), Arc<BodyMeshTemplate>>,
    gpu_body_surfaces: HashMap<(String, bool, bool), Arc<GpuBodySurfaceSet>>,
    /// Enabled by [`MdmGpuSkinningPlugin`] when GPU `.mdm` skinning is active.
    gpu_skinning_enabled: bool,
    /// Address of the VFS the cached characters were loaded from (`0` = none yet).
    vfs_id: usize,
    /// Active-pak content signature of the synced VFS (`0` = none yet).
    vfs_sig: u64,
}

impl CharacterCache {
    /// Drops cached characters when the mounted VFS's active pak set changes (mod switch,
    /// downloaded paks, custom map pak), while preserving them across VFS rebuilds with the same
    /// active paks.
    pub fn sync_vfs(&mut self, vfs: &Arc<Vfs>) {
        let id = Arc::as_ptr(vfs) as usize;
        if id == self.vfs_id {
            return;
        }
        let sig = super::bsp_loader::vfs_content_signature(vfs);
        if self.vfs_sig != 0 && self.vfs_sig != sig {
            self.clear();
        }
        self.vfs_id = id;
        self.vfs_sig = sig;
    }

    /// Enables or disables the GPU `.mdm` skinning path for newly spawned character rigs.
    pub fn set_gpu_skinning_enabled(&mut self, enabled: bool) {
        self.gpu_skinning_enabled = enabled;
    }

    /// Whether newly spawned character rigs use shared GPU-skinned `RENDER_WORLD` meshes.
    #[must_use]
    pub const fn gpu_skinning_enabled(&self) -> bool {
        self.gpu_skinning_enabled
    }

    /// CPU-only copy (characters + skeletons, no GPU meshes) for a background map load.
    #[must_use]
    pub fn staging_copy(&self) -> Self {
        Self {
            characters: self.characters.clone(),
            skeletons: self.skeletons.clone(),
            static_md3_meshes: HashMap::new(),
            body_templates: HashMap::new(),
            gpu_body_surfaces: HashMap::new(),
            gpu_skinning_enabled: self.gpu_skinning_enabled,
            vfs_id: self.vfs_id,
            vfs_sig: self.vfs_sig,
        }
    }

    /// Loads every [`STOCK_CHARACTERS`] entry (plus present desert/winter climate variants) not
    /// cached yet (worker side).
    pub fn prewarm_stock(&mut self, vfs: &Vfs) {
        for path in STOCK_CHARACTERS {
            let _ = self.get_or_load(vfs, path);
        }
        for path in CLIMATE_STOCK_CHARACTERS {
            if vfs.exists(path) {
                let _ = self.get_or_load(vfs, path);
            }
        }
    }

    /// Surface shaders of the cached stock characters (body, head, accessories), whose
    /// textures a background map load pre-decodes.
    #[must_use]
    pub fn stock_surface_shaders(&self) -> Vec<String> {
        let mut out = Vec::new();
        for &path in STOCK_CHARACTERS.iter().chain(&CLIMATE_STOCK_CHARACTERS) {
            let Some(Some(character)) = self.characters.get(path) else {
                continue;
            };
            for surface in &character.mesh.surfaces {
                let shader = character
                    .skin
                    .as_ref()
                    .and_then(|s| s.get(&surface.name))
                    .unwrap_or(surface.shader.as_str());
                out.push(shader.to_owned());
            }
            let models = character
                .head
                .iter()
                .map(|(model, skin)| (model, skin.as_ref()))
                .chain(
                    character
                        .accessories
                        .iter()
                        .map(|acc| (&acc.model, acc.skin.as_ref())),
                );
            for (model, skin) in models {
                for idx in 0..model.surfaces.len() {
                    if let Some(shader) = model.resolve_shader(idx, skin) {
                        out.push(shader.to_owned());
                    }
                }
            }
        }
        out.sort_unstable();
        out.dedup();
        out
    }

    /// Adopts the characters a background map load pre-warmed in its [`Self::staging_copy`].
    pub fn absorb_staged(&mut self, staged: Self) {
        if staged.vfs_id != self.vfs_id && (self.vfs_sig == 0 || staged.vfs_sig != self.vfs_sig) {
            return;
        }
        for (key, character) in staged.characters {
            self.characters.entry(key).or_insert(character);
        }
        self.skeletons.absorb(staged.skeletons);
    }

    /// Load (once) and return the character for `char_path`, sharing `.mdx` skeletons with every
    /// previously loaded character.
    pub fn get_or_load(&mut self, vfs: &Vfs, char_path: &str) -> Option<Arc<LoadedCharacter>> {
        let key = char_path.to_ascii_lowercase();
        if let Some(cached) = self.characters.get(&key) {
            return cached.clone();
        }
        let result =
            LoadedCharacter::load_from_vfs_with_skeletons(vfs, char_path, &mut self.skeletons);
        let loaded = match result {
            Ok(character) => {
                for w in &character.warnings {
                    debug!(char_path, warning = %w, "character load warning");
                }
                Some(Arc::new(character))
            }
            Err(err) => {
                warn!(char_path, %err, "failed to load character");
                None
            }
        };
        self.characters.insert(key, loaded.clone());
        loaded
    }

    /// Returns (building once) shared GPU-only (`RENDER_WORLD`) frame-0 mesh handles for a
    /// static MD3 head/accessory model keyed by normalized VFS path so identical accessories
    /// across classes share a single GPU mesh handle.
    pub(super) fn static_md3_meshes(
        &mut self,
        model_path: &str,
        model: &etgold_models::Md3Model,
        needs_tangents: bool,
        meshes: &mut Assets<Mesh>,
    ) -> &[(usize, Handle<Mesh>)] {
        let key = (normalize_vfs_key(model_path), needs_tangents);
        self.static_md3_meshes.entry(key).or_insert_with(|| {
            let mut out = Vec::with_capacity(model.surfaces.len());
            for idx in 0..model.surfaces.len() {
                if let Ok(eval) = model.evaluate_surface(idx, 0, 0, 0.0) {
                    let mesh = evaluated_static_mesh_to_bevy_mesh(&eval, needs_tangents);
                    out.push((idx, meshes.add(mesh)));
                }
            }
            out
        })
    }

    /// Returns (building once) shared immutable `RENDER_WORLD` GPU-skinned discrete-LOD body
    /// meshes and frame-0 tag poses for `(char_path, undressed, needs_tangents)`.
    pub(super) fn get_or_build_gpu_body_surfaces(
        &mut self,
        char_path: &str,
        character: &LoadedCharacter,
        undressed: bool,
        needs_tangents: bool,
        meshes: &mut Assets<Mesh>,
    ) -> Option<Arc<GpuBodySurfaceSet>> {
        let undressed = undressed && character.undressed_corpse.is_some();
        let key = (char_path.to_ascii_lowercase(), undressed, needs_tangents);
        if let Some(cached) = self.gpu_body_surfaces.get(&key) {
            return Some(Arc::clone(cached));
        }
        let built = Arc::new(build_gpu_body_surface_set(
            character,
            undressed,
            needs_tangents,
            meshes,
        )?);
        self.gpu_body_surfaces.insert(key, Arc::clone(&built));
        Some(built)
    }

    /// Returns (building once) compact CPU-skinned fallback frame-0 body template meshes
    /// (`Indices::U16`, no constant `ATTRIBUTE_COLOR` or stale `ATTRIBUTE_TANGENT`) and tag poses
    /// for `(char_path, undressed)`.
    pub(super) fn get_or_build_body_template(
        &mut self,
        char_path: &str,
        character: &LoadedCharacter,
        undressed: bool,
    ) -> Option<Arc<BodyMeshTemplate>> {
        let undressed = undressed && character.undressed_corpse.is_some();
        let key = (char_path.to_ascii_lowercase(), undressed);
        if let Some(cached) = self.body_templates.get(&key) {
            return Some(Arc::clone(cached));
        }
        let skeleton = character.reference_skeleton()?;
        let pose = skeleton
            .evaluate_pose(0, 0, 0.0, 0, 0, 0.0, glam::Vec3::ZERO)
            .ok()?;
        let body_mesh = rig_mesh(character, undressed);
        let mut surfaces = Vec::with_capacity(body_mesh.surfaces.len());
        for (idx, surface) in body_mesh.surfaces.iter().enumerate() {
            if let Ok(eval) = etgold_models::skin_surface(surface, &pose) {
                surfaces.push((idx, evaluated_cpu_skinned_mesh_to_bevy_mesh(&eval)));
            }
        }
        let head_tag_idx = body_mesh.find_tag_index("tag_head");
        let weapon_tag_idx = body_mesh.find_tag_index("tag_weapon");
        let weapon_tag2_idx = body_mesh.find_tag_index("tag_weapon2");
        let gib_tag_indices = GIB_TAG_NAMES.map(|name| body_mesh.find_tag_index(name));
        let gib_tags = gib_tag_indices
            .map(|idx| idx.and_then(|i| body_mesh.evaluate_tag_pose_by_index(i, &pose)));
        let head_tag_base =
            head_tag_idx.and_then(|idx| body_mesh.evaluate_tag_pose_by_index(idx, &pose));
        let template = Arc::new(BodyMeshTemplate {
            surfaces,
            head_tag_idx,
            weapon_tag_idx,
            weapon_tag2_idx,
            gib_tag_indices,
            head_tag_base,
            gib_tags,
        });
        self.body_templates.insert(key, Arc::clone(&template));
        Some(template)
    }

    /// Forget every cached character, body mesh template, GPU body mesh, and static accessory mesh
    /// (e.g. after a VFS / mod change).
    pub fn clear(&mut self) {
        self.characters.clear();
        self.skeletons.clear();
        self.static_md3_meshes.clear();
        self.body_templates.clear();
        self.gpu_body_surfaces.clear();
    }
}

/// Drops cached characters (and their shared skeletons / accessory meshes) whenever a new
/// VFS is mounted.
pub fn sync_character_cache_vfs_system(
    vfs: Option<Res<super::bsp_loader::MapVfsResource>>,
    mut cache: ResMut<CharacterCache>,
) {
    let Some(vfs) = vfs else {
        return;
    };
    if vfs.is_changed() && cache.vfs_id != Arc::as_ptr(&vfs.vfs) as usize {
        cache.sync_vfs(&vfs.vfs);
    }
}

/// Marks an off-screen preview rig (the limbo character): it is skinned at full rate
/// and full detail whatever the main camera's distance, since only its own camera sees it.
#[derive(Component, Debug, Clone, Copy, Default)]
pub struct CharacterPreview;

/// Networked inputs and runtime animation state of one player character.
#[derive(Component, Debug, Clone)]
pub struct CharacterAnimState {
    /// `.char` path this rig was built from.
    pub char_path: String,
    /// Client number (`commands[client % n]` script selection).
    pub client_num: i32,
    /// Native infantry can need a local stride even with a networked torso clip.
    pub(crate) native_player: bool,
    /// Native host using the Legacy mod's animation numbering.
    pub(crate) native_legacy_anims: bool,
    /// `entityState_t::legsAnim` (with toggle bit).
    pub legs_anim: i32,
    /// `entityState_t::torsoAnim` (with toggle bit).
    pub torso_anim: i32,
    /// Interpolated view angles (`lerpAngles`, degrees).
    pub view_angles: glam::Vec3,
    /// `entityState_t::angles2[YAW]` (movement direction offset).
    pub move_yaw: f32,
    /// `entityState_t::eFlags`.
    pub e_flags: i32,
    /// `entityState_t::weapon`.
    pub weapon: i32,
    /// Ground velocity (units/s, ET Z-up) used for locomotion playback speed.
    pub velocity: glam::Vec3,
    /// Lean source of this body (`CG_PredictLean`).
    pub lean_input: LeanInput,
    /// `ET_CORPSE`: the head neither pitches nor rolls (`CG_PlayerAngles`).
    pub corpse: bool,
    /// ET:Legacy `effect1Time` for a corpse still falling. Zero holds the final pose immediately.
    pub corpse_anim_end: i32,
    /// Team whose uniform the body wears (`TEAM_AXIS` / `TEAM_ALLIES`, disguise applied), for
    /// team-dependent held weapon skins (`CG_AddPlayerWeapon`).
    pub team: i32,
    /// `groundEntityNum != ENTITYNUM_NONE` of a live player's body; `None` when unknown
    /// (corpses, previews), which keeps the body from ragdolling.
    pub on_ground: Option<bool>,
    /// Rides a Native vehicle seat: drawn sitting (legs bent by `seated_pose`) with the torso in
    /// the crouched idle of its weapon, or standing at a mounted MG ([`Self::vehicle_mounted_mg`]).
    pub vehicle_seated: bool,
    /// Seated in a vehicle seat that cannot fire personal infantry weapons (e.g. truck driver):
    /// hides the third-person held weapon and uses a two-handed seated steering/control posture.
    pub vehicle_hide_weapon: bool,
    /// Locked hull-forward body yaw (ET degrees) for seated drivers / non-turret cockpit crew so
    /// orbiting a chase camera turns only the head rather than twisting the body backwards.
    pub vehicle_body_yaw: Option<f32>,
    /// Hull yaw (ET degrees) of the vehicle a seated rider is in, when known: a sitting rider's
    /// legs stay near hull-forward on the seat even while the torso turns to aim.
    pub vehicle_hull_yaw: Option<f32>,
    /// Mans a vehicle's mounted MG (`SeatRole::Gunner`, e.g. the tank cupola MG): drawn standing
    /// in the W:ET `mounted mg42` stance (`stand_mg42` / `firing_mg42`) instead of crouched.
    pub vehicle_mounted_mg: bool,
    /// Ragdoll of a wounded body thrown through the air (`cg_ragdoll`).
    ragdoll: RagdollSlot,
    /// Output / state: smoothed lean offset (`pe.leanDirection`, units, `+` = right).
    pub lean: f32,
    /// Low-pass filtered velocity used for `travel_lean` and locomotion speed scaling.
    smoothed_velocity: glam::Vec3,
    velocity_initialized: bool,
    /// Last presented remote position, for sparse snapshots without horizontal velocity.
    motion_sample: Option<(i32, glam::Vec3)>,
    /// Output: legs yaw (degrees).
    pub legs_yaw: f32,
    /// Output: torso yaw (degrees).
    pub torso_yaw: f32,
    /// Output: torso pitch (degrees).
    pub torso_pitch: f32,
    /// Legs lerp frame.
    pub legs: LerpFrame,
    /// Torso lerp frame.
    pub torso: LerpFrame,
    /// Yaw/pitch swing state.
    pub angles: PlayerAngles,
}

impl CharacterAnimState {
    /// Fresh state for `char_path`.
    #[must_use]
    pub fn new(char_path: impl Into<String>, client_num: i32) -> Self {
        Self {
            char_path: char_path.into(),
            client_num,
            native_player: false,
            native_legacy_anims: false,
            legs_anim: 0,
            torso_anim: 0,
            view_angles: glam::Vec3::ZERO,
            move_yaw: 0.0,
            e_flags: 0,
            weapon: 0,
            velocity: glam::Vec3::ZERO,
            lean_input: LeanInput::None,
            corpse: false,
            corpse_anim_end: 0,
            team: 0,
            on_ground: None,
            vehicle_seated: false,
            vehicle_hide_weapon: false,
            vehicle_body_yaw: None,
            vehicle_hull_yaw: None,
            vehicle_mounted_mg: false,
            ragdoll: RagdollSlot::default(),
            lean: 0.0,
            smoothed_velocity: glam::Vec3::ZERO,
            velocity_initialized: false,
            motion_sample: None,
            legs_yaw: 0.0,
            torso_yaw: 0.0,
            torso_pitch: 0.0,
            legs: LerpFrame::default(),
            torso: LerpFrame::default(),
            angles: PlayerAngles::default(),
        }
    }

    /// Living vehicle rider drawn in the procedural seated pose (every seat except a mounted
    /// MG, whose gunner stands at the gun).
    #[must_use]
    pub fn sits_in_vehicle(&self) -> bool {
        self.vehicle_seated
            && !self.vehicle_mounted_mg
            && !self.corpse
            && self.e_flags & EF_DEAD == 0
    }

    /// Copy the networked fields of an entity (`legsAnim`, `torsoAnim`, `lerpAngles`,
    /// `angles2[YAW]`, `eFlags`, `weapon`, velocity).
    #[allow(clippy::too_many_arguments)]
    pub fn set_entity_state(
        &mut self,
        legs_anim: i32,
        torso_anim: i32,
        view_angles: glam::Vec3,
        move_yaw: f32,
        e_flags: i32,
        weapon: i32,
        velocity: glam::Vec3,
    ) {
        if (self.e_flags ^ e_flags) & EF_DEAD != 0 {
            self.reset_velocity_smoothing();
        }
        self.legs_anim = legs_anim;
        self.torso_anim = torso_anim;
        self.view_angles = view_angles;
        self.move_yaw = move_yaw;
        self.e_flags = e_flags;
        self.weapon = weapon;
        self.velocity = velocity;
    }

    /// Whether the body stands on something (`groundEntityNum != ENTITYNUM_NONE`); `None` for
    /// bodies without a meaningful ground entity.
    pub fn set_on_ground(&mut self, on_ground: Option<bool>) {
        self.on_ground = on_ground;
    }

    /// Resets velocity smoothing so the next frame snaps directly to [`Self::velocity`]
    /// (used on teleports and respawns).
    pub fn reset_velocity_smoothing(&mut self) {
        self.velocity_initialized = false;
        self.motion_sample = None;
    }

    /// Sparse Native snapshots can carry a stationary trajectory while the rendered body
    /// is still interpolating. Use its actual horizontal travel when velocity is missing.
    pub(crate) fn sample_remote_motion(&mut self, now: i32, origin: glam::Vec3) {
        if !self.native_player
            || self.vehicle_seated
            || self.on_ground != Some(true)
            || self.e_flags & EF_DEAD != 0
            || !origin.is_finite()
        {
            self.motion_sample = None;
            return;
        }
        let Some((then, previous)) = self.motion_sample.replace((now, origin)) else {
            return;
        };
        let dt = now.saturating_sub(then);
        if !(1..=250).contains(&dt) || self.velocity.truncate().length_squared() > 1.0 {
            return;
        }
        let measured = (origin - previous).truncate() * (1000.0 / dt as f32);
        // Ignore warps and sub-unit jitter. Keep the vertical component for ragdoll physics.
        if (25.0..=640.0 * 640.0).contains(&measured.length_squared()) {
            self.velocity = measured.extend(self.velocity.z);
        }
    }

    /// Low-pass filters [`Self::velocity`] over `frametime_ms` so 20 Hz snapshot velocity steps
    /// and brief packet jitter do not snap `travel_lean` or locomotion animation rate.
    fn update_smoothed_velocity(&mut self, frametime_ms: f32) -> glam::Vec3 {
        let target = if self.velocity.is_finite() {
            self.velocity
        } else {
            glam::Vec3::ZERO
        };
        if !self.velocity_initialized
            || !self.smoothed_velocity.is_finite()
            || frametime_ms >= 250.0
        {
            self.smoothed_velocity = target;
            self.velocity_initialized = true;
            return self.smoothed_velocity;
        }
        if frametime_ms > 0.0 && frametime_ms.is_finite() {
            let alpha = 1.0 - (-frametime_ms / VELOCITY_SMOOTH_TAU_MS).exp();
            self.smoothed_velocity = self.smoothed_velocity.lerp(target, alpha);
            if target == glam::Vec3::ZERO && self.smoothed_velocity.length_squared() < 1e-2 {
                self.smoothed_velocity = glam::Vec3::ZERO;
            }
        }
        self.smoothed_velocity
    }

    /// Per-frame presentation inputs beside the networked entity fields: the uniform `team`,
    /// whether the body is an `ET_CORPSE`, and its lean source.
    pub fn set_presentation(&mut self, team: i32, corpse: bool, lean_input: LeanInput) {
        self.team = team;
        self.corpse = corpse;
        self.lean_input = lean_input;
    }

    /// `CG_PredictLean` (without the wall trace): advances [`Self::lean`] toward the networked
    /// lean direction over `frametime_ms` (sub-millisecond precision, frozen at `0.0`).
    fn update_lean(&mut self, frametime_ms: f32) -> f32 {
        let flags = match self.lean_input {
            LeanInput::None => {
                self.lean = 0.0;
                return 0.0;
            }
            LeanInput::Offset(offset) => {
                // The predicted playerstate already carries the smoothed `ps->leanf`.
                self.lean = if self.e_flags & EF_DEAD != 0 {
                    0.0
                } else {
                    offset.clamp(-LEAN_MAX, LEAN_MAX)
                };
                return self.lean;
            }
            LeanInput::Flags(flags) => flags,
        };
        let mut leaning = 0;
        if flags & STAT_LEAN_LEFT != 0 {
            leaning -= 1;
        }
        if flags & STAT_LEAN_RIGHT != 0 {
            leaning += 1;
        }
        let mounted = EF_MG42_ACTIVE | EF_AAGUN_ACTIVE | EF_MOUNTEDTANK;
        if self.e_flags & (mounted | EF_FIRING | EF_DEAD | EF_PRONE) != 0 {
            leaning = 0;
        }
        if !frametime_ms.is_finite() || frametime_ms <= 0.0 {
            return self.lean;
        }
        let dt = frametime_ms.clamp(0.0, 200.0);
        let mut ofs = self.lean;
        if leaning > 0 {
            ofs = (ofs + dt / LEAN_TIME_TO * LEAN_MAX).min(LEAN_MAX);
        } else if leaning < 0 {
            ofs = (ofs - dt / LEAN_TIME_TO * LEAN_MAX).max(-LEAN_MAX);
        } else if ofs > 0.0 {
            ofs = (ofs - dt / LEAN_TIME_FR * LEAN_MAX).max(0.0);
        } else if ofs < 0.0 {
            ofs = (ofs + dt / LEAN_TIME_FR * LEAN_MAX).min(0.0);
        }
        self.lean = ofs;
        ofs
    }
}

/// Where a body's lean comes from (`CG_PredictLean`).
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub enum LeanInput {
    /// No lean information (vanilla remote players do not network it).
    #[default]
    None,
    /// The predicted playerstate's `ps->leanf` (the local body in third person).
    Offset(f32),
    /// ET:Legacy `STAT_LEAN_LEFT` / `STAT_LEAN_RIGHT` bits networked in `constantLight`.
    Flags(i32),
}

/// `CG_PlayerAngles` "lean towards the direction of travel": legs `(pitch, roll)` deltas for
/// a body moving at `velocity` (`pos.trDelta`) with legs yaw `legs_yaw_deg`.
#[must_use]
fn travel_lean(velocity: glam::Vec3, legs_yaw_deg: f32) -> (f32, f32) {
    let speed = velocity.length();
    if speed == 0.0 || !speed.is_finite() {
        return (0.0, 0.0);
    }
    let dir = velocity / speed;
    let axis = angles_to_axis(glam::Vec3::new(0.0, legs_yaw_deg, 0.0));
    let scale = speed * 0.05;
    (scale * dir.dot(axis.x_axis), -scale * dir.dot(axis.y_axis))
}

#[derive(Debug, Clone, Copy)]
enum AttachKind {
    /// HUD head on `tag_head` (rotated by the relative head angles).
    Head,
    /// Pre-resolved body tag index on the character `.mdm`.
    Body(usize),
    /// Head accessory on the head model's `tag_mouth`.
    HeadAccessory,
}

#[derive(Debug, Clone, Copy)]
struct RigAttachment {
    entity: Entity,
    kind: AttachKind,
    /// `ACC_HAT` / `ACC_RANK`: knocked off by a head shot (`EF_HEADSHOT`).
    headshot_hides: bool,
}

/// Skinning backend of one `.mdm` surface on a [`CharacterRig`].
#[derive(Debug, Clone)]
pub(super) enum RigSurfaceMode {
    /// GPU vertex-shader skinning: shares immutable `RENDER_WORLD` discrete-LOD meshes and reads
    /// live bone matrices from [`MdmBonePaletteAtlas`] via `MeshTag`.
    Gpu {
        lod_vert_counts: Vec<usize>,
        lod_meshes: Vec<Handle<Mesh>>,
        lod_tier: usize,
        pending_material: Option<Box<PendingGpuSurfaceMaterial>>,
    },
    /// Compact CPU fallback (`Indices::U16`, no `ATTRIBUTE_COLOR` or stale `ATTRIBUTE_TANGENT`)
    /// used when GPU skinning is disabled or a model exceeds `MDM_MAX_GPU_BONES`.
    Cpu {
        mesh: Handle<Mesh>,
        lod_verts: usize,
    },
}

/// One `.mdm` body surface of a rig.
#[derive(Debug, Clone)]
pub(super) struct RigSurface {
    /// Surface index in the character `.mdm`.
    pub(super) index: usize,
    /// Spawned mesh entity.
    pub(super) entity: Entity,
    /// GPU-skinned discrete-LOD meshes or CPU-skinned fallback mesh.
    pub(super) mode: RigSurfaceMode,
}

/// `CG_GibPlayer` `gibTags[]` in exact `.gibs` index order (`cg_effects.c`).
pub const GIB_TAG_NAMES: [&str; 9] = [
    "tag_footright",
    "tag_footleft",
    "tag_legright",
    "tag_legleft",
    "tag_torso",
    "tag_chest",
    "tag_armright",
    "tag_armleft",
    "tag_head",
];

/// The spawned render pieces of a character (on the live-entity root).
#[derive(Component, Debug, Clone)]
pub struct CharacterRig {
    /// Shared character assets.
    pub character: Arc<LoadedCharacter>,
    /// Child carrying the legs yaw; every mesh hangs under it.
    pub pivot: Entity,
    /// Node placed on `tag_weapon` every frame (third-person held weapon socket).
    pub weapon_slot: Entity,
    /// Node placed on `tag_weapon2` every frame (left hand: akimbo, mortars).
    pub weapon_slot2: Entity,
    /// Drawn with the `.char`'s `undressedCorpseModel` (a corpse stripped of its uniform).
    pub undressed: bool,
    surfaces: Vec<RigSurface>,
    attachments: Vec<RigAttachment>,
    /// `EF_HEADSHOT` state the hat / rank attachments were last shown for.
    last_headshot: Option<bool>,
    /// Whether `NotShadowCaster` is currently attached to [`Self::surfaces`] (distant/frozen
    /// rigs skip CSM shadow passes).
    shadow_disabled: bool,
    /// Allocated row (`1..=255`) in [`MdmBonePaletteAtlas`] for GPU-skinned rigs (`None` before
    /// first animate tick or on CPU-skinned fallback rigs).
    pub(super) gpu_slot: Option<u32>,
    /// Last lightgrid keys written into [`MdmBonePaletteAtlas`] for this rig.
    pub(super) last_lightgrid_keys: Option<(LightgridVariantKey, LightgridVariantKey)>,
    /// Last quantized `SkyCeilingMap` shelter factor (`0..=255`) written into
    /// [`MdmBonePaletteAtlas`] texel `387` (`None` = unsheltered / not yet synced).
    pub(super) last_sky_shelter_q: Option<u8>,
    head_mouth: Option<TagPose>,
    head_tag_idx: Option<usize>,
    weapon_tag_idx: Option<usize>,
    weapon_tag2_idx: Option<usize>,
    /// Pre-resolved `.mdm` tag indices for [`GIB_TAG_NAMES`].
    gib_tag_indices: [Option<usize>; 9],
    last_pose: Option<CharacterPoseKey>,
    last_skin_cadence: Option<SkinCadenceRecord>,
    last_head_tag_base: Option<TagPose>,
    /// Last evaluated body-local poses of [`GIB_TAG_NAMES`] (ET Z-up).
    last_gib_tags: [Option<TagPose>; 9],
    /// Last legs orientation basis (`AnglesToAxis(legsAngles)`, ET Z-up).
    last_legs_axis: glam::Mat3,
    last_legs_angles_q: Option<[i32; 3]>,
    last_head_rel: glam::Vec3,
    last_head_rel_q: Option<[i32; 3]>,
}

impl CharacterRig {
    /// No view (main camera or shadow cascade) saw any surface last frame, and the initial pose
    /// has already been evaluated.
    fn unseen(&self, view_vis: &Query<&ViewVisibility>) -> bool {
        self.last_pose.is_some()
            && !self.surfaces.is_empty()
            && self
                .surfaces
                .iter()
                .all(|surface| view_vis.get(surface.entity).is_ok_and(|v| !v.get()))
    }

    /// Clears cached pose, cadence, and rotation keys when a pooled rig is re-armed for a new
    /// entity so the first visible frame immediately re-skins and updates transforms.
    pub fn reset_for_rearm(&mut self) {
        self.last_pose = None;
        self.last_skin_cadence = None;
        self.last_legs_angles_q = None;
        self.last_head_rel_q = None;
        self.last_lightgrid_keys = None;
        self.last_sky_shelter_q = None;
    }

    /// Returns `true` if any surface of this rig uses the GPU bone-palette skinning path.
    #[must_use]
    pub(super) fn uses_gpu_skinning(&self) -> bool {
        self.surfaces
            .iter()
            .any(|s| matches!(s.mode, RigSurfaceMode::Gpu { .. }))
    }

    /// The body mesh this rig skins (`undressedCorpseModel` for a stripped corpse).
    #[must_use]
    pub fn mesh(&self) -> &MdmModel {
        rig_mesh(&self.character, self.undressed)
    }

    /// World-space ET Z-up poses of [`GIB_TAG_NAMES`] for a body rooted at `body_origin_et`
    /// (`CG_GetOriginForTag(cent, &cent->pe.bodyRefEnt, gibTags[i], ...)`).
    #[must_use]
    pub fn world_gib_tags(&self, body_origin_et: glam::Vec3) -> [Option<TagPose>; 9] {
        let body = TagPose {
            origin: body_origin_et,
            axis: self.last_legs_axis,
        };
        self.last_gib_tags.map(|tag| tag.map(|t| body.compose(&t)))
    }

    /// World-space ET Z-up origin of `tag_mouth` on the posed head
    /// (`CG_GetOriginForTag(cent, &cent->pe.headRefEnt, "tag_mouth", ...)`).
    #[must_use]
    pub fn world_mouth_origin(&self, body_origin_et: glam::Vec3) -> Option<glam::Vec3> {
        let head_base = self.last_head_tag_base?;
        let head = head_base.compose(&TagPose {
            origin: glam::Vec3::ZERO,
            axis: angles_to_axis(self.last_head_rel),
        });
        let local = match self.head_mouth {
            Some(mouth) => head.compose(&mouth).origin,
            None => head.origin,
        };
        Some(body_origin_et + self.last_legs_axis * local)
    }
}

/// Body mesh (and skin) of `character`, honouring `undressed` when the `.char` has one.
fn rig_mesh(character: &LoadedCharacter, undressed: bool) -> &MdmModel {
    match (&character.undressed_corpse, undressed) {
        (Some((mesh, _)), true) => mesh,
        _ => &character.mesh,
    }
}

#[cfg(test)]
mod tests;
