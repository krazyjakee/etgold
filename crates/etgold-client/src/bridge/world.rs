//! Live world presentation from cgame render events (`CG_AddCEntity`): interpolated entity sync
//! (skeletal players and corpses, items, projectiles, `.md3` / `.mdc` game models, mounted guns,
//! supply cabinets), inline brush movers / explosives / constructibles, and the first-person
//! camera.
//!
//! Players and corpses are animated skeletal `.char` characters carrying their held weapon
//! (`render::weapons`); a team-colored capsule stands in when the character cannot be loaded.
//! The local body is drawn while the cgame renders third person (`cg_thirdPerson`, death cam).

mod airstrike;
mod anim;
mod assets;
mod brushes;
mod camera;
mod characters;
mod configstrings;
mod devtools;
mod effects;
mod items;
mod lights;
mod missiles;
mod motion;
mod mounted;
mod pvs;
mod spawn;
mod sync;
mod tags;
#[cfg(test)]
mod tests;

use std::collections::{HashMap, HashSet};
use std::f32::consts::FRAC_PI_2;

use bevy::prelude::*;
use etgold_cgame::interp::SOLID_BMODEL;

use crate::render::et_angles_to_bevy_quat;

use self::airstrike::{AirstrikeFlight, AirstrikeFlyout};
use self::assets::{LiveAssets, LiveVisual};
pub use self::brushes::spin_offline_brushes_system;
pub use self::camera::{ZoomOverlayState, sync_live_camera_system};
pub use self::characters::player_character;
pub use self::devtools::{draw_entity_bboxes_system, populate_devtools_inspector_system};
use self::missiles::RifleGrenadeDirState;
pub use self::motion::sync_dynamic_motion_vectors_system;
use self::mounted::{MountedFlashState, TankBitsNodes};
pub use self::sync::sync_live_entities_system;

use etgold_cgame::bg_public::{
    ET_AAGUN, ET_BEAM, ET_BEAM_2, ET_CONSTRUCTIBLE, ET_CONSTRUCTIBLE_MARKER, ET_CORPSE,
    ET_FLAMEBARREL, ET_ITEM, ET_MG42_BARREL, ET_MISSILE, ET_MOVER, ET_PLAYER, ET_SMOKER,
};

/// `entityType_t::ET_GENERAL`.
pub const ET_GENERAL: i32 = 0;
/// `ET_EXPLOSIVE` (breakable brush / model).
pub const ET_EXPLOSIVE: i32 = 14;
/// `ET_EF_SPOTLIGHT`.
pub const ET_EF_SPOTLIGHT: i32 = 15;
/// `ET_ALARMBOX`.
pub const ET_ALARMBOX: i32 = 16;
/// `ET_CORONA` (dynamic/scripted corona entity).
pub const ET_CORONA: i32 = 17;
/// `ET_TRAP`.
pub const ET_TRAP: i32 = 18;
/// `ET_GAMEMODEL`.
pub const ET_GAMEMODEL: i32 = 19;
/// `ET_FIRE_COLUMN_SMOKE`.
pub const ET_FIRE_COLUMN_SMOKE: i32 = 24;
/// `ET_FLAMETHROWER_CHUNK`.
pub const ET_FLAMETHROWER_CHUNK: i32 = 26;
/// `ET_PROP`.
pub const ET_PROP: i32 = 28;
/// `ET_CABINET_H` (health supply stand).
pub const ET_CABINET_H: i32 = 51;
/// `ET_CABINET_A` (ammo supply stand).
pub const ET_CABINET_A: i32 = 52;
/// ET:Legacy `ET_AIRSTRIKE_PLANE` (`61`; on vanilla 2.60b `61` is `ET_EVENTS`).
pub const ET_AIRSTRIKE_PLANE: i32 = 61;

/// `cgs.media.genericConstructionShader`: blueprint stage of brushes / models under
/// construction, the owner's view of their buried mine and trap-awareness mines.
pub const CONSTRUCTION_SHADER: &str = "textures/sfx/construction";
/// `STATE_UNDERCONSTRUCTION` (`entState_t`, networked in `powerups`).
pub const STATE_UNDERCONSTRUCTION: i32 = 2;

