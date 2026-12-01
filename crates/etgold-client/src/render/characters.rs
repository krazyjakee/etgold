//! Skeletal `.char` / `.mdm` / `.mdx` player characters driven by the networked
//! `legsAnim` / `torsoAnim` indices (`CG_Player`, `CG_PlayerAnimation`, `CG_PlayerAngles`) (#82).
//!
//! Integration: spawn with [`spawn_player_character`] under a live-entity root whose
//! `Transform` carries only the entity origin (rotation identity), then write the entity state
//! into [`CharacterAnimState`] every frame. [`animate_characters_system`] runs the lerp frames,
//! CPU-skins the `.mdm`, yaws the body and places the head and `md3_*` accessories on their tags.
//!
//! Skinning budget (#205): the pose is only re-evaluated and re-uploaded when its quantized key
//! changes. `backlerp` is bucketed per animation frame with a step count chosen from the main
//! camera (full rate up close, coarser far away or when only a shadow cascade sees the rig), and
//! distant characters skin a continuous-LOD vertex prefix (`RB_CalcMDMLod` / `collapse_map`).

use std::collections::HashMap;
use std::sync::Arc;

use bevy::camera::primitives::{Frustum, Sphere as BoundingSphere};
use bevy::math::Vec3A;
use bevy::mesh::Indices;
use bevy::prelude::*;
use etgold_models::animscript::{ANIMFL_FIRINGANIM, cond, movetype};
use etgold_models::character::angle_subtract;
use etgold_models::{
    AccessoryKind, AnimConditions, BodyPart, LerpFrame, LerpPart, LoadedCharacter, MdmModel,
    PlayerAngleInput, PlayerAngles, SkeletonCache, SkeletonPose, Swing, TagPose, angles_to_axis,
    lod_indices_into, project_radius, skin_surface, skin_surface_into,
};
use etgold_vfs::Vfs;
use tracing::{debug, warn};

use super::coords::{bevy_to_et_pos, et_to_bevy_pos};
use super::gamemodels::ModelLodSettings;
use super::lighting::LightgridLit;
use super::material::{
    Q3_FLAG_BAKED_LIGHT, Q3_FLAG_ET_GAMMA_LIGHT, Q3_FLAG_FULLBRIGHT, Q3_FLAG_IS_EMISSIVE,
    Q3_FLAG_IS_GLASS, Q3_FLAG_IS_WATER, Q3_FLAG_VERTEX_LIGHT, Q3_META_ALLOW_POM,
    Q3_META_IS_DYNAMIC_MODEL, Q3EnhancedMaterial,
};
use super::models::{
    ModelMaterial, Q3ModelAssetCtx, et_axis_to_bevy_rotation, evaluated_mesh_to_bevy_mesh,
    flip_q3_triangle_winding, model_material_q3, plain_model_material, tag_pose_to_bevy,
    update_bevy_mesh_skinned_prefix_in_place,
};
use super::multiview::MultiviewCamera;
use super::presets::VisualPreset;
use super::ragdoll::{RAGDOLL_CVAR, RagdollFrame, RagdollPose, RagdollSlot};
use super::seasonal_hat::{
    SANTA_HAT_MATERIAL_KEY, SantaHatParts, SeasonalHatPiece, hat_fit_transform,
};
use super::sky::SkyPortalCamera;
use crate::bridge::net_loop::LiveFrame;
use crate::ui::CvarStore;
use crate::ui::vfs_assets::rank_icon_path;

/// `EF_DEAD`.
pub const EF_DEAD: i32 = 0x0000_0001;
/// `EF_CROUCHING`.
pub const EF_CROUCHING: i32 = 0x0000_0010;
/// `EF_FIRING`.
pub const EF_FIRING: i32 = 0x0000_0080;
/// `EF_ZOOMING`.
pub const EF_ZOOMING: i32 = 0x0004_0000;
/// `EF_PRONE`.
pub const EF_PRONE: i32 = 0x0008_0000;
/// `EF_HEADSHOT`: shot in the head since respawning, so the helmet / rank badge are gone.
pub const EF_HEADSHOT: i32 = 0x0000_1000;
/// `EF_MOUNTEDTANK` (`EF_TAGCONNECT` on players): riding a tank's mounted gun.
pub const EF_MOUNTEDTANK: i32 = 0x0000_8000;
/// `STAT_LEAN_LEFT` (ET:Legacy `STAT_PS_FLAGS` bit networked in `constantLight`).
pub const STAT_LEAN_LEFT: i32 = 0x0000_0001;
/// `STAT_LEAN_RIGHT`.
pub const STAT_LEAN_RIGHT: i32 = 0x0000_0002;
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