/// How `CG_AddCEntity` draws an `entityType_t`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntityVisualKind {
    /// Not drawn (triggers, indicators, speakers, ...).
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
    /// `CG_Beam` (`ET_BEAM`, `ET_BEAM_2`).
    Beam,
    /// `CG_AddFlameChunks` (`ET_FLAMETHROWER_CHUNK`).
    FlamethrowerChunk,
    /// `CG_Spotlight` (`ET_EF_SPOTLIGHT`).
    Spotlight,
    /// `CG_Smoker` (`ET_SMOKER`, `ET_FIRE_COLUMN_SMOKE`).
    Smoke,
    /// `CG_Corona` (`ET_CORONA` dynamic / scripted coronas).
    Corona,
    /// `CG_MovePlane` (ET:Legacy `ET_AIRSTRIKE_PLANE` bombing-run aircraft).
    AirstrikePlane,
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
        ET_BEAM | ET_BEAM_2 => EntityVisualKind::Beam,
        ET_FLAMETHROWER_CHUNK => EntityVisualKind::FlamethrowerChunk,
        ET_EF_SPOTLIGHT => EntityVisualKind::Spotlight,
        ET_SMOKER | ET_FIRE_COLUMN_SMOKE => EntityVisualKind::Smoke,
        ET_CORONA => EntityVisualKind::Corona,
        ET_AIRSTRIKE_PLANE => EntityVisualKind::AirstrikePlane,
        _ => EntityVisualKind::Hidden,
    }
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

/// Spawned live entities and cached render assets.
#[derive(Resource, Default)]
pub struct LiveWorld {
    spawned: HashMap<i32, (Entity, LiveVisual)>,
    /// Pooled scripted `CS_DLIGHTS` point lights by entity number.
    dlights: HashMap<i32, Entity>,
    /// ET origin each live entity's [`PvsCluster`] was last computed at.
    pvs_anchors: HashMap<i32, glam::Vec3>,
    /// Live-only inline brush instances (#281) by `(entity number, model index)`: extra
    /// entities sharing a `*N` submodel, or `*N` models without a BSP-lump placement.
    brush_instances: HashMap<(i32, usize), Vec<Entity>>,
    /// Map (`Arc<BspMap>` address) [`Self::brush_instances`] were spawned for.
    brush_instances_map: usize,
    /// Cached model indices with pre-spawned [`InlineBrushModel`] parts on the current map.
    placed_brushes: HashSet<usize>,
    /// Map (`Arc<BspMap>` address) [`Self::placed_brushes`] was built for.
    placed_brushes_map: Option<usize>,
    /// Reusable scratch key set for O(N + M) `retain` in brush sync helpers.
    active_brush_keys: HashSet<(i32, usize)>,
    assets: LiveAssets,
    was_active: bool,
    /// `(old_frame, frame, backlerp)` of every animated vertex model drawn last frame, for the
    /// `CS_TAGCONNECTS` children riding its tags.
    model_frames: HashMap<i32, (i32, i32, f32)>,
    /// [`CONSTRUCTION_SHADER`] overlays of constructible blueprint stages by
    /// `(entity number, model index)` (`CG_Constructible` `modelindex2` under construction).
    construction_brushes: HashMap<(i32, usize), Entity>,
    /// `cg.time` each dynamite entity was first drawn (`cent->trailTime`).
    dynamite_seen: HashMap<i32, i32>,
    /// Per-entity smoothed travel direction for rifle grenades (`CG_LerpRifleGrenadeDir`, #393).
    rifle_grenade_dirs: HashMap<i32, RifleGrenadeDirState>,
    /// Last airborne spin angles (`cent->lastLerpAngles`) of `EF_SPINNING` weapon items (#404).
    item_spin_angles: HashMap<i32, Option<glam::Vec3>>,
    /// Mounted 3D `mg42muzzleflash` + [`MuzzleAnchor`] child nodes for `ET_MG42_BARREL`,
    /// `ET_AAGUN`, and third-person `EF_MOUNTEDTANK` gunners (#399).
    mounted_flashes: HashMap<i32, MountedFlashState>,
    /// Tank-top MG nest models (`CG_Mover_PostProcess`) by mounted-gun `script_mover` number.
    tank_bits: HashMap<i32, TankBitsNodes>,
    /// Airstrike planes drawn this frame, by entity number.
    airstrike_planes: HashMap<i32, AirstrikeFlight>,
    /// Airstrike planes the server freed, still flying out client-side.
    airstrike_flyouts: Vec<AirstrikeFlyout>,
}

/// Bevy rotation for a model whose local ET forward (`+X`) should face `angles_deg`.
#[must_use]
pub fn model_rotation(angles_deg: glam::Vec3) -> Quat {
    // `et_angles_to_bevy_quat` faces `-Z`; model space keeps ET forward on Bevy `+X`.
    et_angles_to_bevy_quat(angles_deg) * Quat::from_rotation_y(FRAC_PI_2)
}

/// `MAX_CLIENTS`: entity numbers below this are clients, never tag parents.
const MAX_CLIENTS: i32 = etgold_cgame::MAX_CLIENTS as i32;

/// Dense slot table size matching [`etgold_net::NATIVE_MAX_GENTITIES`] (`8192`).
const DENSE_ENTITY_SLOTS: usize = etgold_net::NATIVE_MAX_GENTITIES;

/// Generation-stamped `O(1)` dense lookup table mapping server entity numbers (`0..8192`) to
/// frame-local slice indices without SipHash probing or per-frame zeroing, falling back to a small
/// `HashMap` only for out-of-range/synthetic entity numbers (#104).
#[derive(Default)]
pub(super) struct EntityIndexMap {
    slots_gen: Vec<u32>,
    slots_val: Vec<usize>,
    generation: u32,
    overflow: HashMap<i32, usize>,
}

impl EntityIndexMap {
    /// Clears all entries in `O(1)` by bumping the generation stamp (zeroing only on `u32` wrap).
    #[inline]
    pub(super) fn clear(&mut self) {
        self.overflow.clear();
        self.generation = self.generation.wrapping_add(1);
        if self.generation == 0 {
            self.slots_gen.fill(0);
            self.generation = 1;
        }
    }

    /// Associates `entity_num` with `index` for the current frame.
    #[inline]
    pub(super) fn insert(&mut self, entity_num: i32, index: usize) {
        if let Ok(slot) = usize::try_from(entity_num)
            && slot < DENSE_ENTITY_SLOTS
        {
            if self.generation == 0 {
                self.generation = 1;
            }
            if slot >= self.slots_gen.len() {
                let new_len = (slot + 1).next_power_of_two().min(DENSE_ENTITY_SLOTS);
                self.slots_gen.resize(new_len, 0);
                self.slots_val.resize(new_len, 0);
            }
            self.slots_gen[slot] = self.generation;
            self.slots_val[slot] = index;
        } else {
            self.overflow.insert(entity_num, index);
        }
    }

    /// Returns the stored slice index for `entity_num`, if present in the current generation.
    #[inline]
    #[must_use]
    pub(super) fn get(&self, entity_num: i32) -> Option<usize> {
        if let Ok(slot) = usize::try_from(entity_num)
            && slot < self.slots_gen.len()
        {
            (self.generation != 0 && self.slots_gen[slot] == self.generation)
                .then(|| self.slots_val[slot])
        } else {
            self.overflow.get(&entity_num).copied()
        }
    }

    /// Returns `true` if `entity_num` is present in the current generation.
    #[inline]
    #[must_use]
    pub(super) fn contains_key(&self, entity_num: &i32) -> bool {
        self.get(*entity_num).is_some()
    }
}

impl FromIterator<(i32, usize)> for EntityIndexMap {
    fn from_iter<T: IntoIterator<Item = (i32, usize)>>(iter: T) -> Self {
        let mut map = Self::default();
        for (entity_num, index) in iter {
            map.insert(entity_num, index);
        }
        map
    }
}

/// Generation-stamped `O(1)` dense membership set for server entity numbers (`0..8192`), with a
/// fallback `HashSet` for out-of-range/synthetic entity numbers (#104).
#[derive(Default)]
pub(super) struct EntitySeenSet {
    slots_gen: Vec<u32>,
    generation: u32,
    overflow: HashSet<i32>,
}

impl EntitySeenSet {
    /// Clears all entries in `O(1)` by bumping the generation stamp (zeroing only on `u32` wrap).
    #[inline]
    pub(super) fn clear(&mut self) {
        self.overflow.clear();
        self.generation = self.generation.wrapping_add(1);
        if self.generation == 0 {
            self.slots_gen.fill(0);
            self.generation = 1;
        }
    }

    /// Marks `entity_num` seen in the current frame.
    #[inline]
    pub(super) fn insert(&mut self, entity_num: i32) {
        if let Ok(slot) = usize::try_from(entity_num)
            && slot < DENSE_ENTITY_SLOTS
        {
            if self.generation == 0 {
                self.generation = 1;
            }
            if slot >= self.slots_gen.len() {
                let new_len = (slot + 1).next_power_of_two().min(DENSE_ENTITY_SLOTS);
                self.slots_gen.resize(new_len, 0);
            }
            self.slots_gen[slot] = self.generation;
        } else {
            self.overflow.insert(entity_num);
        }
    }

    /// Returns `true` if `entity_num` was marked seen in the current generation.
    #[inline]
    #[must_use]
    pub(super) fn contains(&self, entity_num: i32) -> bool {
        if let Ok(slot) = usize::try_from(entity_num)
            && slot < self.slots_gen.len()
        {
            self.generation != 0 && self.slots_gen[slot] == self.generation
        } else {
            self.overflow.contains(&entity_num)
        }
    }
}