/// Stock ET classes of both teams, pre-warmed at map load (#211) so the first sight of each
/// class mid-combat does not parse `.char` / `.mdm` / `.anim` / `.script` on the main thread.
pub const STOCK_CHARACTERS: [&str; 10] = [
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

/// Loaded characters keyed by lower-cased `.char` path (`None` = failed, don't retry), the
/// `.mdx` skeletons they share (one parsed copy per path across every class), plus shared
/// frame-0 GPU mesh buffers for static MD3 heads/helmets/backpacks/rank badges.
///
/// `static_md3_meshes` is keyed by the address of an accessory model owned by a cached
/// character: entries are only ever dropped together with the characters ([`Self::clear`]),
/// so an address cannot be reused while its key is cached.
#[derive(Resource, Default)]
pub struct CharacterCache {
    characters: HashMap<String, Option<Arc<LoadedCharacter>>>,
    skeletons: SkeletonCache,
    static_md3_meshes: HashMap<usize, Vec<(usize, Handle<Mesh>)>>,
    /// Address of the VFS the cached characters were loaded from (`0` = none yet).
    vfs_id: usize,
    /// Santa hat replacing every `ACC_HAT` while seasonal model swaps are on (#22).
    seasonal_hat: Option<SantaHatParts>,
}

impl CharacterCache {
    /// Drops everything when the mounted VFS changes (mod switch, downloaded paks, #204).
    pub fn sync_vfs(&mut self, vfs: &Arc<Vfs>) {
        let id = Arc::as_ptr(vfs) as usize;
        if id != self.vfs_id {
            self.clear();
            self.vfs_id = id;
        }
    }

    /// Number of cached `.char` paths (including failed loads).
    #[must_use]
    pub fn len(&self) -> usize {
        self.characters.len()
    }

    /// `true` when no character was looked up yet.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.characters.is_empty()
    }

    /// CPU-only copy (characters + skeletons, no GPU meshes) for a background map load.
    #[must_use]
    pub fn staging_copy(&self) -> Self {
        Self {
            characters: self.characters.clone(),
            skeletons: self.skeletons.clone(),
            static_md3_meshes: HashMap::new(),
            vfs_id: self.vfs_id,
            seasonal_hat: self.seasonal_hat.clone(),
        }
    }

    /// Loads every [`STOCK_CHARACTERS`] entry not cached yet (worker side, #211).
    pub fn prewarm_stock(&mut self, vfs: &Vfs) {
        for path in STOCK_CHARACTERS {
            let _ = self.get_or_load(vfs, path);
        }
    }

    /// Surface shaders of the cached stock characters (body, head, accessories), whose
    /// textures a background map load pre-decodes.
    #[must_use]
    pub fn stock_surface_shaders(&self) -> Vec<String> {
        let mut out = Vec::new();
        for path in STOCK_CHARACTERS {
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
        if staged.vfs_id != self.vfs_id {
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

    /// Returns (building once) shared frame-0 GPU mesh handles for a static MD3 model owned by a
    /// cached [`LoadedCharacter`].
    fn static_md3_meshes(
        &mut self,
        model: &etgold_models::Md3Model,
        meshes: &mut Assets<Mesh>,
    ) -> &[(usize, Handle<Mesh>)] {
        let key = std::ptr::from_ref(model) as usize;
        self.static_md3_meshes.entry(key).or_insert_with(|| {
            let mut out = Vec::with_capacity(model.surfaces.len());
            for idx in 0..model.surfaces.len() {
                if let Ok(eval) = model.evaluate_surface(idx, 0, 0, 0.0) {
                    out.push((idx, meshes.add(evaluated_mesh_to_bevy_mesh(&eval))));
                }
            }
            out
        })
    }

    /// Santa hat drawn in place of every `ACC_HAT` by newly spawned characters (#22).
    #[must_use]
    pub const fn seasonal_hat(&self) -> Option<&SantaHatParts> {
        self.seasonal_hat.as_ref()
    }

    /// Sets (or clears) the Santa hat used by characters spawned from now on.
    pub fn set_seasonal_hat(&mut self, hat: Option<SantaHatParts>) {
        self.seasonal_hat = hat;
    }

    /// Forget every cached character and static accessory mesh (e.g. after a VFS / mod change).
    pub fn clear(&mut self) {
        self.characters.clear();
        self.skeletons.clear();
        self.static_md3_meshes.clear();
    }
}

/// Drops cached characters (and their shared skeletons / accessory meshes) whenever a new
/// VFS is mounted (#204).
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

/// Marks an off-screen preview rig (the limbo character, #297): it is skinned at full rate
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
    /// Team whose uniform the body wears (`TEAM_AXIS` / `TEAM_ALLIES`, disguise applied), for
    /// team-dependent held weapon skins (`CG_AddPlayerWeapon`).
    pub team: i32,
    /// `groundEntityNum != ENTITYNUM_NONE` of a live player's body; `None` when unknown
    /// (corpses, previews), which keeps the body from ragdolling.
    pub on_ground: Option<bool>,
    /// Ragdoll of a wounded body thrown through the air (`cg_ragdoll`).
    ragdoll: RagdollSlot,
    /// Output / state: smoothed lean offset (`pe.leanDirection`, units, `+` = right).
    pub lean: f32,
    lean_dir: i32,
    lean_time: Option<i32>,
    /// Low-pass filtered velocity used for `travel_lean` and locomotion speed scaling.
    smoothed_velocity: glam::Vec3,
    velocity_initialized: bool,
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
            legs_anim: 0,
            torso_anim: 0,
            view_angles: glam::Vec3::ZERO,
            move_yaw: 0.0,
            e_flags: 0,
            weapon: 0,
            velocity: glam::Vec3::ZERO,
            lean_input: LeanInput::None,
            corpse: false,
            team: 0,
            on_ground: None,
            ragdoll: RagdollSlot::default(),
            lean: 0.0,
            lean_dir: 0,
            lean_time: None,
            smoothed_velocity: glam::Vec3::ZERO,
            velocity_initialized: false,
            legs_yaw: 0.0,
            torso_yaw: 0.0,
            torso_pitch: 0.0,
            legs: LerpFrame::default(),
            torso: LerpFrame::default(),
            angles: PlayerAngles::default(),
        }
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
            self.velocity_initialized = false;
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
    }

    /// Low-pass filters [`Self::velocity`] over `frametime_ms` so 20 Hz snapshot velocity steps
    /// and brief packet jitter do not snap `travel_lean` or locomotion animation rate.
    pub fn update_smoothed_velocity(&mut self, frametime_ms: f32) -> glam::Vec3 {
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
    /// lean direction at `now_ms` and returns it.
    pub fn update_lean(&mut self, now_ms: i32) -> f32 {
        let dt = self
            .lean_time
            .map_or(0.0, |last| now_ms.saturating_sub(last).clamp(0, 200) as f32);
        self.lean_time = Some(now_ms);
        self.update_lean_dt(dt)
    }

    /// Frame-rate-independent `CG_PredictLean`: advances [`Self::lean`] over `frametime_ms`
    /// (with sub-millisecond precision, freezing cleanly when `frametime_ms == 0.0`).
    pub fn update_lean_dt(&mut self, frametime_ms: f32) -> f32 {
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
        let mounted =
            super::weapons::EF_MG42_ACTIVE | super::weapons::EF_AAGUN_ACTIVE | EF_MOUNTEDTANK;
        if self.e_flags & (mounted | EF_FIRING | EF_DEAD | EF_PRONE) != 0 {
            leaning = 0;
        }
        self.lean_dir = leaning;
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
pub fn travel_lean(velocity: glam::Vec3, legs_yaw_deg: f32) -> (f32, f32) {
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

/// Quantized skeletal pose key used to skip redundant pose evaluation & CPU skinning.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct CharacterPoseKey {
    legs_old_model: usize,
    legs_old: i32,
    legs_model: usize,
    legs_frame: i32,
    legs_backlerp_q: u16,
    torso_old_model: usize,
    torso_old: i32,
    torso_model: usize,
    torso_frame: i32,
    torso_backlerp_q: u16,
    backlerp_steps: u16,
    lod_q: u8,
    torso_pitch_q: i16,
    torso_yaw_q: i16,
    torso_roll_q: i16,
}

#[inline]
fn quantize_angle(deg: f32) -> i16 {
    (deg * 16.0)
        .round()
        .clamp(f32::from(i16::MIN), f32::from(i16::MAX)) as i16
}

/// Fine angle quantization (1/64 degree ≈ 0.0156°) for cheap transform-only updates (`pivot` and
/// head attachments) so rotations stay silky-smooth while skipping stationary frames.
#[inline]
fn quantize_angle_fine(deg: f32) -> i32 {
    if !deg.is_finite() {
        return 0;
    }
    (deg * 64.0)
        .round()
        .clamp(i32::MIN as f32 * 0.5, i32::MAX as f32 * 0.5) as i32
}

/// `backlerp` buckets per animation frame for visible close-up characters outside the continuous
/// near-field smooth budget (16 sub-frame steps at 20 fps animations = 320 Hz pose cadence).
const FULL_RATE_BACKLERP_STEPS: u16 = 16;
/// Fine `backlerp` buckets per animation frame for visible near-field characters (256 substeps ->
/// continuous sub-frame skinning on 60–360+ Hz displays while still skipping paused/identical
/// frames, #376).
pub const SMOOTH_BACKLERP_STEPS: u16 = 256;
/// Default maximum camera distance (Quake units) for continuous sub-frame character skinning.
pub const SMOOTH_ANIM_MAX_DIST: f32 = 1536.0;
/// Default maximum number of closest visible near-field characters skinned smoothly per frame,
/// bounding CPU/GPU upload cost in 24–32 player combat.
pub const MAX_SMOOTH_ANIM_CHARACTERS: usize = 16;
/// `backlerp` buckets per animation frame for visible mid-distance characters (240 Hz pose
/// cadence at 20 fps).
const MID_RATE_BACKLERP_STEPS: u16 = 12;
/// `backlerp` buckets per animation frame for distant visible characters (160 Hz pose cadence at
/// 20 fps).
const LOW_RATE_BACKLERP_STEPS: u16 = 8;
/// `backlerp` buckets per animation frame for characters only seen by shadow cascades (outside
/// the main camera frustum; 80 Hz shadow cadence).
const SHADOW_ONLY_BACKLERP_STEPS: u16 = 4;
/// Projected bounding radius (fraction of the half view height) at or above which a character
/// animates at full rate (~360 Quake units at 90° FOV).
const FULL_RATE_MIN_PROJECTED_RADIUS: f32 = 0.10;
/// Projected bounding radius at or above which a character animates at mid rate.
const MID_RATE_MIN_PROJECTED_RADIUS: f32 = 0.04;
/// Continuous-LOD fraction quantization, so index buffers only rebuild on visible budget changes.
const LOD_FRACTION_STEPS: f32 = 32.0;
/// Extra main-camera culling radius (Quake units) covering accessories past the `.mdx` bounds.
const VIEW_CULL_MARGIN: f32 = 16.0;

/// How the main camera sees a character this frame: the skinning budget inputs.
#[derive(Debug, Clone, Copy, PartialEq)]
struct RigView {
    /// Bounding sphere intersects the main camera frustum (not merely a shadow cascade).
    in_main_view: bool,
    /// `RB_ProjectRadius` of the `.mdx` frame bounds (`0.0` = near plane / behind the view).
    projected_radius: f32,
    /// `RB_CalcMDMLod` continuous-LOD fraction (`1.0` = full detail).
    lod_fraction: f32,
}

impl RigView {
    /// No main camera (or no bounds): full rate, full detail.
    const FULL: Self = Self {
        in_main_view: true,
        projected_radius: 0.0,
        lod_fraction: 1.0,
    };

    /// `RB_CalcMDMLod` from a projected radius with `r_lodscale` / `r_lodbias`.
    fn from_projection(
        in_main_view: bool,
        projected_radius: f32,
        mesh: &MdmModel,
        lod: &ModelLodSettings,
    ) -> Self {
        Self {
            in_main_view,
            projected_radius,
            lod_fraction: mesh.lod_fraction(projected_radius, lod.lod_scale, lod.lod_bias as f32),
        }
    }

    /// `backlerp` buckets per animation frame: full rate when large on screen, coarser when
    /// small or only casting a shadow into view.
    fn backlerp_steps(self) -> u16 {
        if !self.in_main_view {
            SHADOW_ONLY_BACKLERP_STEPS
        } else if self.projected_radius == 0.0
            || self.projected_radius >= FULL_RATE_MIN_PROJECTED_RADIUS
        {
            FULL_RATE_BACKLERP_STEPS
        } else if self.projected_radius >= MID_RATE_MIN_PROJECTED_RADIUS {
            MID_RATE_BACKLERP_STEPS
        } else {
            LOW_RATE_BACKLERP_STEPS
        }
    }

    /// Quantized continuous-LOD fraction (`0..=LOD_FRACTION_STEPS`).
    fn lod_q(self) -> u8 {
        (self.lod_fraction.clamp(0.0, 1.0) * LOD_FRACTION_STEPS).round() as u8
    }
}

/// The main (non-portal, non-multiview) camera used for character culling and LOD.
struct MainCameraView<'a> {
    position: Vec3,
    forward: Vec3,
    /// Projection `[5]` (`1 / tan(fov_y / 2)`).
    proj_y: f32,
    frustum: &'a Frustum,
}

impl<'a> MainCameraView<'a> {
    fn new((gt, projection, frustum): (&GlobalTransform, &Projection, &'a Frustum)) -> Self {
        Self {
            position: gt.translation(),
            forward: *gt.forward(),
            proj_y: match projection {
                Projection::Perspective(p) => 1.0 / (p.fov * 0.5).tan().max(1e-4),
                _ => 1.0,
            },
            frustum,
        }
    }

    /// Returns `true` if a Bevy-space bounding sphere intersects the main camera frustum.
    fn in_frustum(&self, center: Vec3, radius: f32) -> bool {
        let sphere = BoundingSphere {
            center: Vec3A::from(center),
            radius: radius + VIEW_CULL_MARGIN,
        };
        self.frustum.intersects_sphere(&sphere, true)
    }

    /// Rig view for a Bevy-space bounding sphere.
    fn rig_view(
        &self,
        center: Vec3,
        radius: f32,
        mesh: &MdmModel,
        lod: &ModelLodSettings,
    ) -> RigView {
        let in_main_view = self.in_frustum(center, radius);
        let depth = self.forward.dot(center - self.position);
        let projected_radius = project_radius(radius, depth, self.proj_y);
        RigView::from_projection(in_main_view, projected_radius, mesh, lod)
    }
}

/// Selects up to `max_count` closest visible near-field rigs within `max_dist` (Quake units)
/// from `(id, distance_sq)` candidates, writing the winning IDs into `out_selected` without
/// allocating on steady frames (`#376`).
fn select_smooth_near_field<T: Copy + Ord>(
    candidates: &mut Vec<(T, f32)>,
    max_dist: f32,
    max_count: usize,
    out_selected: &mut Vec<T>,
) {
    out_selected.clear();
    if max_count == 0 || !max_dist.is_finite() || max_dist <= 0.0 {
        return;
    }
    let max_dist_sq = max_dist * max_dist;
    candidates.retain(|&(_, d2)| d2.is_finite() && d2 <= max_dist_sq);
    candidates.sort_by(|a, b| a.1.total_cmp(&b.1).then_with(|| a.0.cmp(&b.0)));
    out_selected.extend(candidates.iter().take(max_count).map(|&(id, _)| id));
}

/// `backlerp` bucket (`0..steps`) within the current animation frame.
#[inline]
fn quantize_backlerp(backlerp: f32, steps: u16) -> u16 {
    let bucket = (backlerp.clamp(0.0, 1.0) * f32::from(steps)).floor() as u16;
    bucket.min(steps.saturating_sub(1))
}

/// Pose key for the current lerp frames: identical keys skip pose evaluation, CPU skinning and
/// the GPU vertex re-upload.
#[cfg(test)]
fn character_pose_key(
    legs: &LerpFrame,
    torso: &LerpFrame,
    torso_offset: glam::Vec3,
    view: RigView,
) -> CharacterPoseKey {
    character_pose_key_with_smooth(legs, torso, torso_offset, view, false)
}

/// Pose key for the current lerp frames, optionally enabling fine sub-frame `backlerp` resolution
/// ([`SMOOTH_BACKLERP_STEPS`]) for budgeted visible near-field characters (`r_expSmoothAnimations`,
/// #376).
fn character_pose_key_with_smooth(
    legs: &LerpFrame,
    torso: &LerpFrame,
    torso_offset: glam::Vec3,
    view: RigView,
    smooth: bool,
) -> CharacterPoseKey {
    let steps = if smooth && view.in_main_view {
        SMOOTH_BACKLERP_STEPS
    } else {
        view.backlerp_steps()
    };
    // Visible near/mid rigs aim in 1/16 degree steps, distant visible rigs in 1/4 degree steps,
    // and shadow-cascade-only rigs in whole degrees.
    let angle_div = if steps >= MID_RATE_BACKLERP_STEPS {
        1
    } else if steps >= LOW_RATE_BACKLERP_STEPS {
        4
    } else {
        16
    };
    let angle_q = |deg: f32| quantize_angle(deg) / angle_div;
    // When old and new frames are identical (e.g. a held pose or finished death animation),
    // `backlerp` has no effect on the evaluated skeleton; fold to 0 so static poses never reskin.
    let legs_same = legs.old_frame == legs.frame && legs.old_frame_model == legs.frame_model;
    let torso_same = torso.old_frame == torso.frame && torso.old_frame_model == torso.frame_model;
    CharacterPoseKey {
        legs_old_model: legs.old_frame_model,
        legs_old: legs.old_frame,
        legs_model: legs.frame_model,
        legs_frame: legs.frame,
        legs_backlerp_q: if legs_same {
            0
        } else {
            quantize_backlerp(legs.backlerp, steps)
        },
        torso_old_model: torso.old_frame_model,
        torso_old: torso.old_frame,
        torso_model: torso.frame_model,
        torso_frame: torso.frame,
        torso_backlerp_q: if torso_same {
            0
        } else {
            quantize_backlerp(torso.backlerp, steps)
        },
        backlerp_steps: steps,
        lod_q: view.lod_q(),
        torso_pitch_q: angle_q(torso_offset.x),
        torso_yaw_q: angle_q(torso_offset.y),
        torso_roll_q: angle_q(torso_offset.z),
    }
}

/// One CPU-skinned `.mdm` surface of a rig.
#[derive(Debug, Clone)]
struct RigSurface {
    /// Surface index in the character `.mdm`.
    index: usize,
    /// Spawned mesh entity.
    entity: Entity,
    /// Per-rig skinned mesh.
    mesh: Handle<Mesh>,
    /// Continuous-LOD vertex count currently encoded in the mesh's index buffer.
    lod_verts: usize,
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
    /// The Santa hat worn instead of the `ACC_HAT` (#22); a headshot knocks this one off.
    pub seasonal_hat: Option<SeasonalHatPiece>,
    surfaces: Vec<RigSurface>,
    attachments: Vec<RigAttachment>,
    /// `EF_HEADSHOT` state the hat / rank attachments were last shown for.
    last_headshot: Option<bool>,
    head_mouth: Option<TagPose>,
    head_tag_idx: Option<usize>,
    weapon_tag_idx: Option<usize>,
    weapon_tag2_idx: Option<usize>,
    /// Pre-resolved `.mdm` tag indices for [`GIB_TAG_NAMES`].
    gib_tag_indices: [Option<usize>; 9],
    last_pose: Option<CharacterPoseKey>,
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

/// Shader path for a player's 3D rank badge accessory (`AccessoryKind::Rank`, `rankicons[rank]`).
/// Returns `None` for rank 0 (privates wear no insignia).
#[must_use]
pub fn rank_badge_shader(rank: u8) -> Option<String> {
    rank_icon_path(rank)
}

/// Spawns an attachment node under `pivot` with shared template materials; lit parts follow
/// the lightgrid sampled once at the character root (#206). Only the head casts shadows: rank
/// badges and `md3_*` accessories are too small to matter in the shadow cascades (#213).
#[allow(clippy::too_many_arguments)]
fn spawn_attachment(
    commands: &mut Commands,
    pivot: Entity,
    parts: Vec<(Handle<Mesh>, ModelMaterial)>,
    kind: AttachKind,
    shadow_caster: bool,
    headshot_hides: bool,
    ctx: &Q3ModelAssetCtx<'_>,
    out: &mut Vec<RigAttachment>,
) {
    spawn_attachment_at(
        commands,
        pivot,
        parts,
        Transform::IDENTITY,
        kind,
        shadow_caster,
        headshot_hides,
        ctx,
        out,
    );
}

/// [`spawn_attachment`] with every part placed at `local` inside the attachment node.
#[allow(clippy::too_many_arguments)]
fn spawn_attachment_at(
    commands: &mut Commands,
    pivot: Entity,
    parts: Vec<(Handle<Mesh>, ModelMaterial)>,
    local: Transform,
    kind: AttachKind,
    shadow_caster: bool,
    headshot_hides: bool,
    ctx: &Q3ModelAssetCtx<'_>,
    out: &mut Vec<RigAttachment>,
) {
    if parts.is_empty() {
        return;
    }
    let entity = commands
        .spawn((Transform::IDENTITY, Visibility::Inherited, ChildOf(pivot)))
        .id();
    for (mesh, material) in parts {
        let lit = material.receives_lightgrid(ctx.materials, ctx.q3_materials);
        material.spawn_lightgrid_child(commands, mesh, local, entity, shadow_caster, lit);
    }
    out.push(RigAttachment {
        entity,
        kind,
        headshot_hides,
    });
}

/// Shared per-team material of the player capsule drawn when a character cannot be loaded
/// (`team_key` e.g. `"axis"`): one cached [`plain_model_material`] per team (#206), lit by a
/// [`LightgridLit`] on the capsule (or its root) like every other model surface.
pub fn player_capsule_material(
    ctx: &mut Q3ModelAssetCtx<'_>,
    team_key: &str,
    base_color: Color,
) -> ModelMaterial {
    plain_model_material(
        ctx,
        &format!("*player_capsule/{team_key}"),
        StandardMaterial {
            base_color,
            perceptual_roughness: 0.8,
            ..default()
        },
    )
}

/// Shared lightgrid-lit material of the seasonal Santa hat (#22).
fn santa_hat_material(
    ctx: &mut Q3ModelAssetCtx<'_>,
    texture: Option<Handle<Image>>,
) -> ModelMaterial {
    plain_model_material(
        ctx,
        SANTA_HAT_MATERIAL_KEY,
        StandardMaterial {
            base_color: if texture.is_some() {
                Color::WHITE
            } else {
                Color::srgb(0.75, 0.05, 0.06)
            },
            base_color_texture: texture,
            perceptual_roughness: 0.9,
            double_sided: true,
            cull_mode: None,
            ..default()
        },
    )
}

/// Ensures a character surface material (body `.mdm`, head `.md3`, accessories, rank badge) is
/// dynamically lit and eligible for BSP lightgrid modulation (#318).
///
/// Scripted model shaders that omit `rgbGen` (or declare `rgbGen identity` / `blendFunc blend`
/// without `rgbGen lightingDiffuse`, e.g. character skins or rank badges) are otherwise classified
/// as fullbright/unlit by `lighting_model`, which skips `LightgridTemplate` and leaves characters
/// glowing flat/unlit. Additive and explicitly emissive surfaces stay unlit.
fn ensure_character_material_lit(
    material: &ModelMaterial,
    std_mats: &mut Assets<StandardMaterial>,
    q3_mats: &mut Assets<Q3EnhancedMaterial>,
    classic: bool,
) {
    match material {
        ModelMaterial::Standard(h) => {
            if let Some(mat) = std_mats.get(h)
                && mat.alpha_mode != AlphaMode::Add
            {
                let target_reflectance = if classic {
                    0.0
                } else {
                    mat.reflectance.min(0.35)
                };
                if (mat.unlit || (mat.reflectance - target_reflectance).abs() > 1e-4)
                    && let Some(mut mat) = std_mats.get_mut(h)
                {
                    mat.unlit = false;
                    mat.reflectance = target_reflectance;
                }
            }
        }
        ModelMaterial::Enhanced(h) => {
            if let Some(mat) = q3_mats.get(h) {
                let flags = mat.extension.params.flags;
                let additive_or_emissive =
                    mat.base.alpha_mode == AlphaMode::Add || (flags & Q3_FLAG_IS_EMISSIVE) != 0;
                let non_lit_flags = Q3_FLAG_FULLBRIGHT
                    | Q3_FLAG_VERTEX_LIGHT
                    | Q3_FLAG_BAKED_LIGHT
                    | Q3_FLAG_ET_GAMMA_LIGHT;
                let needs_lit_fix =
                    !additive_or_emissive && (mat.base.unlit || (flags & non_lit_flags) != 0);
                let meta = mat.extension.params.exp_info.z;
                let missing_dyn = (meta & Q3_META_IS_DYNAMIC_MODEL) == 0;
                let has_pom = (meta & Q3_META_ALLOW_POM) != 0;
                let is_glass_or_water = (flags & (Q3_FLAG_IS_WATER | Q3_FLAG_IS_GLASS)) != 0;
                let target_reflectance = if classic {
                    0.0
                } else {
                    mat.base.reflectance.min(0.35)
                };
                let needs_reflectance_fix = !additive_or_emissive
                    && !is_glass_or_water
                    && (mat.base.reflectance - target_reflectance).abs() > 1e-4;
                if (needs_lit_fix || missing_dyn || has_pom || needs_reflectance_fix)
                    && let Some(mut mat) = q3_mats.get_mut(h)
                {
                    mat.extension.params.exp_info.z |= Q3_META_IS_DYNAMIC_MODEL;
                    mat.extension.params.exp_info.z &= !Q3_META_ALLOW_POM;
                    if needs_lit_fix {
                        mat.base.unlit = false;
                        mat.extension.params.flags &= !non_lit_flags;
                    }
                    if needs_reflectance_fix {
                        mat.base.reflectance = target_reflectance;
                    }
                }
            }
        }
    }
}

/// Resolves a character surface shader through [`model_material_q3`] and normalises it for
/// dynamic lightgrid lighting.
fn character_surface_material(
    ctx: &mut Q3ModelAssetCtx<'_>,
    shader: &str,
) -> Option<ModelMaterial> {
    let material = model_material_q3(ctx, shader)?;
    let classic = ctx.settings.preset == VisualPreset::Classic;
    ensure_character_material_lit(&material, ctx.materials, ctx.q3_materials, classic);
    Some(material)
}

/// Pair shared frame-0 MD3 meshes from `cache` with shared template materials (using `skin`).
fn cached_md3_parts(
    model: &etgold_models::Md3Model,
    skin: Option<&etgold_models::SkinMapping>,
    cache: &mut CharacterCache,
    ctx: &mut Q3ModelAssetCtx<'_>,
) -> Vec<(Handle<Mesh>, ModelMaterial)> {
    let shared_meshes: Vec<(usize, Handle<Mesh>)> =
        cache.static_md3_meshes(model, ctx.meshes).to_vec();
    let mut parts = Vec::with_capacity(shared_meshes.len());
    for (idx, mesh) in shared_meshes {
        let Some(material) = model
            .resolve_shader(idx, skin)
            .and_then(|shader| character_surface_material(ctx, shader))
        else {
            continue;
        };
        parts.push((mesh, material));
    }
    parts
}

/// Build shared frame-0 meshes + shared template materials for an `AccessoryKind::Rank` badge.
fn rank_accessory_parts(
    model: &etgold_models::Md3Model,
    rank_shader: &str,
    cache: &mut CharacterCache,
    ctx: &mut Q3ModelAssetCtx<'_>,
) -> Vec<(Handle<Mesh>, ModelMaterial)> {
    let shared_meshes: Vec<(usize, Handle<Mesh>)> =
        cache.static_md3_meshes(model, ctx.meshes).to_vec();
    let mut parts = Vec::with_capacity(shared_meshes.len());
    for (_, mesh) in shared_meshes {
        let Some(material) = character_surface_material(ctx, rank_shader) else {
            continue;
        };
        parts.push((mesh, material));
    }
    parts
}

/// Spawn a skeletal character for `char_path` under `root` and insert [`CharacterAnimState`] +
/// [`CharacterRig`] on `root`. Returns `false` (spawning nothing) when the character cannot be
/// loaded, so the caller can keep its placeholder.
///
/// `undressed` (`ET_CORPSE` with `time2 == 1`) draws the `.char`'s `undressedCorpseModel` /
/// skin without any `md3_*` accessory ("looted corpses dont have any accessories").
#[allow(clippy::too_many_arguments)]
pub fn spawn_player_character(
    commands: &mut Commands,
    ctx: &mut Q3ModelAssetCtx<'_>,
    cache: &mut CharacterCache,
    root: Entity,
    char_path: &str,
    client_num: i32,
    rank: u8,
    undressed: bool,
) -> bool {
    let Some(vfs) = ctx.vfs else {
        return false;
    };
    let Some(character) = cache.get_or_load(vfs, char_path) else {
        return false;
    };
    let Some(skeleton) = character.reference_skeleton() else {
        return false;
    };
    let Ok(pose) = skeleton.evaluate_pose(0, 0, 0.0, 0, 0, 0.0, glam::Vec3::ZERO) else {
        return false;
    };

    let pivot = commands
        .spawn((
            Name::new("CharacterPivot"),
            Transform::IDENTITY,
            Visibility::Inherited,
            ChildOf(root),
        ))
        .id();

    let undressed = undressed && character.undressed_corpse.is_some();
    let (body_mesh, body_skin) = match &character.undressed_corpse {
        Some((mesh, skin)) if undressed => (mesh, skin.as_ref()),
        _ => (&character.mesh, character.skin.as_ref()),
    };
    let mut surfaces = Vec::new();
    for (idx, surface) in body_mesh.surfaces.iter().enumerate() {
        let shader = body_skin
            .and_then(|s| s.get(&surface.name))
            .unwrap_or(surface.shader.as_str());
        let Some(material) = character_surface_material(ctx, shader) else {
            continue;
        };
        let Ok(eval) = skin_surface(surface, &pose) else {
            continue;
        };
        let mesh = ctx.meshes.add(evaluated_mesh_to_bevy_mesh(&eval));
        let lit = material.receives_lightgrid(ctx.materials, ctx.q3_materials);
        let surface_entity = material.spawn_lightgrid_child(
            commands,
            mesh.clone(),
            Transform::IDENTITY,
            pivot,
            true,
            lit,
        );
        // Skinned MDM surfaces mutate in place every animated pose; attach a generous static
        // bounding box + `NoAutoAabb` so Bevy doesn't recompute AABBs on every skinning upload.
        commands.entity(surface_entity).insert((
            bevy::camera::primitives::Aabb::from_min_max(
                Vec3::new(-48.0, -48.0, -48.0),
                Vec3::new(48.0, 64.0, 48.0),
            ),
            bevy::camera::visibility::NoAutoAabb,
        ));
        surfaces.push(RigSurface {
            index: idx,
            entity: surface_entity,
            mesh,
            lod_verts: surface.vertices.len(),
        });
    }
    if surfaces.is_empty() {
        commands.entity(pivot).despawn();
        return false;
    }

    let mut attachments = Vec::new();
    let mut head_mouth = None;
    if let Some((head, head_skin)) = &character.head {
        head_mouth = head.interpolate_tag_pose("tag_mouth", 0, 0, 0.0);
        let parts = cached_md3_parts(head, head_skin.as_ref(), cache, ctx);
        spawn_attachment(
            commands,
            pivot,
            parts,
            AttachKind::Head,
            true,
            false,
            ctx,
            &mut attachments,
        );
    }
    let accessories: &[etgold_models::CharacterAccessory] = if undressed {
        &[]
    } else {
        &character.accessories
    };
    // The Santa hat (#22) and its fit to this character's `ACC_HAT`; while worn, the helmet's
    // rank badge is hidden (it would float above the hat).
    let santa = cache
        .seasonal_hat
        .clone()
        .filter(|_| head_mouth.is_some())
        .and_then(|hat| {
            let helmet = accessories.iter().find(|a| a.kind == AccessoryKind::Hat)?;
            Some((hat, hat_fit_transform(&helmet.model)?))
        });
    let mut seasonal_hat = None;
    for acc in accessories {
        if acc.kind == AccessoryKind::Rank && santa.is_some() {
            continue;
        }
        if acc.kind == AccessoryKind::Hat
            && let Some((hat, fit)) = santa.clone()
        {
            let material = santa_hat_material(ctx, hat.texture.clone());
            let lit = material.receives_lightgrid(ctx.materials, ctx.q3_materials);
            seasonal_hat = Some(SeasonalHatPiece {
                mesh: hat.mesh.clone(),
                material: material.clone(),
                scale: fit.scale,
                lit,
            });
            spawn_attachment_at(
                commands,
                pivot,
                vec![(hat.mesh, material)],
                fit,
                AttachKind::HeadAccessory,
                false,
                true,
                ctx,
                &mut attachments,
            );
            continue;
        }
        // `ACC_HAT` / `ACC_RANK` are skipped once `EF_HEADSHOT` knocked the helmet off.
        let headshot_hides = matches!(acc.kind, AccessoryKind::Hat | AccessoryKind::Rank);
        if acc.kind == AccessoryKind::Rank {
            let Some(shader) = rank_badge_shader(rank) else {
                continue;
            };
            let kind = if head_mouth.is_some() {
                AttachKind::HeadAccessory
            } else {
                AttachKind::Head
            };
            let parts = rank_accessory_parts(&acc.model, &shader, cache, ctx);
            spawn_attachment(
                commands,
                pivot,
                parts,
                kind,
                false,
                headshot_hides,
                ctx,
                &mut attachments,
            );
            continue;
        }
        let kind = if acc.kind.on_head() {
            if head_mouth.is_none() {
                continue;
            }
            AttachKind::HeadAccessory
        } else {
            let Some(tag_idx) = character.find_tag_index(acc.kind.tag()) else {
                continue;
            };
            AttachKind::Body(tag_idx)
        };
        let parts = cached_md3_parts(&acc.model, acc.skin.as_ref(), cache, ctx);
        spawn_attachment(
            commands,
            pivot,
            parts,
            kind,
            false,
            headshot_hides,
            ctx,
            &mut attachments,
        );
    }

    let weapon_slot = commands
        .spawn((
            Name::new("tag_weapon"),
            Transform::IDENTITY,
            Visibility::Inherited,
            ChildOf(pivot),
        ))
        .id();
    let weapon_slot2 = commands
        .spawn((
            Name::new("tag_weapon2"),
            Transform::IDENTITY,
            Visibility::Inherited,
            ChildOf(pivot),
        ))
        .id();

    let head_tag_idx = body_mesh.find_tag_index("tag_head");
    let weapon_tag_idx = body_mesh.find_tag_index("tag_weapon");
    let weapon_tag2_idx = body_mesh.find_tag_index("tag_weapon2");
    let gib_tag_indices = GIB_TAG_NAMES.map(|name| body_mesh.find_tag_index(name));
    let last_gib_tags =
        gib_tag_indices.map(|idx| idx.and_then(|i| body_mesh.evaluate_tag_pose_by_index(i, &pose)));
    let last_head_tag_base =
        head_tag_idx.and_then(|idx| body_mesh.evaluate_tag_pose_by_index(idx, &pose));

    commands.entity(root).insert((
        // One lightgrid sample per character, shared by every lit surface and attachment.
        LightgridLit::new(),
        CharacterAnimState::new(char_path, client_num),
        CharacterRig {
            character,
            pivot,
            weapon_slot,
            weapon_slot2,
            undressed,
            seasonal_hat,
            surfaces,
            attachments,
            last_headshot: None,
            head_mouth,
            head_tag_idx,
            weapon_tag_idx,
            weapon_tag2_idx,
            gib_tag_indices,
            last_pose: None,
            last_head_tag_base,
            last_gib_tags,
            last_legs_axis: glam::Mat3::IDENTITY,
            last_legs_angles_q: None,
            last_head_rel: glam::Vec3::ZERO,
            last_head_rel_q: None,
        },
    ));
    true
}

/// Client number of preview rigs: matches no server entity (muzzle anchors, shooters).
pub const PREVIEW_CLIENT_NUM: i32 = -1;

/// `BG_AnimScriptAnimation(ANIM_MT_IDLE)` for a standing body holding `weapon`:
/// `(legs, torso)` animation indices (`0` when the script has none).
#[must_use]
pub fn preview_idle_animations(character: &LoadedCharacter, weapon: i32) -> (i32, i32) {
    let Some(script) = &character.script else {
        return (0, 0);
    };
    let mut conds = AnimConditions::default();
    conds.set(cond::WEAPON, weapon);
    let Some(command) = script.script_animation(&conds, 0, movetype::IDLE, 0) else {
        return (0, 0);
    };
    let (mut legs, mut torso) = (0, 0);
    for part in command.parts.iter().flatten() {
        let index = i32::try_from(part.anim_index).unwrap_or(0);
        match part.body_part {
            BodyPart::Legs => legs = index,
            BodyPart::Torso => torso = index,
            BodyPart::Both => (legs, torso) = (index, index),
        }
    }
    (legs, torso)
}

/// Spawns an idle preview body (`CG_DrawPlayer`-style limbo character, #297) for `char_path`
/// under `root`, holding `weapon` in `team`'s uniform. It is lit by the preview's own lights
/// (no lightgrid sample) and skinned as [`CharacterPreview`]. Returns `false` when the
/// character cannot be loaded.
#[allow(clippy::too_many_arguments)]
pub fn spawn_character_preview(
    commands: &mut Commands,
    ctx: &mut Q3ModelAssetCtx<'_>,
    cache: &mut CharacterCache,
    root: Entity,
    char_path: &str,
    rank: u8,
    team: i32,
    weapon: i32,
) -> bool {
    if !spawn_player_character(
        commands,
        ctx,
        cache,
        root,
        char_path,
        PREVIEW_CLIENT_NUM,
        rank,
        false,
    ) {
        return false;
    }
    let (legs, torso) = ctx
        .vfs
        .and_then(|vfs| cache.get_or_load(vfs, char_path))
        .map_or((0, 0), |c| preview_idle_animations(&c, weapon));
    let mut state = CharacterAnimState::new(char_path, PREVIEW_CLIENT_NUM);
    state.set_entity_state(
        legs,
        torso,
        glam::Vec3::ZERO,
        0.0,
        0,
        weapon,
        glam::Vec3::ZERO,
    );
    state.set_presentation(team, false, LeanInput::None);
    commands
        .entity(root)
        .insert((state, CharacterPreview))
        .remove::<LightgridLit>();
    true
}

/// Reusable scratch buffers for zero-allocation skeletal pose evaluation and CPU skinning.
pub struct CharacterSkinScratch {
    pose: SkeletonPose,
    positions: Vec<glam::Vec3>,
    normals: Vec<glam::Vec3>,
    /// `(cg.time, sub_ms)` of the previous live frame (`cg.frametime` source with sub-ms
    /// precision).
    last_cg_time: Option<(i32, f32)>,
    /// Reusable near-field smooth-animation candidate buffer (#376).
    smooth_candidates: Vec<(Entity, f32)>,
    /// Winning closest visible near-field rig entities (at most [`MAX_SMOOTH_ANIM_CHARACTERS`]).
    smooth_selected: Vec<Entity>,
}

impl Default for CharacterSkinScratch {
    fn default() -> Self {
        Self {
            pose: SkeletonPose {
                bone_matrices: Vec::new(),
            },
            positions: Vec::new(),
            normals: Vec::new(),
            last_cg_time: None,
            smooth_candidates: Vec::new(),
            smooth_selected: Vec::new(),
        }
    }
}

/// Advance animations, skin meshes and place attachments for every visible [`CharacterRig`].
///
/// Pose evaluation, CPU skinning and the mesh re-upload only run when the rig's
/// [`CharacterPoseKey`] changes; the key's `backlerp` resolution and the skinned continuous-LOD
/// vertex prefix come from the main camera (shadow-cascade-only rigs update at reduced rate).
/// By default, up to [`MAX_SMOOTH_ANIM_CHARACTERS`] closest visible near-field characters within
/// [`SMOOTH_ANIM_MAX_DIST`] use continuous sub-frame `backlerp` interpolation
/// ([`SMOOTH_BACKLERP_STEPS`]), while distant visible rigs use smooth high-cadence buckets and
/// off-screen shadow casters stay on the reduced shadow cadence. Enabling Visual Lab
/// `r_expSmoothAnimations` lifts the distance and count cap for all visible main-view rigs (#376).
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
pub fn animate_characters_system(
    time: Res<Time>,
    frame: Option<Res<LiveFrame>>,
    cvars: Option<Res<CvarStore>>,
    lod_settings: Option<Res<ModelLodSettings>>,
    cached_vl: Option<Res<super::visual_lab::CachedEffectiveVisualLab>>,
    session: Option<Res<crate::bridge::ClientGameSession>>,
    mut meshes: ResMut<Assets<Mesh>>,
    mut rigs: Query<(
        Entity,
        &mut CharacterAnimState,
        &mut CharacterRig,
        Option<&InheritedVisibility>,
        Option<&GlobalTransform>,
        Option<&Transform>,
        Has<CharacterPreview>,
    )>,
    cameras: Query<
        (&GlobalTransform, &Projection, &Frustum),
        (
            With<Camera3d>,
            Without<SkyPortalCamera>,
            Without<MultiviewCamera>,
        ),
    >,
    view_vis: Query<&ViewVisibility>,
    mut transforms: Query<&mut Transform, Without<CharacterRig>>,
    mut visibilities: Query<&mut Visibility, Without<CharacterRig>>,
    mut scratch: Local<CharacterSkinScratch>,
) {
    let scratch = &mut *scratch;
    // `cg.time` / `cg.frametime` with sub-millisecond fractional carry: live and demo bodies
    // follow the cgame clock (pause and `timescale` included); only cgame-less previews run on
    // the wall clock.
    let (now_ms, now_sub_ms, frametime_ms) = match frame.as_deref().filter(|f| f.active) {
        Some(f) => {
            let now = f.cg_time_ms;
            let sub = if f.cg_time_sub_ms.is_finite() {
                f.cg_time_sub_ms.clamp(0.0, 0.9999)
            } else {
                0.0
            };
            let dt = scratch.last_cg_time.map_or(0.0, |(last_ms, last_sub)| {
                ((i64::from(now) - i64::from(last_ms)) as f32 + (sub - last_sub)).max(0.0)
            });
            scratch.last_cg_time = Some((now, sub));
            (now, sub, dt)
        }
        None => {
            scratch.last_cg_time = None;
            let dt_sec = crate::vfx::clamp_visual_dt(time.delta_secs());
            let elapsed_ms = time.elapsed_secs_f64() * 1000.0;
            let whole = elapsed_ms.floor() as i32;
            let sub = (elapsed_ms - elapsed_ms.floor()).clamp(0.0, 0.9999) as f32;
            (whole, sub, dt_sec * 1000.0)
        }
    };
    let swing_speed = cvars
        .as_deref()
        .and_then(|c| c.0.get_f32("cg_swingSpeed"))
        .unwrap_or(DEFAULT_SWING_SPEED);
    let lod_settings = lod_settings.as_deref().copied().unwrap_or_default();
    let smooth_animations = cached_vl.as_deref().is_some_and(|c| c.0.smooth_animations);
    let camera = cameras.iter().next().map(MainCameraView::new);
    let ragdoll_enabled = cvars
        .as_deref()
        .and_then(|c| c.0.get_bool(RAGDOLL_CVAR))
        .unwrap_or(true);
    let clip = session.as_deref().and_then(|s| s.link.clipmap.as_deref());

    // Select up to `MAX_SMOOTH_ANIM_CHARACTERS` closest visible near-field rigs within
    // `SMOOTH_ANIM_MAX_DIST` for continuous sub-frame skinning by default. When Visual Lab
    // `r_expSmoothAnimations` is enabled, every visible main-view character upgrades to
    // continuous sub-frame skinning without a distance or count cap (#376).
    scratch.smooth_selected.clear();
    if !smooth_animations && let Some(cam) = &camera {
        scratch.smooth_candidates.clear();
        for (entity, state, rig, inh_vis, root_transform, _, preview) in rigs.iter() {
            if preview || inh_vis.is_some_and(|v| !v.get()) {
                continue;
            }
            if rig.last_pose.is_some()
                && !rig.surfaces.is_empty()
                && rig
                    .surfaces
                    .iter()
                    .all(|surface| view_vis.get(surface.entity).is_ok_and(|v| !v.get()))
            {
                continue;
            }
            let (Some(root), Some((local_origin, radius))) =
                (root_transform, rig.character.frame_bounds(&state.legs))
            else {
                continue;
            };
            let center = root.translation() + et_to_bevy_pos(local_origin);
            let dist_sq = (center - cam.position).length_squared();
            if dist_sq <= SMOOTH_ANIM_MAX_DIST * SMOOTH_ANIM_MAX_DIST
                && cam.in_frustum(center, radius)
            {
                scratch.smooth_candidates.push((entity, dist_sq));
            }
        }
        select_smooth_near_field(
            &mut scratch.smooth_candidates,
            SMOOTH_ANIM_MAX_DIST,
            MAX_SMOOTH_ANIM_CHARACTERS,
            &mut scratch.smooth_selected,
        );
    }

    for (entity, mut state, mut rig, inh_vis, root_transform, root_local, preview) in &mut rigs {
        if inh_vis.is_some_and(|v| !v.get()) {
            continue;
        }
        // Skip characters no view (main camera or shadow cascade) sees after their initial pose
        // has been evaluated at least once.
        if !preview
            && rig.last_pose.is_some()
            && !rig.surfaces.is_empty()
            && rig
                .surfaces
                .iter()
                .all(|surface| view_vis.get(surface.entity).is_ok_and(|v| !v.get()))
        {
            continue;
        }

        let state = &mut *state;
        let rig = &mut *rig;
        let ch = &*rig.character;
        let anims = &ch.animations;

        // `CG_Player`: `ACC_HAT` / `ACC_RANK` are not drawn after a head shot.
        let headshot = state.e_flags & EF_HEADSHOT != 0;
        if rig.last_headshot != Some(headshot) {
            for attachment in rig.attachments.iter().filter(|a| a.headshot_hides) {
                if let Ok(mut vis) = visibilities.get_mut(attachment.entity) {
                    vis.set_if_neq(if headshot {
                        Visibility::Hidden
                    } else {
                        Visibility::Inherited
                    });
                }
            }
            rig.last_headshot = Some(headshot);
        }

        let legs_def = anims.get(state.legs_anim);
        let idle_bits = (1 << movetype::IDLE) | (1 << movetype::IDLECR);
        let idle = legs_def.is_none_or(|a| a.movetype & idle_bits != 0);
        let dead = state.e_flags & EF_DEAD != 0;
        // The live-entity root carries exactly the entity origin (ET Z-up once converted back).
        let body_origin = root_local.map(|t| bevy_to_et_pos(t.translation));
        let ragdoll_plan = state.ragdoll.begin_frame(&RagdollFrame {
            enabled: ragdoll_enabled && !preview && !state.corpse && body_origin.is_some(),
            dead,
            on_ground: state.on_ground,
            velocity: state.velocity,
            origin: body_origin.unwrap_or(glam::Vec3::ZERO),
            now_ms,
            frametime_ms,
        });
        let mut view_angles = state.view_angles;
        if state.corpse {
            // `ET_CORPSE`: `headAngles[PITCH] = headAngles[ROLL] = 0`.
            view_angles.x = 0.0;
            view_angles.z = 0.0;
        }
        let input = PlayerAngleInput {
            view_angles,
            move_yaw: state.move_yaw,
            idle,
            strafing: legs_def.is_some_and(|a| a.name.contains("strafe")),
            firing: state.e_flags & EF_FIRING != 0,
            // Dead bodies and tank gunners do not twitch (`EF_DEAD | EF_MOUNTEDTANK`).
            locked: state.e_flags & (EF_DEAD | EF_MOUNTEDTANK) != 0,
            prone: state.e_flags & EF_PRONE != 0,
            swing_speed,
            frametime_ms,
        };
        let (mut legs_angles, mut torso_angles, mut head_angles) = state.angles.update(&input);
        let smoothed_vel = state.update_smoothed_velocity(frametime_ms);
        // Lean towards the direction of travel (standing/crouching locomotion only), then
        // `CG_PredictLean` rolls torso and head.
        if !dead && !state.corpse && state.e_flags & (EF_PRONE | EF_MOUNTEDTANK) == 0 {
            let (travel_pitch, travel_roll) = travel_lean(smoothed_vel, legs_angles.y);
            legs_angles.x += travel_pitch;
            legs_angles.z += travel_roll;
        }
        let lean = state.update_lean_dt(frametime_ms);
        torso_angles.z += lean * 1.25;
        head_angles.z += lean;
        state.legs_yaw = legs_angles.y;
        state.torso_yaw = torso_angles.y;
        state.torso_pitch = torso_angles.x;

        // Local turn shuffle (`CG_PlayerAnimation`: legs yawing -> TURNLEFT / TURNRIGHT).
        let mut legs_anim = state.legs_anim;
        if !dead
            && idle
            && state.angles.legs_yawing != Swing::None
            && let Some(script) = &ch.script
        {
            let mut conds = AnimConditions::default();
            conds.set(cond::WEAPON, state.weapon);
            if state.e_flags & EF_CROUCHING != 0 {
                conds.set(cond::CROUCHING, 1);
            }
            if state.e_flags & EF_ZOOMING != 0 {
                conds.set_bit(cond::GEN_BITFLAG, 0);
            }
            let mt = if state.angles.legs_yawing == Swing::Right {
                movetype::TURNRIGHT
            } else {
                movetype::TURNLEFT
            };
            if let Some(turn) = script.get_animation(&conds, 0, mt, state.client_num) {
                legs_anim = turn as i32;
            }
        }

        // A ragdolling body holds its death fall at the lying-down frame until it has landed,
        // and restarts from a lying frame when the ragdoll hands back.
        let legs_anim = state.ragdoll.anim_input(anims, LerpPart::Legs, legs_anim);
        let torso_anim = state
            .ragdoll
            .anim_input(anims, LerpPart::Torso, state.torso_anim);
        if ragdoll_plan.hand_back {
            super::ragdoll::hand_back(&mut state.legs, anims, legs_anim, LerpPart::Legs, now_ms);
            super::ragdoll::hand_back(&mut state.torso, anims, torso_anim, LerpPart::Torso, now_ms);
        }

        let speed = glam::Vec2::new(smoothed_vel.x, smoothed_vel.y).length();
        // When legs and torso play the same non-locomotion clip (`move_speed == 0`), legs sync to
        // torso — advance torso first so legs lock onto the new keyframe on the same frame
        // instead of stalling for a frame against stale torso state.
        let legs_syncs_to_torso = (legs_anim & !etgold_models::ANIM_TOGGLEBIT)
            == (torso_anim & !etgold_models::ANIM_TOGGLEBIT)
            && anims
                .get(legs_anim)
                .is_some_and(|a| a.move_speed == 0 && (a.flags & ANIMFL_FIRINGANIM) == 0);
        let (legs, torso) = (&mut state.legs, &mut state.torso);
        if legs_syncs_to_torso {
            torso.run_sub_ms(
                anims,
                torso_anim,
                now_ms,
                now_sub_ms,
                LerpPart::Torso,
                Some(speed),
                Some(&*legs),
            );
            legs.run_sub_ms(
                anims,
                legs_anim,
                now_ms,
                now_sub_ms,
                LerpPart::Legs,
                Some(speed),
                Some(&*torso),
            );
        } else {
            legs.run_sub_ms(
                anims,
                legs_anim,
                now_ms,
                now_sub_ms,
                LerpPart::Legs,
                Some(speed),
                Some(&*torso),
            );
            torso.run_sub_ms(
                anims,
                torso_anim,
                now_ms,
                now_sub_ms,
                LerpPart::Torso,
                Some(speed),
                Some(&*legs),
            );
        }

        let torso_offset = glam::Vec3::new(
            angle_subtract(torso_angles.x, legs_angles.x),
            angle_subtract(torso_angles.y, legs_angles.y),
            angle_subtract(torso_angles.z, legs_angles.z),
        );
        let body_mesh = rig_mesh(ch, rig.undressed);
        // `R_MDM`: LOD and culling from `refent->origin + frame->localOrigin`, `frame->radius`.
        let view = match (&camera, root_transform, ch.frame_bounds(&state.legs)) {
            _ if preview => RigView::FULL,
            (Some(camera), Some(root), Some((local_origin, radius))) => camera.rig_view(
                root.translation() + et_to_bevy_pos(local_origin),
                radius,
                body_mesh,
                &lod_settings,
            ),
            _ => RigView::FULL,
        };
        let smooth_rig = preview
            || (view.in_main_view
                && (smooth_animations || scratch.smooth_selected.contains(&entity)));
        let pose_key = character_pose_key_with_smooth(
            &state.legs,
            &state.torso,
            torso_offset,
            view,
            smooth_rig,
        );

        // `AnglesToAxis(legsAngles, legs)`: the whole body hangs under the legs axis.
        let legs_angles_q = [
            quantize_angle_fine(legs_angles.x),
            quantize_angle_fine(legs_angles.y),
            quantize_angle_fine(legs_angles.z),
        ];
        if rig.last_legs_angles_q != Some(legs_angles_q)
            && let Ok(mut pivot) = transforms.get_mut(rig.pivot)
        {
            let legs_axis = angles_to_axis(legs_angles);
            pivot.rotation = et_axis_to_bevy_rotation(legs_axis);
            rig.last_legs_axis = legs_axis;
            rig.last_legs_angles_q = Some(legs_angles_q);
        }

        // A ragdoll moves the bones every frame, outside the pose key.
        let ragdoll_owns = state.ragdoll.owns_pose();
        let pose_changed = ragdoll_owns || rig.last_pose != Some(pose_key);
        if pose_changed {
            if ch
                .evaluate_pose_into(
                    &state.legs,
                    &state.torso,
                    torso_offset,
                    &mut scratch.pose.bone_matrices,
                )
                .is_err()
            {
                continue;
            }
            let ragdoll_live = ragdoll_owns
                && match (ch.reference_skeleton(), body_origin) {
                    (Some(skeleton), Some(origin)) => state.ragdoll.apply(
                        &RagdollPose {
                            bones: &skeleton.bones,
                            origin,
                            axis: rig.last_legs_axis,
                            frametime_ms,
                            seed: (state.client_num as u32).wrapping_mul(31) ^ now_ms as u32,
                            clip,
                        },
                        &mut scratch.pose.bone_matrices,
                    ),
                    _ => {
                        state.ragdoll.cancel();
                        false
                    }
                };
            let lod_fraction = f32::from(pose_key.lod_q) / LOD_FRACTION_STEPS;
            for rig_surface in &mut rig.surfaces {
                let Some(surface) = body_mesh.surfaces.get(rig_surface.index) else {
                    continue;
                };
                // `R_MDM` collapse pass: compute target vertex budget and skin into scratch
                // BEFORE `meshes.get_mut` so a failed skin pass never marks the GPU mesh dirty
                // and triggers a needless vertex/index buffer re-upload (#355).
                let lod_verts = surface.lod_vertex_count(lod_fraction);
                if skin_surface_into(
                    surface,
                    &scratch.pose,
                    Some(lod_verts),
                    &mut scratch.positions,
                    &mut scratch.normals,
                )
                .is_err()
                {
                    continue;
                }
                let Some(mut mesh) = meshes.get_mut(&rig_surface.mesh) else {
                    continue;
                };
                // Rebuild the index buffer only when the continuous-LOD vertex budget moves.
                if lod_verts != rig_surface.lod_verts
                    && let Some(Indices::U32(indices)) = mesh.indices_mut()
                {
                    lod_indices_into(surface, lod_verts, indices);
                    flip_q3_triangle_winding(indices);
                    rig_surface.lod_verts = lod_verts;
                }
                update_bevy_mesh_skinned_prefix_in_place(
                    &mut mesh,
                    &scratch.positions,
                    &scratch.normals,
                );
            }
            rig.last_head_tag_base = rig
                .head_tag_idx
                .and_then(|idx| body_mesh.evaluate_tag_pose_by_index(idx, &scratch.pose));
            for (slot, tag_idx) in rig.last_gib_tags.iter_mut().zip(rig.gib_tag_indices) {
                *slot = tag_idx
                    .and_then(|idx| body_mesh.evaluate_tag_pose_by_index(idx, &scratch.pose));
            }

            // Update body-mounted attachments and held weapon sockets from the fresh pose.
            for attachment in &rig.attachments {
                if let AttachKind::Body(tag_idx) = attachment.kind
                    && let Some(tag) = body_mesh.evaluate_tag_pose_by_index(tag_idx, &scratch.pose)
                    && let Ok(mut transform) = transforms.get_mut(attachment.entity)
                {
                    transform.set_if_neq(tag_pose_to_bevy(&tag));
                }
            }
            for (slot, tag_idx) in [
                (rig.weapon_slot, rig.weapon_tag_idx),
                (rig.weapon_slot2, rig.weapon_tag2_idx),
            ] {
                if let Some(tag_idx) = tag_idx
                    && let Some(tag) = body_mesh.evaluate_tag_pose_by_index(tag_idx, &scratch.pose)
                    && let Ok(mut transform) = transforms.get_mut(slot)
                {
                    transform.set_if_neq(tag_pose_to_bevy(&tag));
                }
            }
            // While ragdolling, forget the key so the next frame re-skins (and so does the first
            // frame after the ragdoll lets go).
            rig.last_pose = (!ragdoll_live).then_some(pose_key);
        }

        // Head: `CG_PositionRotatedEntityOnTag(head, body, "tag_head")` with head angles
        // relative to the torso.
        let head_rel = glam::Vec3::new(
            angle_subtract(head_angles.x, torso_angles.x),
            angle_subtract(head_angles.y, torso_angles.y),
            angle_subtract(head_angles.z, torso_angles.z),
        );
        let head_rel_q = [
            quantize_angle_fine(head_rel.x),
            quantize_angle_fine(head_rel.y),
            quantize_angle_fine(head_rel.z),
        ];
        if pose_changed || rig.last_head_rel_q != Some(head_rel_q) {
            rig.last_head_rel = head_rel;
            rig.last_head_rel_q = Some(head_rel_q);
            let head_tag = rig.last_head_tag_base.map(|tag| {
                tag.compose(&TagPose {
                    origin: glam::Vec3::ZERO,
                    axis: angles_to_axis(head_rel),
                })
            });
            for attachment in &rig.attachments {
                let tag = match attachment.kind {
                    AttachKind::Head => head_tag,
                    AttachKind::HeadAccessory => head_tag
                        .zip(rig.head_mouth)
                        .map(|(head, mouth)| head.compose(&mouth)),
                    AttachKind::Body(_) => continue,
                };
                if let (Some(tag), Ok(mut transform)) = (tag, transforms.get_mut(attachment.entity))
                {
                    transform.set_if_neq(tag_pose_to_bevy(&tag));
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn anim_state_copies_entity_fields() {
        let mut s = CharacterAnimState::new("characters/temperate/axis/soldier.char", 3);
        s.set_entity_state(
            87 | etgold_models::ANIM_TOGGLEBIT,
            175,
            glam::Vec3::new(5.0, 90.0, 0.0),
            45.0,
            EF_CROUCHING,
            34,
            glam::Vec3::new(10.0, 0.0, 0.0),
        );
        assert_eq!(s.legs_anim & !etgold_models::ANIM_TOGGLEBIT, 87);
        assert_eq!(s.torso_anim, 175);
        assert_eq!(s.weapon, 34);
        assert_eq!(s.legs.animation, None);
    }

    #[test]
    fn legacy_lean_bits_ease_in_and_out_like_cg_predict_lean() {
        let mut s = CharacterAnimState::new("characters/temperate/axis/soldier.char", 3);
        s.set_presentation(1, false, LeanInput::Flags(STAT_LEAN_RIGHT));
        s.update_lean(1000);
        // `LEAN_TIME_TO`: full lean (28 units) after 200 ms.
        assert!((s.update_lean(1100) - 14.0).abs() < 0.2, "{}", s.lean);
        assert!((s.update_lean(1300) - LEAN_MAX).abs() < 1e-3);
        // Firing cancels the lean, easing back over `LEAN_TIME_FR`.
        s.e_flags = EF_FIRING;
        s.update_lean(1300);
        assert!((s.update_lean(1450) - 14.0).abs() < 0.2, "{}", s.lean);
        // The local body uses the predicted `leanf`; vanilla remote players have none.
        s.set_presentation(1, false, LeanInput::Offset(-9.0));
        s.e_flags = 0;
        assert!((s.update_lean(2000) + 9.0).abs() < 1e-6);
        s.set_presentation(1, false, LeanInput::None);
        assert_eq!(s.update_lean(2100), 0.0);
    }

    #[test]
    fn travel_lean_pitches_forward_and_rolls_into_strafes() {
        assert_eq!(travel_lean(glam::Vec3::ZERO, 0.0), (0.0, 0.0));
        // Running forward along legs yaw 0 (+X): `legsAngles[PITCH] += 0.05 * speed`.
        let (pitch, roll) = travel_lean(glam::Vec3::new(320.0, 0.0, 0.0), 0.0);
        assert!((pitch - 16.0).abs() < 1e-3 && roll.abs() < 1e-3);
        // Strafing left (+Y): `legsAngles[ROLL] -= 0.05 * speed`.
        let (pitch, roll) = travel_lean(glam::Vec3::new(0.0, 200.0, 0.0), 0.0);
        assert!(pitch.abs() < 1e-3 && (roll + 10.0).abs() < 1e-3);
    }

    #[test]
    fn missing_characters_are_cached_as_failures() {
        let root = std::env::temp_dir().join("etgold_client_empty_vfs");
        std::fs::create_dir_all(root.join("etmain")).unwrap();
        let vfs = etgold_vfs::Vfs::mount(etgold_vfs::VfsConfig::new(&root, "", "etmain")).unwrap();
        let mut cache = CharacterCache::default();
        assert!(cache.get_or_load(&vfs, "characters/none.char").is_none());
        assert!(cache.characters.contains_key("characters/none.char"));
    }

    /// A one-surface `.mdm` with `num_verts` vertices and `min_lod`, for LOD budget tests.
    fn lod_test_mesh(num_verts: usize, min_lod: usize) -> MdmModel {
        let vertex = etgold_models::MdmVertex {
            normal: glam::Vec3::Z,
            uv: [0.0, 0.0],
            first_weight: 0,
            num_weights: 0,
        };
        MdmModel {
            name: "test.mdm".to_owned(),
            lod_scale: 1.0,
            lod_bias: 0.0,
            surfaces: vec![etgold_models::MdmSurface {
                name: "body".to_owned(),
                shader: String::new(),
                shader_index: 0,
                min_lod,
                vertices: vec![vertex; num_verts],
                weights: Vec::new(),
                triangles: Vec::new(),
                collapse_map: Vec::new(),
                bone_references: Vec::new(),
                max_bone_index: None,
            }],
            tags: Vec::new(),
        }
    }

    /// Lerp frames of a looping 20 fps animation at `t_ms` (`backlerp` 1 -> 0 every 50 ms).
    fn lerp_at(t_ms: i32) -> LerpFrame {
        let frame = t_ms / 50;
        LerpFrame {
            frame,
            old_frame: frame - 1,
            backlerp: 1.0 - (t_ms % 50) as f32 / 50.0,
            ..LerpFrame::default()
        }
    }

    #[test]
    fn pose_key_bounds_per_frame_reskins_across_32_characters() {
        const CHARACTERS: usize = 32;
        const FRAMES: u32 = 288; // 2 s at 144 Hz.
        let mesh = lod_test_mesh(1000, 200);
        let lod = ModelLodSettings::default();
        // 8 close-up, 8 mid-distance and 8 distant characters in view, 8 only in a shadow cascade.
        let views: Vec<RigView> = (0..CHARACTERS)
            .map(|i| match i / 8 {
                0 => RigView::from_projection(true, 0.2, &mesh, &lod),
                1 => RigView::from_projection(true, 0.06, &mesh, &lod),
                2 => RigView::from_projection(true, 0.01, &mesh, &lod),
                _ => RigView::from_projection(false, 0.2, &mesh, &lod),
            })
            .collect();
        let mut last_keys = [None; CHARACTERS];
        let mut last_exact = [None; CHARACTERS];
        let mut reskins = [0u32; CHARACTERS];
        let mut exact_reskins = 0u32;
        for frame in 0..FRAMES {
            for (i, view) in views.iter().enumerate() {
                // Staggered animation phase per character.
                let t_ms = (frame * 1000 / 144) as i32 + i as i32 * 7;
                let lerp = lerp_at(t_ms);
                let key = character_pose_key(&lerp, &lerp, glam::Vec3::ZERO, *view);
                if last_keys[i] != Some(key) {
                    last_keys[i] = Some(key);
                    reskins[i] += 1;
                }
                let exact = (lerp.frame, lerp.backlerp.to_bits());
                if last_exact[i] != Some(exact) {
                    last_exact[i] = Some(exact);
                    exact_reskins += 1;
                }
            }
        }
        // An unquantized `backlerp` key re-skins and re-uploads every character every frame.
        assert!(exact_reskins >= 31 * FRAMES, "{exact_reskins}");
        // Visible main-view characters animate smoothly across 144 Hz displays (near 320 Hz,
        // mid 240 Hz, far 160 Hz at 20 fps anim)...
        for &n in &reskins[..24] {
            assert!(n >= FRAMES * 5 / 6, "visible main-view: {n}");
        }
        // ...while off-screen shadow-cascade-only rigs stay bounded at ~80 Hz (4 substeps x 20 fps
        // = ~160 updates in 288 frames).
        for &n in &reskins[24..] {
            assert!(
                (FRAMES / 2..=FRAMES * 2 / 3).contains(&n),
                "shadow-only: {n}"
            );
        }
    }

    #[test]
    fn continuous_lod_and_update_rate_follow_projected_radius() {
        let mesh = lod_test_mesh(1000, 200);
        let surface = &mesh.surfaces[0];
        let lod = ModelLodSettings::default();
        let mut prev_verts = usize::MAX;
        let mut prev_steps = u16::MAX;
        for dist in [64.0, 256.0, 512.0, 1024.0, 2048.0, 4096.0, 8192.0] {
            let pr = project_radius(36.0, dist, 1.7);
            let view = RigView::from_projection(true, pr, &mesh, &lod);
            let verts = surface.lod_vertex_count(f32::from(view.lod_q()) / LOD_FRACTION_STEPS);
            let steps = view.backlerp_steps();
            assert!((200..=1000).contains(&verts), "{dist}: {verts}");
            assert!(verts <= prev_verts, "LOD must not increase with distance");
            assert!(
                steps <= prev_steps,
                "update rate must not increase with distance"
            );
            prev_verts = verts;
            prev_steps = steps;
        }
        let pr = project_radius(36.0, 64.0, 1.7);
        let near = RigView::from_projection(true, pr, &mesh, &lod);
        assert_eq!(near.lod_q(), 32);
        assert_eq!(near.backlerp_steps(), FULL_RATE_BACKLERP_STEPS);
        // Distant characters bottom out at the surface's `min_lod` and the lowest visible rate.
        assert_eq!(prev_verts, 200);
        assert_eq!(prev_steps, LOW_RATE_BACKLERP_STEPS);
        // Near-plane intersection (projected radius 0) and no camera are full detail.
        assert_eq!(RigView::from_projection(true, 0.0, &mesh, &lod).lod_q(), 32);
        assert_eq!(RigView::FULL.lod_q(), 32);
        assert_eq!(RigView::FULL.backlerp_steps(), FULL_RATE_BACKLERP_STEPS);
        // Shadow-cascade-only rigs keep updating, at the shadow-only rate.
        let shadow = RigView::from_projection(false, 0.5, &mesh, &lod);
        assert_eq!(shadow.backlerp_steps(), SHADOW_ONLY_BACKLERP_STEPS);
        // `r_lodbias` lowers detail.
        let mut biased = lod;
        biased.lod_bias = 2;
        let unbiased_lod = RigView::from_projection(true, 0.1, &mesh, &lod).lod_fraction;
        let biased_lod = RigView::from_projection(true, 0.1, &mesh, &biased).lod_fraction;
        assert!(biased_lod < unbiased_lod);
    }

    #[test]
    fn pose_key_skips_unchanged_and_sub_step_poses() {
        let mesh = lod_test_mesh(100, 50);
        let lod = ModelLodSettings::default();
        let near = RigView::FULL;
        let far = RigView::from_projection(true, 0.01, &mesh, &lod);
        let shadow = RigView {
            in_main_view: false,
            ..near
        };
        let zero = glam::Vec3::ZERO;
        let a = lerp_at(1008);
        let sub = lerp_at(1009);
        let b = lerp_at(1011);
        // Paused / unchanged inputs never re-skin.
        let first = character_pose_key(&a, &a, zero, near);
        let again = character_pose_key(&a, &a, zero, near);
        assert_eq!(first, again);
        // Static held frames (`old_frame == frame`) ignore `backlerp` changes completely.
        let held_a = LerpFrame {
            frame: 5,
            old_frame: 5,
            backlerp: 0.9,
            ..LerpFrame::default()
        };
        let held_b = LerpFrame {
            frame: 5,
            old_frame: 5,
            backlerp: 0.1,
            ..LerpFrame::default()
        };
        assert_eq!(
            character_pose_key_with_smooth(&held_a, &held_a, zero, near, true),
            character_pose_key_with_smooth(&held_b, &held_b, zero, near, true)
        );
        // 1 ms sub-step stays inside the 320 Hz full-rate bucket; crossing a 3.125 ms bucket
        // boundary re-skins a close-up rig but not a distant one.
        assert_eq!(
            character_pose_key(&a, &a, zero, near),
            character_pose_key(&sub, &sub, zero, near)
        );
        assert_ne!(
            character_pose_key(&a, &a, zero, near),
            character_pose_key(&b, &b, zero, near)
        );
        assert_eq!(
            character_pose_key(&a, &a, zero, far),
            character_pose_key(&b, &b, zero, far)
        );
        // Sub-quantum aim jitter is ignored; half a degree matters for visible rigs but not
        // shadow-only rigs (1 degree shadow quantization).
        let jitter = glam::Vec3::new(0.01, 0.01, 0.0);
        assert_eq!(
            character_pose_key(&a, &a, zero, near),
            character_pose_key(&a, &a, jitter, near)
        );
        let half_degree = glam::Vec3::new(0.5, 0.0, 0.0);
        assert_ne!(
            character_pose_key(&a, &a, zero, near),
            character_pose_key(&a, &a, half_degree, near)
        );
        assert_eq!(
            character_pose_key(&a, &a, zero, shadow),
            character_pose_key(&a, &a, half_degree, shadow)
        );
        // Entering the main view from a shadow-only state re-skins immediately.
        assert_ne!(
            character_pose_key(&a, &a, zero, shadow),
            character_pose_key(&a, &a, zero, near)
        );
        // `backlerp` buckets stay in `0..steps`, including the exact frame start (1.0).
        assert_eq!(quantize_backlerp(1.0, 2), 1);
        assert_eq!(quantize_backlerp(0.0, 2), 0);
        assert_eq!(quantize_backlerp(f32::NAN, 4), 0);
    }

    #[test]
    fn rank_badge_shader_maps_non_private_ranks() {
        assert_eq!(rank_badge_shader(0), None);
        assert_eq!(rank_badge_shader(1).as_deref(), Some("gfx/hud/ranks/rank2"));
        assert_eq!(
            rank_badge_shader(10).as_deref(),
            Some("gfx/hud/ranks/rank11")
        );
        assert_eq!(rank_badge_shader(11), None);
    }

    #[test]
    fn character_surface_materials_are_lit_and_carry_lightgrid_templates() {
        use bevy::ecs::world::CommandQueue;
        use etgold_shader::ShaderLibrary;

        use super::super::TextureCache;
        use super::super::lighting::LightgridTemplate;
        use super::super::material::Q3MaterialAnimations;
        use super::super::presets::RenderSettings;

        let mut lib = ShaderLibrary::new();
        lib.add_script(
            r"
            models/players/temperate/axis/soldier/body
            {
                cull none
                {
                    map models/players/temperate/axis/soldier/body.tga
                    alphaFunc GE128
                    depthWrite
                }
            }
            gfx/hud/ranks/rank3
            {
                nopicmip
                nomipmaps
                {
                    map gfx/hud/ranks/rank3.tga
                    blendFunc GL_SRC_ALPHA GL_ONE_MINUS_SRC_ALPHA
                }
            }
            models/players/glow_fx
            {
                {
                    map models/players/glow_fx.tga
                    blendFunc GL_ONE GL_ONE
                }
            }
            ",
        );

        let mut meshes = Assets::<Mesh>::default();
        let mut std_mats = Assets::<StandardMaterial>::default();
        let mut q3_mats = Assets::<Q3EnhancedMaterial>::default();
        let mut anims = Q3MaterialAnimations::default();
        let mut images = Assets::<Image>::default();
        let mut textures = TextureCache::default();
        let settings = RenderSettings::default();
        let mut ctx = Q3ModelAssetCtx {
            meshes: &mut meshes,
            materials: &mut std_mats,
            q3_materials: &mut q3_mats,
            material_animations: &mut anims,
            images: &mut images,
            textures: &mut textures,
            vfs: None,
            shaders: Some(&lib),
            settings: &settings,
            material_cache: None,
        };

        // Omitted-rgbGen body shader, blend rank badge, and bare texture must all be lit &
        // lightgrid-eligible (`Q3_META_IS_DYNAMIC_MODEL`, `unlit: false`, no fullbright flags).
        let body =
            character_surface_material(&mut ctx, "models/players/temperate/axis/soldier/body")
                .expect("body material");
        let rank =
            character_surface_material(&mut ctx, "gfx/hud/ranks/rank3").expect("rank material");
        let bare =
            character_surface_material(&mut ctx, "models/players/temperate/allied/helmet.tga")
                .expect("bare material");
        let additive =
            character_surface_material(&mut ctx, "models/players/glow_fx").expect("glow");

        for mat in [&body, &rank, &bare] {
            assert!(
                mat.receives_lightgrid(ctx.materials, ctx.q3_materials),
                "character surface must receive lightgrid: {mat:?}"
            );
            let ModelMaterial::Enhanced(h) = mat else {
                panic!("expected Q3EnhancedMaterial");
            };
            let asset = ctx.q3_materials.get(h).expect("q3 asset");
            assert!(!asset.base.unlit);
            assert_eq!(
                asset.extension.params.flags
                    & (Q3_FLAG_FULLBRIGHT
                        | Q3_FLAG_VERTEX_LIGHT
                        | Q3_FLAG_BAKED_LIGHT
                        | Q3_FLAG_ET_GAMMA_LIGHT),
                0
            );
            assert_ne!(
                asset.extension.params.exp_info.z & Q3_META_IS_DYNAMIC_MODEL,
                0
            );
            assert_eq!(asset.extension.params.exp_info.z & Q3_META_ALLOW_POM, 0);
            assert!(asset.base.reflectance <= 0.35 + 1e-5);
        }
        assert!(
            !additive.receives_lightgrid(ctx.materials, ctx.q3_materials),
            "additive glow stays unlit"
        );

        // `spawn_attachment` tags lit head/accessory children with `LightgridTemplate`.
        let mesh = ctx.meshes.add(Cuboid::new(1.0, 1.0, 1.0));
        let mut world = World::new();
        let mut queue = CommandQueue::default();
        let mut commands = Commands::new(&mut queue, &world);
        let root = commands.spawn(LightgridLit::new()).id();
        let pivot = commands.spawn(ChildOf(root)).id();
        let mut out = Vec::new();
        spawn_attachment(
            &mut commands,
            pivot,
            vec![(mesh.clone(), rank), (mesh, additive)],
            AttachKind::HeadAccessory,
            false,
            true,
            &ctx,
            &mut out,
        );
        queue.apply(&mut world);

        assert_eq!(out.len(), 1);
        let mut templates = world.query::<&LightgridTemplate>();
        assert_eq!(templates.iter(&world).count(), 1);
    }

    #[test]
    fn smooth_character_budget_caps_near_field_count_and_keeps_far_and_classic_quantized() {
        // 20 visible near rigs (within 1536u) + 4 distant rigs (> 1536u): only the 16 closest
        // near-field rigs are selected for continuous sub-frame skinning by default.
        let mut candidates: Vec<(usize, f32)> = (0..24)
            .map(|i| {
                let dist = if i < 20 {
                    100.0 + (i as f32) * 50.0
                } else {
                    SMOOTH_ANIM_MAX_DIST + 64.0 + (i as f32) * 100.0
                };
                (i, dist * dist)
            })
            .collect();
        // Reverse order to prove sorting picks the closest, not the first.
        candidates.reverse();
        let mut selected = Vec::new();
        select_smooth_near_field(
            &mut candidates,
            SMOOTH_ANIM_MAX_DIST,
            MAX_SMOOTH_ANIM_CHARACTERS,
            &mut selected,
        );
        assert_eq!(selected.len(), MAX_SMOOTH_ANIM_CHARACTERS);
        assert_eq!(
            selected,
            (0..MAX_SMOOTH_ANIM_CHARACTERS).collect::<Vec<_>>()
        );

        // Verify pose key behavior: smooth near-field distinguishes 240/360 Hz sub-frame deltas
        // (1 ms apart inside a 50 ms anim frame) while non-smooth rigs use LOD bucket cadence.
        let mesh = lod_test_mesh(100, 50);
        let lod = ModelLodSettings::default();
        let near = RigView::from_projection(true, 0.25, &mesh, &lod);
        let far = RigView::from_projection(true, 0.01, &mesh, &lod);
        let shadow_only = RigView::from_projection(false, 0.25, &mesh, &lod);
        let a = lerp_at(1010);
        let sub = lerp_at(1011);

        // Non-smooth (`smooth = false`): 1 ms step stays inside the same 320 Hz bucket.
        assert_eq!(
            character_pose_key_with_smooth(&a, &a, glam::Vec3::ZERO, near, false),
            character_pose_key_with_smooth(&sub, &sub, glam::Vec3::ZERO, near, false)
        );
        assert_eq!(
            character_pose_key_with_smooth(&a, &a, glam::Vec3::ZERO, near, false).backlerp_steps,
            FULL_RATE_BACKLERP_STEPS
        );
        // Smooth near-field (`smooth = true`, `in_main_view = true`): 1 ms step updates smoothly,
        // while identical paused poses still produce identical keys (zero redundant uploads).
        let smooth_a = character_pose_key_with_smooth(&a, &a, glam::Vec3::ZERO, near, true);
        let smooth_sub = character_pose_key_with_smooth(&sub, &sub, glam::Vec3::ZERO, near, true);
        assert_eq!(smooth_a.backlerp_steps, SMOOTH_BACKLERP_STEPS);
        assert_ne!(smooth_a, smooth_sub);
        assert_eq!(
            smooth_a,
            character_pose_key_with_smooth(&a, &a, glam::Vec3::ZERO, near, true)
        );
        // Off-screen shadow-only rig NEVER uses smooth steps even if passed `smooth = true`.
        assert_eq!(
            character_pose_key_with_smooth(&a, &a, glam::Vec3::ZERO, shadow_only, true)
                .backlerp_steps,
            SHADOW_ONLY_BACKLERP_STEPS
        );
        // Distant rig (outside smooth budget -> `smooth = false`) stays on low LOD cadence.
        assert_eq!(
            character_pose_key_with_smooth(&a, &a, glam::Vec3::ZERO, far, false).backlerp_steps,
            LOW_RATE_BACKLERP_STEPS
        );
    }

    #[test]
    fn velocity_smoothing_dampens_snapshot_steps_and_resets_on_teleport() {
        let mut s = CharacterAnimState::new("characters/temperate/axis/soldier.char", 1);
        s.velocity = glam::Vec3::new(320.0, 0.0, 0.0);
        // First sample snaps immediately to initial velocity.
        assert_eq!(
            s.update_smoothed_velocity(7.0),
            glam::Vec3::new(320.0, 0.0, 0.0)
        );
        // A sudden 1-frame drop to zero eases smoothly instead of snapping upright.
        s.velocity = glam::Vec3::ZERO;
        let after_one_frame = s.update_smoothed_velocity(7.0);
        assert!(
            after_one_frame.x > 250.0 && after_one_frame.x < 300.0,
            "{after_one_frame:?}"
        );
        // Paused frames (`dt == 0`) hold smoothed velocity unchanged.
        assert_eq!(s.update_smoothed_velocity(0.0), after_one_frame);
        // Teleport reset snaps cleanly on the next update.
        s.reset_velocity_smoothing();
        assert_eq!(s.update_smoothed_velocity(7.0), glam::Vec3::ZERO);
    }
}
