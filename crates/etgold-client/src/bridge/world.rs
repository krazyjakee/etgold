//! Live world presentation from cgame render events (`CG_AddCEntity`): interpolated entity sync
//! (skeletal players and corpses, items, projectiles, `.md3` / `.mdc` game models, mounted guns,
//! supply cabinets), inline brush movers / explosives / constructibles, and the first-person
//! camera.
//!
//! Players and corpses are animated skeletal `.char` characters carrying their held weapon
//! (`render::weapons`); a team-colored capsule stands in when the character cannot be loaded.
//! The local body is drawn while the cgame renders third person (`cg_thirdPerson`, death cam).

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::f32::consts::FRAC_PI_2;
use std::sync::Arc;

use bevy::asset::RenderAssetUsages;
use bevy::core_pipeline::prepass::PreviousViewData;
use bevy::ecs::system::SystemParam;
use bevy::light::NotShadowCaster;
use bevy::math::Affine3A;
use bevy::mesh::{Indices, PrimitiveTopology};
use bevy::pbr::PreviousGlobalTransform;
use bevy::prelude::*;
use etgold_bsp::BspMap;
use etgold_cgame::classes::SkillCategory;
use etgold_cgame::{
    CGameModule, CGameRenderEvent, EF_TAGCONNECT, EF_TELEPORT_BIT, InterpolatedEntity, ItemType,
    Team as CgTeam, WeaponId, angles_to_axis, attach_to_tag, beam_endpoints_at, item_by_index_for,
};
use etgold_models::{
    Md3LodSet, Md3Model, MdsModel, SkeletonPose, TagFile, TagPose, TagTransform, WeaponFile,
};
use etgold_net::{ENTITYNUM_NONE, EntityState, TrajectoryType};
use etgold_physics::{PERS_TEAM, STAT_PLAYER_CLASS};
use tracing::{debug, warn};

use super::ClientGameSession;
use super::net_loop::LiveFrame;
use crate::audio::ClearLoopingSoundsEvent;
use crate::render::bsp_loader::{LoadedMapAssets, PvsCluster, spawn_inline_model_part};
use crate::render::characters::{LeanInput, player_capsule_material};
use crate::render::flares::{FLARE_TEXTURE, FlareMaterials, corona_billboard_bundle};
use crate::render::gamemodels::ModelLods;
use crate::render::lighting::{LightgridLit, multiply_srgb_colors};
use crate::render::material::{ModelMaterialCache, Q3EnhancedMaterial, Q3MaterialAnimations};
use crate::render::missing_model::{MARKER_WIDTH, spawn_missing_model_marker};
use crate::render::model_fade::ModelFade;
use crate::render::models::{
    ModelMaterial, Q3ModelAssetCtx, et_axis_to_bevy_rotation, et_scale_to_bevy,
    evaluated_mesh_to_bevy_mesh, md3_parts_q3_custom, mds_parts_q3, model_material_q3,
    tag_model_deform_entity, tag_pose_to_bevy, update_bevy_mesh_positions_normals_in_place,
};
use crate::render::presets::RenderSettings;
use crate::render::seasonal_props::{
    SeasonalProp, SeasonalPropSet, prop_fit_transform, spawn_seasonal_prop,
};
use crate::render::visual_lab::camera::{
    TELEPORT_RESET_DISTANCE_UNITS, affine_is_finite, motion_vectors_needed,
};
use crate::render::visual_lab::{CachedEffectiveVisualLab, VisualLabConfig};
use crate::render::weapons::{
    EF_AAGUN_ACTIVE, EF_MG42_ACTIVE, EF_MOUNTEDTANK, EF_NODRAW, MUZZLE_FLASH_TIME_MS,
    MountedGunAnchor, MuzzleAnchor, WeaponAssetCache, entity_fired_this_frame,
};
use crate::render::{
    CharacterAnimState, CharacterCache, DEFAULT_CAMERA_NEAR, FreeCamController, InlineBrushModel,
    MapVfsResource, OfflineSpin, SkyPortalCamera, TextureCache, et_angles_to_bevy_quat,
    et_to_bevy_pos, spawn_player_character, tag_transform_to_bevy,
};
use crate::ui::CvarStore;
use crate::ui::state::{DevToolsState, InspectedEntity, UiOverlays};
use crate::vfx::arty_flight::{ArtyFlights, ShellView};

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
/// `ET_BEAM`.
pub const ET_BEAM: i32 = 5;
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
/// `ET_FLAMEBARREL`.
pub const ET_FLAMEBARREL: i32 = 21;
/// `ET_FIRE_COLUMN_SMOKE`.
pub const ET_FIRE_COLUMN_SMOKE: i32 = 24;
/// `ET_FLAMETHROWER_CHUNK`.
pub const ET_FLAMETHROWER_CHUNK: i32 = 26;
/// `ET_PROP`.
pub const ET_PROP: i32 = 28;
/// `ET_CONSTRUCTIBLE`.
pub const ET_CONSTRUCTIBLE: i32 = 33;
/// `ET_CONSTRUCTIBLE_MARKER`.
pub const ET_CONSTRUCTIBLE_MARKER: i32 = 34;
/// `ET_BEAM_2`.
pub const ET_BEAM_2: i32 = 37;
/// `ET_CORPSE` (dead / revivable player body).
pub const ET_CORPSE: i32 = 41;
/// `ET_SMOKER` (smoke plume / airstrike canister emitter).
pub const ET_SMOKER: i32 = 42;
/// `ET_MG42_BARREL`.
pub const ET_MG42_BARREL: i32 = 44;
/// `ET_AAGUN`.
pub const ET_AAGUN: i32 = 50;
/// `ET_CABINET_H` (health supply stand).
pub const ET_CABINET_H: i32 = 51;
/// `ET_CABINET_A` (ammo supply stand).
pub const ET_CABINET_A: i32 = 52;
/// ET:Legacy `ET_AIRSTRIKE_PLANE` (`61`; on vanilla 2.60b `61` is `ET_EVENTS`).
pub const ET_AIRSTRIKE_PLANE: i32 = 61;

/// Minimum Battle Sense skill level (`SK_BATTLE_SENSE`) required for trap-awareness enemy
/// landmine detection in W:ET (`CG_Missile`).
pub const BATTLE_SENSE_MINE_REVEAL_LEVEL: u8 = 4;
/// Proximity radius (Quake units) within which Battle Sense Level 4 reveals enemy landmines
/// (`distSquared > Square(256)` hides them).
pub const BATTLE_SENSE_MINE_REVEAL_DIST: f32 = 256.0;
/// `cgs.media.genericConstructionShader`: blueprint stage of brushes / models under
/// construction, the owner's view of their buried mine and trap-awareness mines.
pub const CONSTRUCTION_SHADER: &str = "textures/sfx/construction";
/// `STATE_UNDERCONSTRUCTION` (`entState_t`, networked in `powerups`).
pub const STATE_UNDERCONSTRUCTION: i32 = 2;
/// ET:Legacy default `airstrikePlane_axis` / `airstrikePlane_allies` worldspawn models.
const AIRSTRIKE_PLANE_MODELS: [&str; 2] = [
    "models/mapobjects/etl_plane/junker88.md3",
    "models/mapobjects/etl_plane/b-25.md3",
];
/// `NUM_FRAME_PROPELLER` / `TIME_FRAME_PROPELLER` of the airstrike plane.
const PROPELLER_FRAMES: i32 = 10;
const PROPELLER_FRAME_MS: i32 = 1000 / PROPELLER_FRAMES;
/// Airstrike plane fade-in (ms) from its first appearance, so it emerges from the sky haze
/// rather than popping in overhead (the server only spawns it 250 ms before the first bomb).
const AIRSTRIKE_FADE_IN_MS: i32 = 800;
/// Seconds an airstrike plane keeps flying after the server frees it (5 s after its last bomb).
const AIRSTRIKE_FLYOUT_SECS: f32 = 14.0;
/// Seconds over which the departing plane throttles up and pulls into its climb.
const AIRSTRIKE_FLYOUT_RAMP_SECS: f32 = 4.0;
/// Extra speed (fraction of the bombing-run speed) once the fly-out ramp completes.
const AIRSTRIKE_FLYOUT_SPEEDUP: f32 = 0.3;
/// Climb rate (fraction of the bombing-run speed, ~11 degrees) once the ramp completes.
const AIRSTRIKE_FLYOUT_CLIMB: f32 = 0.2;
/// Fly-out time after which the plane fades out into the distance.
const AIRSTRIKE_FLYOUT_FADE_SECS: f32 = 9.0;
/// `CG_DrawMineMarkerFlag`: 20 frame flag loop at 20 fps.
const MINE_FLAG_FRAMES: i32 = 20;
const MINE_FLAG_FRAME_MS: i32 = 50;
/// `CS_SHADERS` (`576`): game shader table (`cgs.gameShaders`, e.g. `ET_BEAM_2` `modelindex2`).
const CS_SHADERS: u16 = etgold_cgame::objectives::CS_SHADERS;
/// `MAX_CS_SHADERS` (`32`).
const MAX_CS_SHADERS: usize = etgold_cgame::objectives::MAX_CS_SHADERS as usize;
/// `cgs.media.ropeShader`: `ET_BEAM` shader when `legsAnim == 1` (`CG_Beam`).
const BEAM_ROPE_SHADER: &str = "textures/props/cable_m01";
/// `cgs.media.railCoreShader`: default `ET_BEAM` shader (`CG_Beam`).
const BEAM_RAIL_CORE_SHADER: &str = "railCore";
/// `CS_SKINS` (`609`): `.skin` paths of `ET_GAMEMODEL` `customSkin` (`modelindex2`).
const CS_SKINS: u16 = etgold_cgame::objectives::CS_SKINS;
/// `CS_CHARACTERS` (`673`): map / mod `.char` sets (`ch` client key, corpse `onFireStart`).
const CS_CHARACTERS: u16 = etgold_cgame::objectives::CS_CHARACTERS;
/// `MAX_CHARACTERS`.
const MAX_CHARACTERS: i32 = 16;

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
/// `cabinetInfo[CT_HEALTH].itemnames`.
const CABINET_HEALTH_ITEM_MODEL: &str = "models/multiplayer/supplies/healthbox_wm.md3";
/// `cabinetInfo[CT_AMMO].itemnames`.
const CABINET_AMMO_ITEM_MODEL: &str = "models/multiplayer/supplies/ammobox_wm.md3";
/// Number of supply pack attachment tags on a health or ammo cabinet (`MAX_CABINET_TAGS`).
pub const MAX_CABINET_TAGS: usize = 6;
/// Sentinel `onFireStart` value for an infinite-stock supply cabinet (`CG_Cabinet`).
pub const CABINET_INFINITE_STOCK: i32 = -9999;
/// `cabinetInfo[CT_HEALTH].tagsnames`.
const CABINET_HEALTH_TAGS: [&str; MAX_CABINET_TAGS] = [
    "tag_Medikit_01",
    "tag_Medikit_02",
    "tag_Medikit_03",
    "tag_Medikit_04",
    "tag_Medikit_05",
    "tag_Medikit_06",
];
/// `cabinetInfo[CT_AMMO].tagsnames`.
const CABINET_AMMO_TAGS: [&str; MAX_CABINET_TAGS] = [
    "tag_ammo01",
    "tag_ammo02",
    "tag_ammo03",
    "tag_ammo04",
    "tag_ammo05",
    "tag_ammo06",
];
/// `CG_Trap` `multi_flagpoleAnims` frame interval (`1000 / 15` ms).
const TRAP_FLAGPOLE_FRAME_MS: i32 = 1000 / 15;
/// `CG_Trap` `multi_flagpoleAnims`: `(first_frame, num_frames, loops)`.
const MULTI_FLAGPOLE_ANIMS: [(i32, i32, bool); 9] = [
    (0, 1, false),    // 0: no flags, idle
    (0, 15, false),   // 1: axis flag rising
    (490, 15, false), // 2: allied flag rising
    (20, 211, true),  // 3: axis flag raised
    (255, 211, true), // 4: allied flag raised
    (235, 15, false), // 5: axis switching to allied
    (470, 15, false), // 6: allied switching to axis
    (510, 15, false), // 7: axis flag falling
    (530, 15, false), // 8: allied flag falling
];

/// Player placeholder radius (bbox is 36 units wide).
const PLAYER_RADIUS: f32 = 15.0;
/// Capsule cylinder length so the total height is 72 units (`mins.z = -24`, `maxs.z = 48`).
const PLAYER_CAPSULE_LENGTH: f32 = 72.0 - 2.0 * PLAYER_RADIUS;
/// Capsule center above the entity origin (`(48 + -24) / 2`).
const PLAYER_CENTER_HEIGHT: f32 = 12.0;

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

/// Human-readable W:ET `entityType_t` label for Dev Tools Entity Inspector.
#[must_use]
pub const fn entity_type_name(e_type: i32) -> &'static str {
    match e_type {
        ET_GENERAL => "ET_GENERAL",
        ET_PLAYER => "ET_PLAYER",
        ET_ITEM => "ET_ITEM",
        ET_MISSILE => "ET_MISSILE",
        ET_MOVER => "ET_MOVER",
        ET_BEAM => "ET_BEAM",
        6 => "ET_PORTAL",
        7 => "ET_SPEAKER",
        9 => "ET_TELEPORT_TRIGGER",
        10 => "ET_INVISIBLE",
        12 => "ET_OID_TRIGGER",
        13 => "ET_EXPLOSIVE_INDICATOR",
        ET_EXPLOSIVE => "ET_EXPLOSIVE",
        ET_EF_SPOTLIGHT => "ET_EF_SPOTLIGHT",
        ET_ALARMBOX => "ET_ALARMBOX",
        ET_CORONA => "ET_CORONA",
        ET_TRAP => "ET_TRAP",
        ET_GAMEMODEL => "ET_GAMEMODEL",
        ET_FLAMEBARREL => "ET_FLAMEBARREL",
        ET_FIRE_COLUMN_SMOKE => "ET_FIRE_COLUMN_SMOKE",
        25 => "ET_RAMJET",
        ET_FLAMETHROWER_CHUNK => "ET_FLAMETHROWER_CHUNK",
        ET_PROP => "ET_PROP",
        30 => "ET_CAMERA",
        32 => "ET_CONSTRUCTIBLE_INDICATOR",
        ET_CONSTRUCTIBLE => "ET_CONSTRUCTIBLE",
        ET_CONSTRUCTIBLE_MARKER => "ET_CONSTRUCTIBLE_MARKER",
        ET_BEAM_2 => "ET_BEAM_2",
        38 => "ET_TANK_INDICATOR",
        39 => "ET_TANK_INDICATOR_DEAD",
        ET_CORPSE => "ET_CORPSE",
        ET_SMOKER => "ET_SMOKER",
        43 => "ET_TEMPHEAD",
        ET_MG42_BARREL => "ET_MG42_BARREL",
        45 => "ET_TEMPLEGS",
        46 => "ET_TRIGGER_MULTIPLE",
        ET_AAGUN => "ET_AAGUN",
        ET_CABINET_H => "ET_CABINET_H",
        ET_CABINET_A => "ET_CABINET_A",
        59 => "ET_COMMANDMAP_MARKER",
        60 => "ET_WOLF_OBJECTIVE",
        ET_AIRSTRIKE_PLANE => "ET_AIRSTRIKE_PLANE",
        _ if e_type >= 62 => "ET_EVENT",
        _ => "ET_UNKNOWN",
    }
}

/// Stock `.char` files ([`etgold_models::character_file`]) as static strings, indexed
/// `[axis as usize][class]`: resolved for every player / corpse every frame, so they must not
/// allocate (#218).
const CHARACTER_FILES: [[&str; 5]; 2] = [
    [
        "characters/temperate/allied/soldier.char",
        "characters/temperate/allied/medic.char",
        "characters/temperate/allied/engineer.char",
        "characters/temperate/allied/fieldops.char",
        "characters/temperate/allied/cvops.char",
    ],
    [
        "characters/temperate/axis/soldier.char",
        "characters/temperate/axis/medic.char",
        "characters/temperate/axis/engineer.char",
        "characters/temperate/axis/fieldops.char",
        "characters/temperate/axis/cvops.char",
    ],
];

/// Stock character file for a team / class (`None` for an unknown class).
fn character_file(axis: bool, class: usize) -> Option<&'static str> {
    CHARACTER_FILES[usize::from(axis)].get(class).copied()
}

/// `.char` for a live player (`CG_CharacterForClientinfo`), honouring a Covert Ops disguise
/// (`PW_OPS_DISGUISED`: opposite team, class from `PW_OPS_CLASS_*` bits).
#[must_use]
pub fn player_character(team: CgTeam, class: usize, powerups: i32) -> Option<&'static str> {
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
pub fn corpse_character(modelindex: i32, modelindex2: i32) -> Option<&'static str> {
    let team = if modelindex < 4 {
        modelindex
    } else {
        modelindex - 4
    };
    character_file(team == CgTeam::Axis as i32, modelindex2.max(0) as usize)
}

/// `WP_DYNAMITE`.
const WP_DYNAMITE: i32 = 15;
/// `WP_MAPMORTAR`.
const WP_MAPMORTAR: i32 = 17;
/// `WP_LANDMINE`.
const WP_LANDMINE: i32 = 26;
/// `WP_SATCHEL`.
const WP_SATCHEL: i32 = 27;
/// `WP_MORTAR`.
const WP_MORTAR: i32 = 34;
/// `WP_GPG40` (Axis Kar98 rifle grenade).
const WP_GPG40: i32 = 37;
/// `WP_M7` (Allied M1 Garand rifle grenade).
const WP_M7: i32 = 38;
/// `WP_MORTAR_SET`.
const WP_MORTAR_SET: i32 = 43;
/// `WP_MORTAR2` (ET:Legacy Axis mortar).
const WP_MORTAR2: i32 = 51;
/// `WP_MORTAR2_SET` (ET:Legacy Axis mortar deployed).
const WP_MORTAR2_SET: i32 = 52;
/// `EF_SPINNING` (`CG_Item` auto-rotating items).
pub const EF_SPINNING: i32 = 0x0000_0100;

/// `BG_PlayerStateToEntityState` powerup bits: bit `i` set for every running
/// `ps->powerups[i]` (only the first 32 fit `entityState_t::powerups`).
#[must_use]
pub fn playerstate_powerup_bits(powerups: &[i32]) -> i32 {
    powerups
        .iter()
        .take(32)
        .enumerate()
        .filter(|(_, p)| **p != 0)
        .fold(0, |bits, (i, _)| bits | (1 << i))
}

/// Uniform team of a body (`TEAM_AXIS` / `TEAM_ALLIES`): its team, flipped by a Covert Ops
/// disguise (`CG_AddPlayerWeapon` team skins).
#[must_use]
pub fn uniform_team(team: CgTeam, powerups: i32) -> i32 {
    let team = team as i32;
    if powerups & (1 << PW_OPS_DISGUISED) == 0 {
        return team;
    }
    if team == CgTeam::Axis as i32 {
        CgTeam::Allies as i32
    } else {
        CgTeam::Axis as i32
    }
}

/// Team whose gun skin a third-person held weapon wears (`CG_AddPlayerWeapon`,
/// `cg_weapons.c:1680-1696`): flips while disguised (`PW_OPS_DISGUISED`), except `WP_SATCHEL`
/// which keeps the player's true team skin in third person as in first person (#397).
#[must_use]
pub fn held_weapon_skin_team(team: CgTeam, weapon: i32, powerups: i32) -> i32 {
    if weapon == WP_SATCHEL {
        return team as i32;
    }
    uniform_team(team, powerups)
}

/// Custom shader override for a dropped `ET_ITEM` (`CG_Item`, `cg_ents.c:912-929`, #395):
/// Field Ops Signals Lv1 ammo packs (`item->giWeapon == WP_AMMO`, `density == 2`, no alternate
/// `modelindex2`) apply `cg_weapons[WP_AMMO].modModels[0]`.
#[must_use]
pub fn dropped_item_custom_shader(
    item_type: ItemType,
    weapon: WeaponId,
    modelindex2: i32,
    density: i32,
    weapon_file: Option<&WeaponFile>,
) -> Option<&str> {
    if modelindex2 == 0
        && item_type == ItemType::Weapon
        && weapon == WeaponId::AmmoPack
        && density == 2
    {
        weapon_file.and_then(|f| f.mod_models[0].as_deref())
    } else {
        None
    }
}

/// Team `.skin` for a missile / planted explosive (`CG_Missile`, `cg_ents.c:1363-1373`):
/// `missileAxisSkin` for Axis and `missileAlliedSkin` for Allies (#397).
#[must_use]
pub fn missile_team_skin(team_num: i32, file: &WeaponFile) -> Option<&str> {
    if team_num == CgTeam::Axis as i32 {
        file.missile_axis_skin.as_deref()
    } else if team_num == CgTeam::Allies as i32 {
        file.missile_allied_skin.as_deref()
    } else {
        None
    }
}

/// `cg.autoAnglesSlow` (`cg_ents.c:3200-3202`): slow yaw rotation for `EF_SPINNING` items.
#[must_use]
pub fn auto_angles_slow(cg_time_ms: i32) -> glam::Vec3 {
    let yaw = (cg_time_ms & 4095) as f32 * (360.0 / 4095.0);
    glam::Vec3::new(0.0, yaw, 0.0)
}

/// Stand attachment tag name for a dropped weapon (`CG_Item`, `cg_ents.c:856-863`):
/// `"tag_stand{frame}"` when `frame != 0`, otherwise `"tag_stand"` (#404).
#[must_use]
pub fn stand_tag_name(frame: i32) -> Cow<'static, str> {
    if frame != 0 {
        Cow::Owned(format!("tag_stand{frame}"))
    } else {
        Cow::Borrowed("tag_stand")
    }
}

/// Resolves `"tag_stand{stand_frame}"` on `model`, falling back to `"tag_stand"` when
/// `stand_frame != 0` and the numbered tag is absent (#404).
#[must_use]
pub fn resolve_stand_tag(model: &Md3Model, stand_frame: i32) -> Option<TagTransform> {
    let primary = stand_tag_name(stand_frame);
    model.interpolate_tag(&primary, 0, 0, 0.0).or_else(|| {
        (stand_frame != 0)
            .then(|| model.interpolate_tag("tag_stand", 0, 0, 0.0))
            .flatten()
    })
}

/// Resolved presentation of a dropped / spinning `ET_ITEM` (`CG_Item`, `cg_ents.c:823-934`, #404).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ItemPresentation<'a> {
    pub model: &'a str,
    pub stand: Option<&'a str>,
    pub stand_frame: i32,
    pub angles_deg: glam::Vec3,
    pub scale: Vec3,
}

/// Resolves model path, stand placement, `EF_SPINNING` yaw, `droppedAnglesHack` roll, and `1.5x`
/// weapon item scale for an `ET_ITEM` (`CG_Item`, `cg_ents.c:823-934`, #404).
///
/// When `model2` (`state.modelindex2 != 0`) is present on an `ItemType::Weapon` item, it overrides
/// only the rendered model path while preserving `1.5x` scale, stand placement, and
/// `droppedAnglesHack`.
#[allow(clippy::too_many_arguments)]
#[must_use]
pub fn resolve_item_presentation<'a>(
    item_type: ItemType,
    default_model: Option<&'a str>,
    model2: Option<&'a str>,
    weapon_file: Option<&'a WeaponFile>,
    e_flags: i32,
    ground_entity_num: i32,
    frame: i32,
    angles_deg: glam::Vec3,
    cg_time_ms: i32,
    last_spin_angles: Option<&mut Option<glam::Vec3>>,
) -> Option<ItemPresentation<'a>> {
    let mut angles = angles_deg;
    let spinning = e_flags & EF_SPINNING != 0;
    if item_type == ItemType::Weapon {
        let pickup = weapon_file
            .and_then(|f| {
                f.pickup_model
                    .as_deref()
                    .or(f.third_person.model.as_deref())
            })
            .or(default_model);
        let model = model2.or(pickup)?;
        let stand = (!is_mds_model_path(model))
            .then(|| weapon_file.and_then(|f| f.stand_model.as_deref()))
            .flatten();
        if spinning {
            if ground_entity_num == ENTITYNUM_NONE {
                angles = auto_angles_slow(cg_time_ms);
                if let Some(saved) = last_spin_angles {
                    *saved = Some(angles);
                }
            } else if let Some(saved) = last_spin_angles.and_then(|s| *s) {
                angles = saved;
            }
        }
        if stand.is_none() && weapon_file.is_some_and(|f| f.dropped_angles_hack) {
            angles.z += 90.0;
        }
        Some(ItemPresentation {
            model,
            stand,
            stand_frame: if stand.is_some() { frame } else { 0 },
            angles_deg: angles,
            scale: Vec3::splat(1.5),
        })
    } else {
        if spinning {
            angles = auto_angles_slow(cg_time_ms);
        }
        let model = model2
            .or(default_model)
            .or_else(|| (item_type == ItemType::Team).then_some(OBJECTIVE_MODEL))?;
        Some(ItemPresentation {
            model,
            stand: None,
            stand_frame: 0,
            angles_deg: angles,
            scale: Vec3::ONE,
        })
    }
}

/// A raw configstring of the live server (`CG_ConfigString`): `None` when unset or empty.
fn live_configstring(session: &ClientGameSession, index: u16) -> Option<&str> {
    session
        .net
        .as_ref()?
        .gamestate()?
        .configstrings
        .get(&index)
        .map(String::as_str)
        .filter(|s| !s.trim().is_empty())
}

/// `Info_ValueForKey` without allocating (`\key\value\...`).
#[must_use]
pub fn info_value<'a>(info: &'a str, key: &str) -> Option<&'a str> {
    let mut parts = info.strip_prefix('\\').unwrap_or(info).split('\\');
    while let Some(k) = parts.next() {
        let v = parts.next().unwrap_or_default();
        if k.eq_ignore_ascii_case(key) {
            return Some(v);
        }
    }
    None
}

/// `cgs.gameCharacters[index]`: the `.char` of `CS_CHARACTERS + index`.
fn game_character(session: &ClientGameSession, index: i32) -> Option<&str> {
    let index = u16::try_from(index)
        .ok()
        .filter(|i| i32::from(*i) < MAX_CHARACTERS)?;
    // The cgame keeps `CS_CHARACTERS` (live and demo playback alike).
    session
        .cgame
        .state
        .characters
        .get(&index)
        .map(String::as_str)
        .or_else(|| live_configstring(session, CS_CHARACTERS + index).map(str::trim))
}

/// `ci->character` from the client's `ch` key (`CS_CHARACTERS` index), unless a disguise
/// overrides it (`CG_CharacterForClientinfo`).
fn custom_player_character(
    session: &ClientGameSession,
    client: i32,
    powerups: i32,
) -> Option<&str> {
    if powerups & (1 << PW_OPS_DISGUISED) != 0 {
        return None;
    }
    let index = session.cgame.state.players.get(&client)?.character?;
    game_character(session, index)
}

/// `cgs.gameModelSkins[index]`: the `.skin` of `CS_SKINS + index` (`ET_GAMEMODEL` `customSkin`).
fn game_model_skin(session: &ClientGameSession, index: i32) -> Option<&str> {
    let index = u16::try_from(index).ok().filter(|i| *i > 0 && *i < 64)?;
    session
        .cgame
        .state
        .model_skins
        .get(&index)
        .map(String::as_str)
        .or_else(|| live_configstring(session, CS_SKINS + index).map(str::trim))
}

/// `cgs.gameShaders[index]`: shader name from `CS_SHADERS + index`, stripping a leading `*`
/// (`CG_RegisterGraphics`, `cg_main.c`).
fn game_shader(session: &ClientGameSession, index: i32) -> Option<&str> {
    let index = usize::try_from(index)
        .ok()
        .filter(|&i| i > 0 && i < MAX_CS_SHADERS)?;
    let raw = session
        .cgame
        .state
        .shaders
        .get(&index)
        .map(String::as_str)
        .or_else(|| live_configstring(session, CS_SHADERS + index as u16))?;
    let trimmed = raw.trim();
    let stripped = trimmed.strip_prefix('*').unwrap_or(trimmed).trim();
    (!stripped.is_empty()).then_some(stripped)
}

/// Shader name for `ET_BEAM_2` (`cgs.gameShaders[modelindex2]`) or `ET_BEAM` (`ropeShader` when
/// `legsAnim == 1`, otherwise `railCoreShader`).
fn beam_shader_name<'a>(
    session: &'a ClientGameSession,
    e_type: i32,
    state: Option<&EntityState>,
) -> Option<&'a str> {
    if e_type == ET_BEAM_2 {
        state.and_then(|s| game_shader(session, s.modelindex2))
    } else if e_type == ET_BEAM {
        Some(if state.is_some_and(|s| s.legs_anim == 1) {
            BEAM_ROPE_SHADER
        } else {
            BEAM_RAIL_CORE_SHADER
        })
    } else {
        None
    }
}

/// `CG_Beam` / `CG_Beam_2` vertex tint from `s1->angles2` (`0..=1` RGB); defaults to white when
/// unset (`Vec3::ZERO`).
fn beam_color_rgb(angles2: glam::Vec3) -> [u8; 3] {
    if angles2 == glam::Vec3::ZERO {
        [255, 255, 255]
    } else {
        [
            (angles2.x.clamp(0.0, 1.0) * 255.0).round() as u8,
            (angles2.y.clamp(0.0, 1.0) * 255.0).round() as u8,
            (angles2.z.clamp(0.0, 1.0) * 255.0).round() as u8,
        ]
    }
}

/// Quantize `DoRailCore`'s lengthwise UV repeat (`len / tile_period`) to a power-of-two bucket in
/// `1..=64` so beams share a tiny set of ribbon meshes without respawning as lengths vary.
fn beam_tile_u_bucket(len: f32, tile_period: f32) -> u16 {
    let raw = (len / tile_period.max(1.0)).clamp(1.0, 64.0);
    let pow2 = 1_u16 << (raw.log2().round() as u32).min(6);
    pow2.clamp(1, 64)
}

/// Crossed-quad unit beam mesh spanning `[-1, +1]` in width (`X` and `Z`) and `[-0.5, +0.5]` along
/// `Y`, emitting both front and back faces (`+Z`, `-Z`, `+X`, `-X`) with outward normals so Q3
/// shaders with default backface culling stay visible from every angle. UV matches
/// `RB_SurfaceRailCore` (`DoRailCore`): `u` runs `0..tile_u` along the beam length (`Y`) and `v`
/// runs `0..1` across the ribbon width.
fn beam_ribbon_mesh(tile_u: u16) -> Mesh {
    let tu = f32::from(tile_u.max(1));
    let positions: Vec<[f32; 3]> = vec![
        // +Z quad
        [-1.0, -0.5, 0.0],
        [1.0, -0.5, 0.0],
        [1.0, 0.5, 0.0],
        [-1.0, 0.5, 0.0],
        // -Z quad
        [1.0, -0.5, 0.0],
        [-1.0, -0.5, 0.0],
        [-1.0, 0.5, 0.0],
        [1.0, 0.5, 0.0],
        // +X quad
        [0.0, -0.5, 1.0],
        [0.0, -0.5, -1.0],
        [0.0, 0.5, -1.0],
        [0.0, 0.5, 1.0],
        // -X quad
        [0.0, -0.5, -1.0],
        [0.0, -0.5, 1.0],
        [0.0, 0.5, 1.0],
        [0.0, 0.5, -1.0],
    ];
    let normals: Vec<[f32; 3]> = vec![
        [0.0, 0.0, 1.0],
        [0.0, 0.0, 1.0],
        [0.0, 0.0, 1.0],
        [0.0, 0.0, 1.0],
        [0.0, 0.0, -1.0],
        [0.0, 0.0, -1.0],
        [0.0, 0.0, -1.0],
        [0.0, 0.0, -1.0],
        [1.0, 0.0, 0.0],
        [1.0, 0.0, 0.0],
        [1.0, 0.0, 0.0],
        [1.0, 0.0, 0.0],
        [-1.0, 0.0, 0.0],
        [-1.0, 0.0, 0.0],
        [-1.0, 0.0, 0.0],
        [-1.0, 0.0, 0.0],
    ];
    let uvs: Vec<[f32; 2]> = [[0.0, 0.0], [0.0, 1.0], [tu, 1.0], [tu, 0.0]].repeat(4);
    let indices: Vec<u32> = (0_u32..4)
        .flat_map(|q| {
            let b = q * 4;
            [b, b + 1, b + 2, b, b + 2, b + 3]
        })
        .collect();
    let colors = vec![[1.0_f32; 4]; positions.len()];
    let mut mesh = Mesh::new(
        PrimitiveTopology::TriangleList,
        RenderAssetUsages::MAIN_WORLD | RenderAssetUsages::RENDER_WORLD,
    );
    mesh.insert_attribute(Mesh::ATTRIBUTE_POSITION, positions);
    mesh.insert_attribute(Mesh::ATTRIBUTE_NORMAL, normals);
    mesh.insert_attribute(Mesh::ATTRIBUTE_UV_0, uvs);
    mesh.insert_attribute(Mesh::ATTRIBUTE_COLOR, colors);
    mesh.insert_indices(Indices::U32(indices));
    mesh
}

/// Clones `base` and modulates its `base_color` by `q_rgb` (`CG_Beam` / `CG_Beam_2` `shaderRGBA`),
/// preserving any Q3 shader animation registration.
fn tint_beam_material(
    base: &ModelMaterial,
    q_rgb: [u8; 3],
    ctx: &mut Q3ModelAssetCtx<'_>,
) -> ModelMaterial {
    let [r, g, b] = q_rgb.map(|c| f32::from(c) / 255.0);
    let tint = Color::srgb(r, g, b);
    match base {
        ModelMaterial::Enhanced(h) => {
            let Some(mut cloned) = ctx.q3_materials.get(h).cloned() else {
                return base.clone();
            };
            cloned.base.base_color = multiply_srgb_colors(cloned.base.base_color, tint);
            let handle = ctx.q3_materials.add(cloned);
            ctx.material_animations.clone_entry(h, &handle);
            ModelMaterial::Enhanced(handle)
        }
        ModelMaterial::Standard(h) => {
            let Some(mut cloned) = ctx.materials.get(h).cloned() else {
                return base.clone();
            };
            cloned.base_color = multiply_srgb_colors(cloned.base_color, tint);
            ModelMaterial::Standard(ctx.materials.add(cloned))
        }
    }
}

/// `CG_MovePlane` model and `airstrikePlaneScale_*` of the airstrike plane (`axis` team), from
/// the map's worldspawn overrides (`airstrikePlane_axis` / `airstrikePlane_allies`).
fn airstrike_plane(bsp: Option<&BspMap>, axis: bool) -> (&str, glam::Vec3) {
    let (model_key, scale_key, default) = if axis {
        (
            "airstrikePlane_axis",
            "airstrikePlaneScale_axis",
            AIRSTRIKE_PLANE_MODELS[0],
        )
    } else {
        (
            "airstrikePlane_allies",
            "airstrikePlaneScale_allies",
            AIRSTRIKE_PLANE_MODELS[1],
        )
    };
    let world = bsp.and_then(BspMap::worldspawn);
    let model = world
        .and_then(|w| w.get(model_key))
        .map(str::trim)
        .filter(|m| !m.is_empty())
        .unwrap_or(default);
    let scale = world
        .and_then(|w| w.get(scale_key))
        .map(|v| {
            let mut it = v
                .split_whitespace()
                .map(|c| c.parse::<f32>().unwrap_or(0.0));
            glam::Vec3::new(
                it.next().unwrap_or(0.0),
                it.next().unwrap_or(0.0),
                it.next().unwrap_or(0.0),
            )
        })
        .unwrap_or(glam::Vec3::ZERO);
    (model, scale)
}

/// How `CG_Missile` draws a landmine for the current viewer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LandmineLook {
    /// Not drawn (unspotted armed enemy mine, or an ET:Legacy spectator).
    Hidden,
    /// The landmine model itself (unarmed, or a shoutcaster's unspotted enemy mine).
    Mine,
    /// The buried mine drawn with [`CONSTRUCTION_SHADER`]: a Covert Ops binoculars spot
    /// (`density - 1 == ps.clientNum`), or a Battle Sense trap-awareness reveal within
    /// [`BATTLE_SENSE_MINE_REVEAL_DIST`].
    Ghost,
    /// `CG_DrawMineMarkerFlag`: the team marker flag (`modModel 0` Allied / `1` Axis) replaces
    /// the mine for friendly and team-spotted armed mines.
    Flag,
}

/// The viewer side of [`landmine_look`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LandmineViewer {
    /// `cgs.clientinfo[cg.snap->ps.clientNum].team`: the followed player's team when
    /// spectating someone.
    pub team: i32,
    /// `SK_BATTLE_SENSE` level of the viewed player.
    pub battle_sense: u8,
    /// `cgs.clientinfo[cg.clientNum].shoutcaster` (ET:Legacy).
    pub shoutcaster: bool,
    /// ET:Legacy hides every landmine from non-shoutcaster spectators (`cg.clientNum` on
    /// `TEAM_SPECTATOR`); vanilla 2.60b shows them as the followed player sees them.
    pub spectator_hidden: bool,
}

/// `CG_Missile` landmine rules (`effect1Time` `1` = armed, `2` = triggered, `modelindex2` =
/// spotted by the viewer's team, `density - 1` = Covert Ops binoculars spotter).
#[must_use]
pub fn landmine_look(
    effect1_time: i32,
    mine_team: i32,
    spotted: bool,
    owned_by_viewer: bool,
    distance_to_viewer: f32,
    viewer: &LandmineViewer,
) -> LandmineLook {
    if viewer.spectator_hidden && !viewer.shoutcaster {
        return LandmineLook::Hidden;
    }
    if effect1_time != 1 {
        return LandmineLook::Mine;
    }
    if viewer.team == mine_team {
        return LandmineLook::Flag;
    }
    if owned_by_viewer {
        LandmineLook::Ghost
    } else if viewer.shoutcaster {
        if spotted {
            LandmineLook::Flag
        } else {
            LandmineLook::Mine
        }
    } else if spotted {
        LandmineLook::Flag
    } else if viewer.battle_sense >= BATTLE_SENSE_MINE_REVEAL_LEVEL
        && distance_to_viewer <= BATTLE_SENSE_MINE_REVEAL_DIST
    {
        LandmineLook::Ghost
    } else {
        LandmineLook::Hidden
    }
}

/// `CG_Constructible` brush stages `(inline model, drawn with CONSTRUCTION_SHADER)`: the
/// built stage `modelindex` as is, the next stage `modelindex2` as the translucent blueprint
/// while `STATE_UNDERCONSTRUCTION` (and as is otherwise).
#[must_use]
pub fn constructible_stages(s: &EntityState) -> [Option<(usize, bool)>; 2] {
    let stage = |index: i32, blueprint: bool| (index > 0).then_some((index as usize, blueprint));
    [
        stage(s.modelindex, false),
        stage(s.modelindex2, s.powerups == STATE_UNDERCONSTRUCTION),
    ]
}

/// `CG_DrawMineMarkerFlag` flag model slot: `modModels[1]` for Axis mines, `[0]` otherwise.
#[must_use]
pub const fn mine_flag_slot(mine_team: i32) -> usize {
    if mine_team == CgTeam::Axis as i32 {
        1
    } else {
        0
    }
}

/// Stand model, supply pack model, and tag names for a health (`true`) or ammo (`false`) cabinet
/// (`CG_Cabinet`, #380).
#[must_use]
pub const fn cabinet_assets(health: bool) -> (&'static str, &'static str, &'static [&'static str]) {
    if health {
        (
            CABINET_HEALTH_MODEL,
            CABINET_HEALTH_ITEM_MODEL,
            &CABINET_HEALTH_TAGS,
        )
    } else {
        (
            CABINET_AMMO_MODEL,
            CABINET_AMMO_ITEM_MODEL,
            &CABINET_AMMO_TAGS,
        )
    }
}

/// Number of occupied supply tags (`0..=MAX_CABINET_TAGS`) on a health or ammo cabinet
/// (`CG_Cabinet`, #380): reads `onFireStart` / `onFireEnd` and handles the `-9999` infinite-stock
/// sentinel without dividing by zero or overflowing on untrusted values.
#[must_use]
pub fn cabinet_stock_count(on_fire_start: i32, on_fire_end: i32) -> usize {
    if on_fire_start == 0 || on_fire_end == 0 {
        return 0;
    }
    if on_fire_start == CABINET_INFINITE_STOCK {
        return MAX_CABINET_TAGS;
    }
    if on_fire_start < 0 || on_fire_end < 0 {
        return 0;
    }
    let ratio = on_fire_start as f32 / on_fire_end as f32;
    let scaled = (MAX_CABINET_TAGS as f32 * ratio).clamp(0.0, MAX_CABINET_TAGS as f32);
    (scaled as usize).clamp(1, MAX_CABINET_TAGS)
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

/// Marks the pooled point light of a scripted `CS_DLIGHTS` light style.
#[derive(Component, Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScriptedDlight {
    /// Server entity number carrying the light.
    pub entity_num: i32,
}

/// Marks the full-screen `CS_SCREENFADE` overlay (`CG_DrawFlashFade`).
#[derive(Component, Debug, Clone, Copy, Default)]
pub struct ScreenFadeOverlay;

/// Bevy point-light lumens per unit of light-style brightness (`'m'` is about `0.86`).
/// Peak intensity (lumens in Quake-unit space) of a scripted `dlight` at `intensity = 1.0`.
/// Scaled by [`crate::vfx::lights::COMBAT_LIGHT_QUAKE_UNIT_SCALE`] (~1296x) so scripted map
/// dlights match combat dynamic lights at Quake-unit world scale (#191).
const SCRIPTED_DLIGHT_LUMENS: f32 = 60_000.0 * crate::vfx::lights::COMBAT_LIGHT_QUAKE_UNIT_SCALE;

/// Runtime animation state for a spawned legacy `.mds` skeletal entity so frame updates skin
/// vertex buffers in place without reallocating `Mesh` assets or scratch buffers (#205).
#[derive(Component, Debug)]
pub struct MdsModelInstance {
    model: Arc<MdsModel>,
    surfaces: Vec<(usize, Handle<Mesh>)>,
    last_frame: usize,
    /// Reused bone palette of the last evaluated frame.
    pose: SkeletonPose,
    /// Reused skinned positions / normals of one surface.
    positions: Vec<glam::Vec3>,
    normals: Vec<glam::Vec3>,
}

impl MdsModelInstance {
    fn new(model: Arc<MdsModel>, surfaces: Vec<(usize, Handle<Mesh>)>) -> Self {
        Self {
            model,
            surfaces,
            last_frame: 0,
            pose: SkeletonPose {
                bone_matrices: Vec::new(),
            },
            positions: Vec::new(),
            normals: Vec::new(),
        }
    }

    /// Skins every surface at `frame` into its mesh in place (`false` when the pose fails).
    fn skin_frame(&mut self, frame: usize, meshes: &mut Assets<Mesh>) -> bool {
        let Self {
            model,
            surfaces,
            pose,
            positions,
            normals,
            ..
        } = self;
        if model
            .evaluate_pose_into(
                frame,
                frame,
                0.0,
                frame,
                frame,
                0.0,
                glam::Vec3::ZERO,
                &mut pose.bone_matrices,
            )
            .is_err()
        {
            return false;
        }
        for (surf_idx, handle) in surfaces.iter() {
            if model
                .skin_surface_into(*surf_idx, pose, positions, normals)
                .is_ok()
                && let Some(mut mesh) = meshes.get_mut(handle)
            {
                update_bevy_mesh_positions_normals_in_place(&mut mesh, positions, normals);
            }
        }
        true
    }
}

/// `CG_Trap` capture-and-hold flagpole animation for `teamNum == 1` (#381).
/// Out-of-range `frame` values fall back safely to fixed frame 0.
#[must_use]
pub fn trap_flagpole_anim(frame: i32) -> FrameAnim {
    let Some(&(first, count, loops)) = usize::try_from(frame)
        .ok()
        .and_then(|idx| MULTI_FLAGPOLE_ANIMS.get(idx))
    else {
        return FrameAnim::Fixed(0);
    };
    FrameAnim::Loop {
        first,
        count,
        frame_ms: TRAP_FLAGPOLE_FRAME_MS,
        offset: 0,
        stop_at_end: false,
        hold_last: !loops,
        restart_token: 0,
    }
}

/// How a live vertex model picks its frames (`refEntity_t` `frame` / `oldframe` / `backlerp`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrameAnim {
    /// `ent.frame = s->frame` (`CG_General`, `CG_Mover` without `torsoAnim`).
    Fixed(i32),
    /// A `cent->lerpFrame` loop: `count` frames from `first` at `frame_ms` per frame, shown
    /// `offset` frames ahead (`CG_Mover` / `CG_Gamemodel` `torsoAnim` loops, `CG_Trap` capture
    /// flags, propellers, mine marker flags).
    Loop {
        first: i32,
        count: i32,
        frame_ms: i32,
        offset: i32,
        /// `ET_GAMEMODEL` `teamNum == 1`: stop advancing at the end of the loop.
        stop_at_end: bool,
        /// `ET_GAMEMODEL` `clientNum != 0` or one-shot `ET_TRAP` flag transitions: hold the
        /// last frame instead of looping.
        hold_last: bool,
        /// Restart token (`s.anim_movetype` for scripted movers / game models); changing this
        /// while not stopped restarts the clip from `first` even when the frame range is
        /// unchanged (`CG_Mover` / `CG_Gamemodel`, #390).
        restart_token: i32,
    },
}

impl FrameAnim {
    /// Animation sequence for `e_type` and `s`:
    /// - `ET_TRAP` with `teamNum == 1`: `CG_Trap` `multi_flagpoleAnims[frame]` (#381).
    /// - `ET_GAMEMODEL` / `ET_MOVER` / `ET_ALARMBOX` / `ET_CONSTRUCTIBLE_MARKER` with
    ///   `torsoAnim > 0 && weapon > 0`: `CG_Mover` / `CG_Gamemodel` `torsoAnim` loop (#390).
    /// - Everything else: fixed `s.frame`.
    #[must_use]
    pub fn for_entity(e_type: i32, s: &EntityState) -> Self {
        if e_type == ET_TRAP && s.team_num == 1 {
            return trap_flagpole_anim(s.frame);
        }
        let looping = s.torso_anim > 0
            && s.weapon > 0
            && matches!(
                e_type,
                ET_GAMEMODEL | ET_MOVER | ET_ALARMBOX | ET_CONSTRUCTIBLE_MARKER
            );
        if !looping {
            return Self::Fixed(s.frame);
        }
        let gamemodel = e_type == ET_GAMEMODEL;
        Self::Loop {
            first: s.legs_anim.max(0),
            count: s.torso_anim,
            frame_ms: s.weapon,
            offset: s.frame,
            stop_at_end: gamemodel && s.team_num == 1,
            hold_last: gamemodel && s.client_num != 0,
            restart_token: s.anim_movetype,
        }
    }
}

/// Active loop clip identity tracked by [`ModelFrameLerp`] to detect range changes and
/// `animMovetype` restarts without resetting continuous loops (#381, #390).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ActiveLoop {
    first: i32,
    count: i32,
    frame_ms: i32,
    offset: i32,
    hold_last: bool,
    restart_token: i32,
}

/// `cent->lerpFrame` of a looping live vertex model.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct ModelFrameLerp {
    frame: i32,
    old_frame: i32,
    frame_time: i32,
    old_frame_time: i32,
    active: Option<ActiveLoop>,
}

impl ModelFrameLerp {
    /// Advances the lerp to `now_ms` and returns `(old_frame, frame, backlerp)` (mirrors the
    /// `cg.time >= cent->lerpFrame.frameTime` loops of `CG_Mover` / `CG_Gamemodel` / `CG_Trap`).
    pub fn advance(&mut self, anim: FrameAnim, now_ms: i32) -> (i32, i32, f32) {
        let (first, count, frame_ms, offset, stop_at_end, hold_last, restart_token) = match anim {
            FrameAnim::Fixed(frame) => {
                self.active = None;
                return (frame.max(0), frame.max(0), 0.0);
            }
            FrameAnim::Loop {
                first,
                count,
                frame_ms,
                offset,
                stop_at_end,
                hold_last,
                restart_token,
            } => (
                first.max(0),
                count.max(1),
                frame_ms.max(1),
                offset,
                stop_at_end,
                hold_last,
                restart_token,
            ),
        };
        let end = first.saturating_add(count);
        let norm_offset = offset.rem_euclid(count);
        let terminal = if stop_at_end && !hold_last && norm_offset > 0 {
            end - norm_offset
        } else {
            end - 1
        };
        let next_active = ActiveLoop {
            first,
            count,
            frame_ms,
            offset,
            hold_last,
            restart_token,
        };
        let should_reset = match self.active {
            None => true,
            Some(prev) => {
                let range_changed = prev.first != next_active.first
                    || prev.count != next_active.count
                    || prev.frame_ms != next_active.frame_ms
                    || prev.offset != next_active.offset
                    || prev.hold_last != next_active.hold_last;
                let restarted = !stop_at_end && prev.restart_token != next_active.restart_token;
                range_changed || restarted
            }
        };
        if should_reset {
            *self = Self {
                frame: first,
                old_frame: first,
                frame_time: now_ms,
                old_frame_time: now_ms,
                active: Some(next_active),
            };
        } else if !stop_at_end && let Some(active) = &mut self.active {
            active.restart_token = restart_token;
        }
        // Guard against clock rewind (demo seek / server restart).
        if now_ms < self.old_frame_time {
            self.frame_time = now_ms;
            self.old_frame_time = now_ms;
            self.old_frame = self.frame;
        }
        let stops = hold_last || stop_at_end;
        // Skip whole missed loops (PVS culling, long pauses) instead of replaying every frame.
        let period = i64::from(frame_ms) * i64::from(count);
        let gap = i64::from(now_ms) - i64::from(self.frame_time);
        if gap > period {
            if stops {
                self.frame = terminal;
                self.old_frame = terminal;
                self.frame_time = now_ms;
                self.old_frame_time = now_ms;
            } else {
                let skip = (gap / period) * period;
                self.frame_time = (i64::from(self.frame_time) + skip)
                    .clamp(i64::from(i32::MIN), i64::from(i32::MAX))
                    as i32;
            }
        }
        if now_ms >= self.frame_time {
            if stops && self.frame == terminal {
                self.old_frame = terminal;
                self.frame_time = now_ms;
                self.old_frame_time = now_ms;
            } else {
                while now_ms >= self.frame_time {
                    if stops && self.frame == terminal {
                        self.old_frame = terminal;
                        self.frame_time = now_ms;
                        self.old_frame_time = now_ms;
                        break;
                    }
                    self.old_frame_time = self.frame_time;
                    self.old_frame = self.frame;
                    let Some(next_time) = self.frame_time.checked_add(frame_ms) else {
                        self.frame_time = now_ms;
                        self.old_frame_time = now_ms;
                        break;
                    };
                    self.frame_time = next_time;
                    self.frame += 1;
                    if self.frame >= end {
                        if hold_last {
                            self.frame = end - 1;
                            self.old_frame = end - 1;
                            self.frame_time = now_ms;
                            self.old_frame_time = now_ms;
                            break;
                        }
                        self.frame = first;
                    }
                }
            }
        }
        let backlerp = if self.frame_time == self.old_frame_time {
            0.0
        } else {
            let num = (i64::from(now_ms) - i64::from(self.old_frame_time)) as f32;
            let den = (i64::from(self.frame_time) - i64::from(self.old_frame_time)) as f32;
            1.0 - num / den
        };
        let wrap = |f: i32| first + (f - first).rem_euclid(count);
        (
            wrap(self.old_frame + norm_offset).max(0),
            wrap(self.frame + norm_offset).max(0),
            backlerp.clamp(0.0, 1.0),
        )
    }
}

/// Per-entity vertex buffers of an animated (multi-frame) live `.md3` / `.mdc` model, re-lerped
/// in place when its frame / backlerp changes (#275). Single-frame models keep sharing the
/// cached [`LiveModelParts`].
#[derive(Component, Debug)]
pub struct VertexModelInstance {
    model: Arc<Md3Model>,
    surfaces: Vec<(usize, Handle<Mesh>)>,
    lerp: ModelFrameLerp,
    last: Option<(usize, usize, u16)>,
    positions: Vec<glam::Vec3>,
    normals: Vec<glam::Vec3>,
}

/// `backlerp` buckets of [`VertexModelInstance`] re-uploads (6 substeps per keyframe).
const VERTEX_BACKLERP_STEPS: f32 = 6.0;

impl VertexModelInstance {
    /// Advances `anim` to `now_ms` and re-lerps the surfaces when the pose changed; returns the
    /// `(old_frame, frame, backlerp)` drawn (`trap_R_LerpTag` input of attached children).
    fn animate(
        &mut self,
        anim: FrameAnim,
        now_ms: i32,
        meshes: &mut Assets<Mesh>,
    ) -> (i32, i32, f32) {
        let (old, frame, backlerp) = self.lerp.advance(anim, now_ms);
        let last = self.model.frames.len().saturating_sub(1);
        let (o, f) = ((old as usize).min(last), (frame as usize).min(last));
        let q = (backlerp * VERTEX_BACKLERP_STEPS).round() as u16;
        let key = if o == f || q == 0 {
            (f, f, 0)
        } else {
            (o, f, q)
        };
        if self.last != Some(key) {
            self.last = Some(key);
            let back = f32::from(key.2) / VERTEX_BACKLERP_STEPS;
            for (idx, handle) in &self.surfaces {
                let Some(surface) = self.model.surfaces.get(*idx) else {
                    continue;
                };
                let n = surface.num_frames.saturating_sub(1);
                if self
                    .model
                    .evaluate_surface_into(
                        *idx,
                        key.0.min(n),
                        key.1.min(n),
                        back,
                        &mut self.positions,
                        &mut self.normals,
                    )
                    .is_ok()
                    && let Some(mut mesh) = meshes.get_mut(handle)
                {
                    update_bevy_mesh_positions_normals_in_place(
                        &mut mesh,
                        &self.positions,
                        &self.normals,
                    );
                }
            }
        }
        (old, frame, backlerp)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum LiveVisual {
    Player(CgTeam),
    /// Skeletal character (`.char` path + military rank, `undressedCorpseModel` body);
    /// falls back to the team capsule.
    Character {
        path: String,
        rank: u8,
        undressed: bool,
    },
    /// Projectile model (a small sphere when the model is missing), optionally with a team `.skin`
    /// (`missileAxisSkin` / `missileAlliedSkin`) or `customShader` (`CONSTRUCTION_SHADER` for
    /// [`LandmineLook::Ghost`]).
    Missile {
        path: Option<String>,
        skin: Option<String>,
        shader: Option<&'static str>,
    },
    /// Vertex model (`.md3` / `.mdc`) with an optional `customSkin` (`CS_SKINS`),
    /// `customShader` ([`CONSTRUCTION_SHADER`] or `WP_AMMO` upgraded pickup shader, #395), and
    /// whether the entity requires per-entity frame animation (`VertexModelInstance`, #356) rather
    /// than shared static LOD meshes.
    Model {
        path: String,
        skin: Option<String>,
        shader: Option<String>,
        animated: bool,
    },
    /// Legacy skeletal `.mds` model.
    MdsModel(String),
    /// Dropped weapon positioned on its stand model's `tag_stand` / `tag_stand{frame}` (`CG_Item`).
    OnStand {
        model: String,
        stand: String,
        stand_frame: i32,
    },
    /// Health (`true`) or ammo (`false`) supply cabinet stand plus `0..=6` stocked packs
    /// attached to the stand's tags (`CG_Cabinet`, #380).
    Cabinet {
        health: bool,
        stock: u8,
    },
    /// `ET_BEAM` / `ET_BEAM_2` cable or energy beam (`CS_SHADERS` / `ropeShader` / `railCore`,
    /// `angles2` RGB tint, and quantized `DoRailCore` lengthwise UV repeat).
    Beam {
        shader: Option<String>,
        color_rgb: [u8; 3],
        tile_u: u16,
    },
    /// `ET_EF_SPOTLIGHT` volumetric light cone + optional dynamic spotlight emitter (#366).
    Spotlight {
        color_rgb: [u8; 3],
        radius_q: u16,
        length_q: u16,
        emit_light: bool,
    },
    /// Dynamic / scripted `ET_CORONA` additive glow halo.
    Corona {
        color_rgb: [u8; 3],
    },
}

/// Borrowed counterpart of [`LiveVisual`] used during per-frame entity reconciliation to avoid
/// cloning model paths purely for equality checks.
enum LiveVisualRef<'a> {
    Player(CgTeam),
    Character {
        path: Cow<'a, str>,
        rank: u8,
        undressed: bool,
    },
    Missile {
        path: Option<&'a str>,
        skin: Option<&'a str>,
        shader: Option<&'static str>,
    },
    Model {
        path: &'a str,
        skin: Option<&'a str>,
        shader: Option<&'a str>,
        animated: bool,
    },
    MdsModel(&'a str),
    OnStand {
        model: &'a str,
        stand: &'a str,
        stand_frame: i32,
    },
    Cabinet {
        health: bool,
        stock: u8,
    },
    Beam {
        shader: Option<&'a str>,
        color_rgb: [u8; 3],
        tile_u: u16,
    },
    Spotlight {
        color_rgb: [u8; 3],
        radius_q: u16,
        length_q: u16,
        emit_light: bool,
    },
    Corona {
        color_rgb: [u8; 3],
    },
}

impl LiveVisual {
    /// The vertex model this visual draws, if any (missile, model or on-stand item).
    fn model_path(&self) -> Option<&str> {
        match self {
            Self::Missile { path, .. } => path.as_deref(),
            Self::Model { path, .. } => Some(path),
            Self::OnStand { model, .. } => Some(model),
            _ => None,
        }
    }

    fn matches(&self, other: &LiveVisualRef<'_>) -> bool {
        match (self, other) {
            (Self::Player(a), LiveVisualRef::Player(b)) => a == b,
            (
                Self::Character {
                    path: a,
                    rank: ra,
                    undressed: ua,
                },
                LiveVisualRef::Character {
                    path: b,
                    rank: rb,
                    undressed: ub,
                },
            ) => ra == rb && ua == ub && a.as_str() == b.as_ref(),
            (
                Self::Missile {
                    path: a,
                    skin: ka,
                    shader: sa,
                },
                LiveVisualRef::Missile {
                    path: b,
                    skin: kb,
                    shader: sb,
                },
            ) => a.as_deref() == *b && ka.as_deref() == *kb && sa == sb,
            (
                Self::Model {
                    path: a,
                    skin: ka,
                    shader: sa,
                    animated: anim_a,
                },
                LiveVisualRef::Model {
                    path: b,
                    skin: kb,
                    shader: sb,
                    animated: anim_b,
                },
            ) => {
                a.as_str() == *b
                    && ka.as_deref() == *kb
                    && sa.as_deref() == *sb
                    && (*anim_a || !*anim_b)
            }
            (Self::MdsModel(a), LiveVisualRef::MdsModel(b)) => a.as_str() == *b,
            (
                Self::OnStand {
                    model: am,
                    stand: ast,
                    stand_frame: af,
                },
                LiveVisualRef::OnStand {
                    model: bm,
                    stand: bst,
                    stand_frame: bf,
                },
            ) => am.as_str() == *bm && ast.as_str() == *bst && af == bf,
            (
                Self::Cabinet {
                    health: ah,
                    stock: as_,
                },
                LiveVisualRef::Cabinet {
                    health: bh,
                    stock: bs,
                },
            ) => ah == bh && as_ == bs,
            (
                Self::Beam {
                    shader: sa,
                    color_rgb: ca,
                    tile_u: ta,
                },
                LiveVisualRef::Beam {
                    shader: sb,
                    color_rgb: cb,
                    tile_u: tb,
                },
            ) => sa.as_deref() == *sb && ca == cb && ta == tb,
            (
                Self::Spotlight {
                    color_rgb: ac,
                    radius_q: ar,
                    length_q: al,
                    emit_light: ae,
                },
                LiveVisualRef::Spotlight {
                    color_rgb: bc,
                    radius_q: br,
                    length_q: bl,
                    emit_light: be,
                },
            ) => ac == bc && ar == br && al == bl && ae == be,
            (Self::Corona { color_rgb: a }, LiveVisualRef::Corona { color_rgb: b }) => a == b,
            _ => false,
        }
    }
}

impl<'a> LiveVisualRef<'a> {
    /// A plain vertex model (no custom skin / shader).
    const fn model(path: &'a str) -> Self {
        Self::Model {
            path,
            skin: None,
            shader: None,
            animated: false,
        }
    }

    fn into_owned(self) -> LiveVisual {
        match self {
            Self::Player(team) => LiveVisual::Player(team),
            Self::Character {
                path,
                rank,
                undressed,
            } => LiveVisual::Character {
                path: path.into_owned(),
                rank,
                undressed,
            },
            Self::Missile { path, skin, shader } => LiveVisual::Missile {
                path: path.map(str::to_owned),
                skin: skin.map(str::to_owned),
                shader,
            },
            Self::Model {
                path,
                skin,
                shader,
                animated,
            } => LiveVisual::Model {
                path: path.to_owned(),
                skin: skin.map(str::to_owned),
                shader: shader.map(str::to_owned),
                animated,
            },
            Self::MdsModel(p) => LiveVisual::MdsModel(p.to_owned()),
            Self::OnStand {
                model,
                stand,
                stand_frame,
            } => LiveVisual::OnStand {
                model: model.to_owned(),
                stand: stand.to_owned(),
                stand_frame,
            },
            Self::Cabinet { health, stock } => LiveVisual::Cabinet { health, stock },
            Self::Beam {
                shader,
                color_rgb,
                tile_u,
            } => LiveVisual::Beam {
                shader: shader.map(str::to_owned),
                color_rgb,
                tile_u,
            },
            Self::Spotlight {
                color_rgb,
                radius_q,
                length_q,
                emit_light,
            } => LiveVisual::Spotlight {
                color_rgb,
                radius_q,
                length_q,
                emit_light,
            },
            Self::Corona { color_rgb } => LiveVisual::Corona { color_rgb },
        }
    }
}

/// Upper cap on concurrent dynamic `SpotLight` emitters spawned for `ET_EF_SPOTLIGHT` (#366).
const MAX_DYNAMIC_SPOTLIGHTS: usize = 8;

/// Upper cap on concurrent scripted / dynamite dynamic `PointLight`s (#366).
const MAX_SCRIPTED_DLIGHTS: usize = 16;

/// Upper cap on cached quantized beam / spotlight cone [`StandardMaterial`]s (#372).
const MAX_CACHED_EFFECT_MATERIALS: usize = 64;

/// Quantizes an RGB8 colour to 5 bits per channel (`0..=248`) so animated beam and spotlight cone
/// colour jitter shares cached [`StandardMaterial`] handles (#372).
#[inline]
const fn quantize_rgb5(rgb: [u8; 3]) -> [u8; 3] {
    [rgb[0] & !0x7, rgb[1] & !0x7, rgb[2] & !0x7]
}

#[derive(Default)]
struct LiveAssets {
    vfs_id: usize,
    /// Address of the loaded map's `BspMap` (0 = none); a change drops map-scoped models (#204).
    map_id: usize,
    /// Last observed [`TextureCache::epoch`] (`vid_restart` GPU handle invalidation, #372).
    texture_epoch: u64,
    player_mesh: Option<Handle<Mesh>>,
    missile_mesh: Option<Handle<Mesh>>,
    missile_fallback_material: Option<Handle<StandardMaterial>>,
    beam_meshes: HashMap<u16, Handle<Mesh>>,
    beam_materials: HashMap<[u8; 3], Handle<StandardMaterial>>,
    beam_tinted_materials: HashMap<(String, [u8; 3]), ModelMaterial>,
    spotlight_cone_mesh: Option<Handle<Mesh>>,
    spotlight_materials: HashMap<[u8; 3], Handle<StandardMaterial>>,
    corona_quad_mesh: Option<Handle<Mesh>>,
    corona_texture: Option<Handle<Image>>,
    /// Shared full-intensity [`StandardMaterial`] cache for dynamic `ET_CORONA` billboards (#372).
    corona_materials: FlareMaterials,
    mds_models: HashMap<String, Option<Arc<MdsModel>>>,
    /// Parsed `.md3` / `.mdc` models whose tags carry `CS_TAGCONNECTS` children.
    tag_models: HashMap<String, Option<Arc<Md3Model>>>,
    /// Parsed `.tag` files carrying `CS_TAGCONNECTS` vehicle tags (e.g. `churchhill.tag`).
    tag_files: HashMap<String, Option<Arc<TagFile>>>,
    /// Cached frame-0 static MD3/MDC LOD meshes and template materials keyed by
    /// `(lowercase_model_path, lowercase_skin_path)`.
    static_models: HashMap<(String, String), Arc<LiveModelParts>>,
    /// Cached per-VFS availability of external `.md3` / `.mdc` / `.mds` models with drawable
    /// surfaces (#382 graceful fallback on missing art).
    model_available: HashMap<String, bool>,
    /// Festive props drawn in place of stock world models while seasonal swaps are on (#23-#25).
    seasonal_props: Option<Arc<SeasonalPropSet>>,
}

/// Frame-0 meshes and shared template materials of a vertex model and its `_1` / `_2` LODs.
#[derive(Debug, Default)]
struct LiveModelParts {
    /// Parts per LOD (`lods[0]` = full detail); empty when the model failed to load.
    lods: Vec<Vec<(Handle<Mesh>, ModelMaterial)>>,
    /// Unscaled frame-0 bounding radius of the full-detail model (`R_ComputeLOD`).
    radius: f32,
    /// The model file failed to load (missing or unparsable): spawners draw the "ERROR"
    /// marker instead (#27). `false` for a loaded model with no drawable surface.
    missing: bool,
}

impl LiveAssets {
    fn sync_vfs(&mut self, vfs: &Arc<etgold_vfs::Vfs>) {
        let id = Arc::as_ptr(vfs) as usize;
        if id != self.vfs_id {
            self.vfs_id = id;
            self.mds_models.clear();
            self.tag_models.clear();
            self.tag_files.clear();
            self.static_models.clear();
            self.model_available.clear();
            self.corona_texture = None;
            self.corona_materials.clear();
            self.beam_materials.clear();
            self.beam_tinted_materials.clear();
            self.spotlight_materials.clear();
        }
    }

    /// Drops cached map-scoped models and effect materials when the map changes or unloads, so
    /// their meshes and materials can be freed with the old map (#204, #372).
    fn sync_map(&mut self, bsp: Option<&Arc<etgold_bsp::BspMap>>) {
        let id = bsp.map_or(0, |b| Arc::as_ptr(b) as usize);
        if id != self.map_id {
            self.map_id = id;
            self.static_models.clear();
            self.mds_models.clear();
            self.beam_materials.clear();
            self.beam_tinted_materials.clear();
            self.spotlight_materials.clear();
            self.corona_materials.clear();
        }
    }

    /// Drops cached GPU handles whenever [`TextureCache::epoch`] bumps (`vid_restart`, #372).
    fn sync_texture_epoch(&mut self, epoch: u64) {
        if epoch != self.texture_epoch {
            self.texture_epoch = epoch;
            self.static_models.clear();
            self.corona_texture = None;
            self.corona_materials.clear();
            self.beam_materials.clear();
            self.beam_tinted_materials.clear();
            self.spotlight_materials.clear();
        }
    }

    fn mds_model(&mut self, vfs: &etgold_vfs::Vfs, path: &str) -> Option<Arc<MdsModel>> {
        self.mds_models
            .entry(path.to_ascii_lowercase())
            .or_insert_with(|| {
                MdsModel::load_from_vfs(vfs, path)
                    .map_err(|err| warn!(path, %err, "failed to load .mds model"))
                    .ok()
                    .map(Arc::new)
            })
            .clone()
    }

    fn tag_file(&mut self, vfs: &etgold_vfs::Vfs, path: &str) -> Option<Arc<TagFile>> {
        self.tag_files
            .entry(path.to_ascii_lowercase())
            .or_insert_with(|| {
                TagFile::load_from_vfs(vfs, path)
                    .map_err(|err| debug!(path, %err, "failed to load .tag file"))
                    .ok()
                    .map(Arc::new)
            })
            .clone()
    }

    /// `trap_R_LerpTag`: `tag` of `path` (`.md3` / `.mdc` / `.mds` / `.tag`) lerped between the
    /// `(old_frame, frame, backlerp)` the parent is drawn with, in model space (`None` when the
    /// model or the tag is missing). Also falls back to a sibling `.tag` file when an `.md3`/`.mdc`
    /// vehicle model does not embed the requested tag (e.g. `tag_player`).
    fn tag_pose(
        &mut self,
        vfs: &etgold_vfs::Vfs,
        path: &str,
        (old_frame, frame, backlerp): (i32, i32, f32),
        tag: &str,
    ) -> Option<(glam::Vec3, glam::Mat3)> {
        if tag.is_empty() {
            return None;
        }
        if is_tag_file_path(path) {
            let file = self.tag_file(vfs, path)?;
            let found = file.get(tag)?;
            return Some((found.origin, found.axis));
        }
        let old_frame = old_frame.max(0) as usize;
        let frame = frame.max(0) as usize;
        if is_mds_model_path(path) {
            let model = self.mds_model(vfs, path)?;
            let f = frame.min(model.frames.len().saturating_sub(1));
            let pose = model
                .evaluate_pose(f, f, 0.0, f, f, 0.0, glam::Vec3::ZERO)
                .ok()?;
            let tag = model.evaluate_tag_pose(tag, &pose)?;
            return Some((tag.origin, tag.axis));
        }
        let model = self
            .tag_models
            .entry(path.to_ascii_lowercase())
            .or_insert_with(|| {
                Md3Model::load_from_vfs(vfs, path)
                    .map_err(|err| debug!(path, %err, "failed to load tag model"))
                    .ok()
                    .map(Arc::new)
            })
            .clone();
        if let Some(model) = model {
            let last = model.frames.len().saturating_sub(1);
            if let Some(pose) =
                model.interpolate_tag_pose(tag, old_frame.min(last), frame.min(last), backlerp)
            {
                return Some((pose.origin, pose.axis));
            }
        }
        // Fallback: companion `.tag` file sharing the model's stem (`churchhill.md3` -> `.tag`).
        let stem = path.rsplit_once('.').map_or(path, |(s, _)| s);
        let sibling = format!("{stem}.tag");
        let file = self.tag_file(vfs, &sibling)?;
        let found = file.get(tag)?;
        Some((found.origin, found.axis))
    }
}

/// Reusable per-frame scratch buffers for [`sync_live_entities_system`].
#[derive(Default)]
pub struct LiveSyncScratch {
    interpolated: HashMap<i32, usize>,
    seen: HashSet<i32>,
    /// `(inline model index, entity number, pose)` of every brush drawn this frame.
    brush_poses: Vec<(usize, i32, Transform)>,
    /// Pose of the BSP-placed (pre-spawned) [`InlineBrushModel`] parts by model index.
    placed_brush_poses: HashMap<usize, Transform>,
    /// `EntitySync` index by entity number.
    syncs: HashMap<i32, usize>,
    /// Resolved `CS_TAGCONNECTS` poses (`None`: hidden, like `CG_AddEntityToTag` failing).
    attached: HashMap<i32, Option<(glam::Vec3, glam::Vec3)>>,
    /// Entities with a scripted dlight this frame.
    lit: HashSet<i32>,
    /// `(model index, entity number, pose)` of brushes drawn with [`CONSTRUCTION_SHADER`].
    construction_brushes: Vec<(usize, i32, Transform)>,
    /// Animated vertex model frames drawn this frame (swapped into [`LiveWorld`]).
    model_frames: HashMap<i32, (i32, i32, f32)>,
    /// `(entity number, ET origin, effect1Time)` of dynamite this frame.
    dynamite: Vec<(i32, glam::Vec3, i32)>,
    /// Scripted (`CS_DLIGHTS`) and dynamite (`CG_DynamiteTrail`) lights this frame.
    lights: Vec<FrameLight>,
    /// Rifle grenade entity numbers seen this frame (prunes [`LiveWorld::rifle_grenade_dirs`]).
    seen_riflenades: HashSet<i32>,
    /// Tank-top MG nests resolved this frame.
    tank_bits: Vec<TankBitsFrame>,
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

impl LiveWorld {
    /// Sets (or clears) the seasonal props drawn in place of stock world models (#23-#25) and,
    /// when that changes, despawns every live entity drawing a swappable model so the next sync
    /// rebuilds it.
    pub fn set_seasonal_props(
        &mut self,
        props: Option<Arc<SeasonalPropSet>>,
        commands: &mut Commands,
    ) {
        let unchanged = match (&self.assets.seasonal_props, &props) {
            (None, None) => true,
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            _ => false,
        };
        if unchanged {
            return;
        }
        self.assets.seasonal_props = props;
        self.spawned.retain(|_, (entity, visual)| {
            let swappable = visual
                .model_path()
                .is_some_and(|p| SeasonalProp::for_model_path(p).is_some());
            if swappable {
                commands.entity(*entity).try_despawn();
            }
            !swappable
        });
    }

    /// Despawns every live player character so the next sync rebuilds it (seasonal hats
    /// switching on or off, #22).
    pub fn despawn_characters(&mut self, commands: &mut Commands) {
        self.spawned.retain(|_, (entity, visual)| {
            let character = matches!(visual, LiveVisual::Character { .. });
            if character {
                commands.entity(*entity).try_despawn();
            }
            !character
        });
    }
}

/// Last drawn pose of an airstrike plane (`ET_AIRSTRIKE_PLANE`, `TR_LINEAR`).
#[derive(Debug, Clone, Copy, PartialEq)]
struct AirstrikeFlight {
    /// `cg.time` the plane was first drawn.
    first_seen_ms: i32,
    /// `cg.time` of the last drawn pose.
    last_ms: i32,
    /// Last drawn ET origin.
    origin: glam::Vec3,
    /// `pos.trDelta` (ET units / s).
    velocity: glam::Vec3,
    /// Last drawn ET angles.
    angles: glam::Vec3,
    /// Bevy scale (`airstrikePlaneScale_*`).
    scale: Vec3,
    /// Propeller animation.
    anim: FrameAnim,
}

/// A freed airstrike plane continuing its run client-side.
#[derive(Debug, Clone, Copy)]
struct AirstrikeFlyout {
    entity: Entity,
    flight: AirstrikeFlight,
}

/// `CG_MovePlane` draws `time >= 0`. ETGold also draws the `time == -1` pre-roll between the
/// plane's spawn and its first bomb on its exact `TR_LINEAR` path; `-2` and below stay hidden
/// (older ET:Legacy "sky box is totally wrong, don't draw the plane").
const fn airstrike_plane_drawn(time: i32) -> bool {
    time >= -1
}

/// Opacity of a plane `since_ms` after it first appeared (smoothstep from 0 to 1).
fn airstrike_fade_in_alpha(since_ms: i32) -> f32 {
    let x = (since_ms as f32 / AIRSTRIKE_FADE_IN_MS as f32).clamp(0.0, 1.0);
    x * x * (3.0 - 2.0 * x)
}

/// ET `(origin, angles, opacity)` of a freed plane `t` seconds into its fly-out: it keeps its
/// heading, throttles up and climbs away, then fades out. `None` once it is gone.
fn airstrike_flyout_pose(f: &AirstrikeFlight, t: f32) -> Option<(glam::Vec3, glam::Vec3, f32)> {
    let speed = f.velocity.length();
    if !(t.is_finite() && t < AIRSTRIKE_FLYOUT_SECS && speed.is_finite() && speed >= 1.0) {
        return None;
    }
    let t = t.max(0.0);
    let ramp_t = AIRSTRIKE_FLYOUT_RAMP_SECS;
    // `ramp(t) = min(t / R, 1)` and its integral, so position and attitude stay continuous.
    let ramp = (t / ramp_t).min(1.0);
    let ramp_int = if t < ramp_t {
        t * t / (2.0 * ramp_t)
    } else {
        ramp_t / 2.0 + (t - ramp_t)
    };
    let dir = f.velocity / speed;
    let along = speed * (t + AIRSTRIKE_FLYOUT_SPEEDUP * ramp_int);
    let up = speed * AIRSTRIKE_FLYOUT_CLIMB * ramp_int;
    let origin = f.origin + dir * along + glam::Vec3::Z * up;
    // Nose up is negative pitch.
    let pitch = -(AIRSTRIKE_FLYOUT_CLIMB * ramp)
        .atan2(1.0 + AIRSTRIKE_FLYOUT_SPEEDUP * ramp)
        .to_degrees();
    let angles = glam::Vec3::new(f.angles.x + pitch, f.angles.y, f.angles.z);
    let fade = ((t - AIRSTRIKE_FLYOUT_FADE_SECS)
        / (AIRSTRIKE_FLYOUT_SECS - AIRSTRIKE_FLYOUT_FADE_SECS))
        .clamp(0.0, 1.0);
    let alpha = 1.0 - fade * fade * (3.0 - 2.0 * fade);
    Some((origin, angles, alpha))
}

/// Spawned `mg42nestbase` / `mg42nest` / gun model roots of one tank's mounted MG.
#[derive(Debug, Clone, Copy)]
struct TankBitsNodes {
    base: Entity,
    upper: Entity,
    gun: Entity,
    /// Mesh holders under `upper` / `gun`: the first-person hide toggles these, because
    /// `pvs_visibility_system` owns the roots' `Visibility` (they carry the tank's `PvsCluster`).
    top_meshes: [Entity; 2],
    browning: bool,
    /// Nest and gun hidden for the first-person gunner (the viewmodel replaces them).
    top_hidden: bool,
    /// Gunner recorded on the gun's [`MountedGunAnchor`].
    gunner: Option<i32>,
}

/// One mounted-gun `script_mover`'s tank-top MG nest this frame (`CG_Mover_PostProcess`).
#[derive(Debug, Clone, Copy)]
struct TankBitsFrame {
    mover: i32,
    tank: i32,
    gunner: Option<i32>,
    browning: bool,
    poses: TankBitsPoses,
    /// Gun-model `tag_flash` (`mountedMG42Flash` relative to `mountedMG42`).
    flash_tag: (glam::Vec3, glam::Mat3),
}

/// Stock 3D muzzle flash model for mounted MG42 / AA / tank MGs (`cgs.media.mg42muzzleflash`).
const MG42_MUZZLE_FLASH_MODEL: &str = "models/weapons2/machinegun/mg42_flash.md3";

/// Tracked child node for a mounted gun's 3D `mg42muzzleflash` and [`MuzzleAnchor`] (#399).
#[derive(Debug, Clone, Copy)]
struct MountedFlashState {
    parent: Entity,
    node: Entity,
    anchor_entity: i32,
    visible: bool,
    local: Transform,
    fired_ms: Option<i32>,
}

/// Placement, scale, and gunner/anchor ownership for a mounted 3D `mg42muzzleflash` (#399).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MountedFlashSpec {
    /// Server entity number written to [`MuzzleAnchor::entity_num`].
    pub anchor_entity: i32,
    /// Shooter entity number checked for fire events this frame.
    pub shooter_entity: i32,
    /// Local Z-up offset from the parent entity (`+40*X` on `ET_MG42_BARREL`, barrel tip on
    /// `ET_AAGUN`, tank MG flash offset on 3P `EF_MOUNTEDTANK` gunners).
    pub local_pos_et: glam::Vec3,
    /// Uniform scale (`0.45` 1P MG42, `0.9` 3P MG42/AA, `0.85` 3P tank MG; `cg_weapons.c`).
    pub scale: f32,
}

/// Effective render angles for a model entity (`CG_General`, `cg_ents.c:404-429`): `ET_MG42_BARREL`
/// and `ET_AAGUN` track `ps.viewangles` whenever the viewed client (`ps.client_num`, including a
/// spectated gunner) is viewlocked onto the gun (#399).
#[must_use]
pub fn mounted_barrel_render_angles(
    e_type: i32,
    other_entity_num: i32,
    lerp_angles: glam::Vec3,
    ps_client_num: i32,
    ps_viewlocked: i32,
    ps_viewangles: glam::Vec3,
) -> glam::Vec3 {
    if matches!(e_type, ET_MG42_BARREL | ET_AAGUN)
        && other_entity_num == ps_client_num
        && ps_viewlocked != 0
    {
        ps_viewangles
    } else {
        lerp_angles
    }
}

/// Render origin of a stationary MG42 / AA gunner (`CG_Player`, `cg_players.c:2860-2894`): the
/// body is clamped `36` (`40` on the AA gun) units behind the gun they man along their view
/// `angles_deg`, keeping their height, so it stays glued behind the barrel between the server's
/// `clamp_playerbehindgun` updates. Other players (and tank gunners) keep `origin`.
#[must_use]
pub fn mounted_gunner_origin(
    entity_num: i32,
    e_flags: i32,
    origin: glam::Vec3,
    angles_deg: glam::Vec3,
    entities: &[InterpolatedEntity],
) -> glam::Vec3 {
    if e_flags & EF_MOUNTEDTANK != 0 || e_flags & (EF_MG42_ACTIVE | EF_AAGUN_ACTIVE) == 0 {
        return origin;
    }
    let Some(gun) = entities.iter().find(|g| {
        matches!(g.e_type, ET_MG42_BARREL | ET_AAGUN) && g.state.other_entity_num == entity_num
    }) else {
        return origin;
    };
    let back = if e_flags & EF_AAGUN_ACTIVE != 0 {
        -40.0
    } else {
        -36.0
    };
    let mut clamped = gun.origin + angles_to_axis(angles_deg).x_axis * back;
    clamped.z = origin.z;
    if clamped.is_finite() { clamped } else { origin }
}

/// `BG_AdjustAAGunMuzzleForBarrel` (`bg_misc.c:4189`) as a local Z-up offset (`+X` forward,
/// `+Y` left): the AA gun fires its four barrels in turn, and `modelindex2` has already advanced
/// past the barrel that just fired (`(modelindex2 + 3) % 4`).
#[must_use]
pub fn aa_gun_barrel_offset(barrel: i32) -> glam::Vec3 {
    match barrel.rem_euclid(4) {
        0 => glam::Vec3::new(64.0, -20.0, 40.0),
        1 => glam::Vec3::new(64.0, -20.0, 20.0),
        2 => glam::Vec3::new(64.0, 20.0, 40.0),
        _ => glam::Vec3::new(64.0, 20.0, 20.0),
    }
}

/// Resolves whether a live entity carries a mounted 3D `mg42muzzleflash` + [`MuzzleAnchor`]
/// (`CG_AddPlayerWeapon`, `cg_weapons.c:1380-1460`, #399).
#[must_use]
pub fn mounted_flash_spec(
    entity_num: i32,
    e_type: i32,
    e_flags: i32,
    other_entity_num: i32,
    modelindex2: i32,
    ps_client_num: i32,
    third_person: bool,
) -> Option<MountedFlashSpec> {
    if e_type == ET_MG42_BARREL {
        let gunner = (0..MAX_CLIENTS)
            .contains(&other_entity_num)
            .then_some(other_entity_num);
        let anchor_entity = gunner.unwrap_or(entity_num);
        let scale = if gunner == Some(ps_client_num) && !third_person {
            0.45
        } else {
            0.9
        };
        return Some(MountedFlashSpec {
            anchor_entity,
            shooter_entity: anchor_entity,
            local_pos_et: glam::Vec3::new(40.0, 0.0, 0.0),
            scale,
        });
    }
    if e_type == ET_AAGUN {
        let gunner = (0..MAX_CLIENTS)
            .contains(&other_entity_num)
            .then_some(other_entity_num);
        let anchor_entity = gunner.unwrap_or(entity_num);
        return Some(MountedFlashSpec {
            anchor_entity,
            shooter_entity: anchor_entity,
            local_pos_et: aa_gun_barrel_offset((modelindex2 + 3).rem_euclid(4)),
            scale: 0.9,
        });
    }
    if e_type == ET_PLAYER
        && (e_flags & EF_MOUNTEDTANK) != 0
        && (entity_num != ps_client_num || third_person)
    {
        return Some(MountedFlashSpec {
            anchor_entity: entity_num,
            shooter_entity: entity_num,
            local_pos_et: glam::Vec3::new(48.0, -8.0, 40.0),
            scale: MOUNTED_TANK_FLASH_SCALE_3P,
        });
    }
    None
}

/// Marker of a live-only inline brush submodel part spawned by [`sync_live_brush_instances`].
#[derive(Component, Debug, Clone, Copy, PartialEq, Eq)]
pub struct LiveBrushInstance {
    /// Server entity number drawing the submodel.
    pub entity_num: i32,
    /// Inline model index (`*N`).
    pub model_index: usize,
}

/// Transforms of [`LiveBrushInstance`] parts (disjoint from every other live query).
type LiveBrushInstanceQuery<'w, 's> = Query<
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
    placed: Query<
        'w,
        's,
        (
            &'static InlineBrushModel,
            &'static mut Transform,
            &'static mut Visibility,
        ),
        Without<LiveEntity>,
    >,
    added: Query<'w, 's, (), (Added<InlineBrushModel>, Without<LiveEntity>)>,
    instances: LiveBrushInstanceQuery<'w, 's>,
}

/// Spins BSP-placed brush movers left rotating at match start (`setrotation` / `START_ON`
/// `func_rotating`: Battery's lighthouse beam, radar dish and fans) while no live server or demo
/// drives entity poses (offline `/map`, Map Explore). Live snapshots own the pose otherwise.
pub fn spin_offline_brushes_system(
    frame: Res<LiveFrame>,
    time: Res<Time>,
    mut spinners: Query<
        (&OfflineSpin, &mut Transform),
        (With<InlineBrushModel>, Without<LiveEntity>),
    >,
) {
    if frame.active {
        return;
    }
    let elapsed = time.elapsed_secs_f64();
    for (spin, mut transform) in &mut spinners {
        transform.rotation = spin.rotation_at(elapsed);
    }
}

/// Bevy rotation for a model whose local ET forward (`+X`) should face `angles_deg`.
#[must_use]
pub fn model_rotation(angles_deg: glam::Vec3) -> Quat {
    // `et_angles_to_bevy_quat` faces `-Z`; model space keeps ET forward on Bevy `+X`.
    et_angles_to_bevy_quat(angles_deg) * Quat::from_rotation_y(FRAC_PI_2)
}

/// Orthonormal ET Z-up basis (`[forward, left, up]`) for a landmine marker flag
/// (`CG_DrawMineMarkerFlag`, #318): the server encodes `vectoangles(groundNormal)` in the mine's
/// angles so `axis[0]` is `groundNormal` (laying the mine disc flat), while the marker flag
/// stands upright with `axis[2] = groundNormal` and horizontal axes perpendicular to it.
#[must_use]
pub fn mine_flag_axis(angles_deg: glam::Vec3) -> glam::Mat3 {
    let up = angles_to_axis(angles_deg)
        .x_axis
        .normalize_or(glam::Vec3::Z);
    let (sy, cy) = angles_deg.y.to_radians().sin_cos();
    let ref_fwd = glam::Vec3::new(cy, sy, 0.0);
    let left = up.cross(ref_fwd);
    let left = if left.length_squared() > 1e-6 {
        left.normalize()
    } else {
        let fallback = if up.z.abs() < 0.9 {
            glam::Vec3::Z
        } else {
            glam::Vec3::X
        };
        up.cross(fallback).normalize()
    };
    let forward = left.cross(up).normalize();
    glam::Mat3::from_cols(forward, left, up)
}

/// Bevy rotation placing a landmine marker flag upright along the ground normal encoded in
/// `angles_deg` (`CG_DrawMineMarkerFlag`, #318).
#[must_use]
pub fn mine_flag_rotation(angles_deg: glam::Vec3) -> Quat {
    et_axis_to_bevy_rotation(mine_flag_axis(angles_deg))
}

/// Minimum squared magnitude for an ET-space travel direction vector to be considered non-zero.
const MIN_TRAVEL_LEN_SQ: f32 = 1e-6;

/// Whether `weapon` is a mortar shell (`CG_Missile` travel-direction alignment, #393).
#[must_use]
pub const fn is_mortar_weapon(weapon: i32) -> bool {
    matches!(
        weapon,
        WP_MAPMORTAR | WP_MORTAR | WP_MORTAR_SET | WP_MORTAR2 | WP_MORTAR2_SET
    )
}

/// Whether `weapon` is a rifle grenade (`WEAPON_TYPE_RIFLENADE`, `CG_LerpRifleGrenadeDir`, #393).
#[must_use]
pub const fn is_riflenade_weapon(weapon: i32) -> bool {
    matches!(weapon, WP_GPG40 | WP_M7)
}

/// Per-entity smoothed travel direction for airborne rifle grenades (`CG_LerpRifleGrenadeDir`,
/// #393): snaps to the new velocity vector whenever `pos.tr_time` changes (launch or bounce) and
/// smoothly tracks gravity curvature in 10 ms steps between bounces.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct RifleGrenadeDirState {
    tr_time: i32,
    last_time_ms: i32,
    dir: glam::Vec3,
}

impl RifleGrenadeDirState {
    /// Updates the tracked ET-space unit travel direction and returns it (`None` when no valid
    /// travel vector has been observed).
    pub fn update(
        &mut self,
        tr_time: i32,
        now_ms: i32,
        velocity_et: glam::Vec3,
    ) -> Option<glam::Vec3> {
        const STEP_MS: i32 = 10;
        const STEP_FRAC: f32 = 0.1;
        const MAX_STEPS: i32 = 20;

        let target = (velocity_et.is_finite() && velocity_et.length_squared() > MIN_TRAVEL_LEN_SQ)
            .then(|| velocity_et.normalize());

        let has_dir = self.dir.is_finite() && self.dir.length_squared() > MIN_TRAVEL_LEN_SQ;
        if self.tr_time != tr_time || !has_dir {
            self.tr_time = tr_time;
            self.last_time_ms = now_ms;
            if let Some(target_dir) = target {
                self.dir = target_dir;
            }
        }

        let Some(target_dir) = target else {
            return (self.dir.is_finite() && self.dir.length_squared() > MIN_TRAVEL_LEN_SQ)
                .then(|| self.dir.normalize());
        };

        let elapsed = now_ms.saturating_sub(self.last_time_ms);
        if elapsed < 0 {
            self.last_time_ms = now_ms;
            return Some(self.dir);
        }
        if elapsed >= STEP_MS {
            let steps = (elapsed / STEP_MS).min(MAX_STEPS);
            for _ in 0..steps {
                let blended = self.dir * (1.0 - STEP_FRAC) + target_dir * STEP_FRAC;
                if blended.is_finite() && blended.length_squared() > MIN_TRAVEL_LEN_SQ {
                    self.dir = blended.normalize();
                } else {
                    self.dir = target_dir;
                    break;
                }
            }
            self.last_time_ms = now_ms;
        }
        Some(self.dir)
    }
}

/// Orthonormal ET Z-up basis (`[forward, left, up]`) whose local `+X` (`forward`) points along
/// `forward_et`, with an optional axial roll `spin_deg` around `forward_et` (matching Q3 /
/// ET:Legacy `RotateAroundDirection`, #393).
#[must_use]
pub fn missile_axis_from_forward(forward_et: glam::Vec3, spin_deg: f32) -> glam::Mat3 {
    let forward = if forward_et.is_finite() && forward_et.length_squared() > MIN_TRAVEL_LEN_SQ {
        forward_et.normalize()
    } else {
        glam::Vec3::Z
    };
    let ref_up = if forward.z.abs() < 0.99 {
        glam::Vec3::Z
    } else {
        glam::Vec3::X
    };
    let left_base = ref_up.cross(forward).normalize();
    let up_base = forward.cross(left_base).normalize();
    let (left, up) = if spin_deg.is_finite() && spin_deg != 0.0 {
        let (s, c) = spin_deg.to_radians().sin_cos();
        let left = (left_base * c + up_base * s).normalize();
        let up = forward.cross(left).normalize();
        (left, up)
    } else {
        (left_base, up_base)
    };
    glam::Mat3::from_cols(forward, left, up)
}

/// Picks a finite, non-zero ET-space travel direction vector from evaluated trajectory velocity,
/// falling back to `origin - pos.tr_base` (when allowed) and `pos.tr_delta`.
fn pick_travel_vector(
    velocity_et: glam::Vec3,
    state: Option<&EntityState>,
    origin_et: glam::Vec3,
    allow_origin_delta: bool,
) -> Option<glam::Vec3> {
    if velocity_et.is_finite() && velocity_et.length_squared() > MIN_TRAVEL_LEN_SQ {
        return Some(velocity_et);
    }
    if let Some(s) = state {
        if allow_origin_delta {
            let delta = origin_et - s.pos.tr_base;
            if delta.is_finite() && delta.length_squared() > MIN_TRAVEL_LEN_SQ {
                return Some(delta);
            }
        }
        if s.pos.tr_delta.is_finite() && s.pos.tr_delta.length_squared() > MIN_TRAVEL_LEN_SQ {
            return Some(s.pos.tr_delta);
        }
    }
    None
}

/// Computes the Bevy rotation for a missile entity (`CG_Missile`, #393).
///
/// Airborne mortar shells and rifle grenades align their local `+X` axis to their ET-space travel
/// direction (with smoothed direction tracking and bounce snaps for rifle grenades, and safe
/// fallbacks for unset or near-zero velocity/delta). Any other missile whose networked
/// `lerpAngles` are zero (stationary planted landmines, dynamite, satchels, rockets, grenades)
/// follows `CG_Missile`'s `VectorNormalize2(s1->pos.trDelta, ent.axis[0])` fallback to `+Z` up
/// with `RotateAroundDirection` spin (`cg.time / 4` airborne, `s1->time` stationary), standing
/// `landmine.md3`'s local `+X` height axis upright so buried / triggered mines (`origin.z -= 8`)
/// poke above the ground instead of sinking sideways below it. Missiles with explicit non-zero
/// `angles_deg` keep [`model_rotation`].
#[must_use]
pub fn missile_model_rotation(
    weapon: i32,
    angles_deg: glam::Vec3,
    origin_et: glam::Vec3,
    velocity_et: glam::Vec3,
    state: Option<&EntityState>,
    cg_time_ms: i32,
    riflenade_state: Option<&mut RifleGrenadeDirState>,
) -> Quat {
    let tr_type = state.map_or(TrajectoryType::Stationary, |s| s.pos.tr_type);
    let airborne = tr_type != TrajectoryType::Stationary;

    if is_riflenade_weapon(weapon) {
        let travel = pick_travel_vector(velocity_et, state, origin_et, false);
        let dir = if let Some(rg) = riflenade_state {
            let tr_time = state.map_or(0, |s| s.pos.tr_time);
            rg.update(tr_time, cg_time_ms, travel.unwrap_or(glam::Vec3::ZERO))
        } else {
            travel.map(glam::Vec3::normalize)
        };
        if let Some(dir) = dir {
            let spin = if airborne {
                cg_time_ms as f32 * 0.25
            } else {
                state.map_or(0.0, |s| s.time as f32)
            };
            return et_axis_to_bevy_rotation(missile_axis_from_forward(dir, spin));
        }
        return model_rotation(angles_deg);
    }

    if is_mortar_weapon(weapon) && airborne {
        let dir = pick_travel_vector(velocity_et, state, origin_et, true)
            .map(glam::Vec3::normalize)
            .or_else(|| {
                let angles_set = angles_deg.is_finite() && angles_deg.length_squared() > 1e-6;
                if angles_set {
                    None
                } else {
                    Some(glam::Vec3::Z)
                }
            });
        return match dir {
            Some(dir) => {
                let spin = cg_time_ms as f32 * 0.25;
                et_axis_to_bevy_rotation(missile_axis_from_forward(dir, spin))
            }
            None => model_rotation(angles_deg),
        };
    }

    let angles_set = angles_deg.is_finite() && angles_deg.length_squared() > MIN_TRAVEL_LEN_SQ;
    if !angles_set {
        let dir = state
            .map(|s| s.pos.tr_delta)
            .filter(|d| d.is_finite() && d.length_squared() > MIN_TRAVEL_LEN_SQ)
            .map_or(glam::Vec3::Z, glam::Vec3::normalize);
        let spin = if airborne {
            cg_time_ms as f32 * 0.25
        } else {
            state.map_or(0.0, |s| s.time as f32)
        };
        return et_axis_to_bevy_rotation(missile_axis_from_forward(dir, spin));
    }

    model_rotation(angles_deg)
}

/// Vertical FOV (radians) for a horizontal FOV (degrees) at `aspect` (width / height).
#[must_use]
pub fn vertical_fov_rad(fov_x_deg: f32, aspect: f32) -> f32 {
    let half_x = (fov_x_deg.clamp(1.0, 179.0) * 0.5).to_radians();
    2.0 * (half_x.tan() / aspect.max(0.01)).atan()
}

/// [`player_capsule_material`] cache key of `team`.
const fn team_key(team: CgTeam) -> &'static str {
    match team {
        CgTeam::Axis => "axis",
        CgTeam::Allies => "allies",
        CgTeam::Spectator => "spectator",
        CgTeam::Free => "free",
    }
}

fn team_color(team: CgTeam) -> Color {
    match team {
        CgTeam::Axis => Color::srgb(0.70, 0.16, 0.12),
        CgTeam::Allies => Color::srgb(0.18, 0.34, 0.72),
        CgTeam::Spectator | CgTeam::Free => Color::srgb(0.5, 0.5, 0.5),
    }
}

#[inline]
fn ends_with_ignore_ascii_case(s: &str, suffix: &str) -> bool {
    s.len() >= suffix.len()
        && s.as_bytes()[s.len() - suffix.len()..].eq_ignore_ascii_case(suffix.as_bytes())
}

/// Whether a server model path is a vertex model the bridge can load (`.md3`, or `.mdc`
/// which `Md3Model::load_from_vfs` falls back to).
#[must_use]
pub fn is_vertex_model_path(path: &str) -> bool {
    ends_with_ignore_ascii_case(path, ".md3") || ends_with_ignore_ascii_case(path, ".mdc")
}

/// Whether a server model path is a legacy combined skeletal `.mds` model.
#[must_use]
pub fn is_mds_model_path(path: &str) -> bool {
    ends_with_ignore_ascii_case(path, ".mds")
}

/// Whether a server model path is a supported `.md3`, `.mdc`, or `.mds` model.
#[must_use]
pub fn is_renderable_model_path(path: &str) -> bool {
    is_vertex_model_path(path) || is_mds_model_path(path)
}

/// Whether a server model path is a W:ET `.tag` file (`churchhill.tag`, `blitzbody.tag`, ...).
#[must_use]
pub fn is_tag_file_path(path: &str) -> bool {
    ends_with_ignore_ascii_case(path, ".tag")
}

/// Unpack a Q3 packed RGB integer (`dl_intensity` / `constant_light`) into `[r, g, b]`,
/// falling back to `default` when zero.
#[must_use]
fn unpack_packed_rgb(packed: i32, default: [u8; 3]) -> [u8; 3] {
    if packed == 0 {
        return default;
    }
    let u = packed as u32;
    let r = (u & 0xFF) as u8;
    let g = ((u >> 8) & 0xFF) as u8;
    let b = ((u >> 16) & 0xFF) as u8;
    if r == 0 && g == 0 && b == 0 {
        default
    } else {
        [r, g, b]
    }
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

/// Bundled asset resources for [`sync_live_entities_system`].
#[derive(SystemParam)]
pub struct WorldModelAssets<'w> {
    meshes: ResMut<'w, Assets<Mesh>>,
    materials: ResMut<'w, Assets<StandardMaterial>>,
    q3_materials: ResMut<'w, Assets<Q3EnhancedMaterial>>,
    material_animations: ResMut<'w, Q3MaterialAnimations>,
    images: ResMut<'w, Assets<Image>>,
    textures: ResMut<'w, TextureCache>,
    settings: Res<'w, RenderSettings>,
    material_cache: ResMut<'w, ModelMaterialCache>,
    /// BSP for live entity PVS clusters (#214).
    loaded_map: Option<Res<'w, LoadedMapAssets>>,
    /// `r_dynamiclight` (#286).
    render_cvars: Option<Res<'w, crate::render::image_quality::RenderCvarState>>,
    /// `cg_drawAirstrikePlanes`.
    cvars: Option<Res<'w, CvarStore>>,
}

/// Per-entity animated model instances of [`sync_live_entities_system`].
#[derive(SystemParam)]
pub struct LiveModelInstances<'w, 's> {
    mds: Query<'w, 's, (&'static mut MdsModelInstance, &'static InheritedVisibility)>,
    vertex: Query<
        'w,
        's,
        (
            &'static mut VertexModelInstance,
            &'static InheritedVisibility,
        ),
    >,
}

/// Static frame-0 meshes of `path` and its LODs (`Md3LodSet`) routed through
/// [`Q3EnhancedMaterial`] when scripted in `ShaderLibrary`, cached per `(model_path, skin_path)`
/// in [`LiveAssets`] so projectiles, pickups, and props share GPU vertex buffers and the shared
/// [`ModelMaterialCache`] template materials (#206). Lightgrid lighting swaps in shared variants
/// from one [`LightgridLit`] on the entity root, so templates are never cloned per instance.
fn model_parts_q3(
    assets: &mut LiveAssets,
    weapons: &mut WeaponAssetCache,
    ctx: &mut Q3ModelAssetCtx<'_>,
    path: &str,
    skin: Option<&str>,
    shader: Option<&str>,
) -> Arc<LiveModelParts> {
    let Some(vfs) = ctx.vfs else {
        return Arc::default();
    };
    let mut look = skin.unwrap_or_default().to_ascii_lowercase();
    if let Some(shader) = shader {
        look.push('#');
        look.push_str(&shader.to_ascii_lowercase());
    }
    let key = (path.to_ascii_lowercase(), look);
    if let Some(parts) = assets.static_models.get(&key) {
        return Arc::clone(parts);
    }
    let built = Md3LodSet::load_from_vfs(vfs, path)
        .map_err(|err| warn!(path, %err, "failed to load live entity model"))
        .ok()
        .map(|set| {
            let skin_map = skin.and_then(|s| weapons.skin(vfs, s));
            let mut lods: Vec<_> = set
                .lods
                .iter()
                .map(|model| {
                    let parts: Vec<_> =
                        md3_parts_q3_custom(model, 0, skin_map.as_deref(), shader, ctx)
                            .into_iter()
                            .map(|(_, mesh, material)| (mesh, material))
                            .collect();
                    if parts.is_empty() && shader.is_some() {
                        md3_parts_q3_custom(model, 0, skin_map.as_deref(), None, ctx)
                            .into_iter()
                            .map(|(_, mesh, material)| (mesh, material))
                            .collect()
                    } else {
                        parts
                    }
                })
                .collect();
            // A LOD without drawable surfaces would make the model vanish at that distance.
            if let Some(empty) = lods.iter().position(Vec::is_empty) {
                lods.truncate(empty);
            }
            LiveModelParts {
                lods,
                radius: set.radius(0, glam::Vec3::ONE),
                missing: false,
            }
        })
        .unwrap_or(LiveModelParts {
            missing: true,
            ..LiveModelParts::default()
        });
    let built = Arc::new(built);
    assets.static_models.insert(key, Arc::clone(&built));
    built
}

/// Spawns one child per surface of `surfaces` under `parent`; `true` if any receives lightgrid
/// lighting (its template is swapped for the shared lightgrid variant).
fn spawn_surfaces(
    commands: &mut Commands,
    ctx: &Q3ModelAssetCtx<'_>,
    parent: Entity,
    surfaces: &[(Handle<Mesh>, ModelMaterial)],
    local: Transform,
    shadow_caster: bool,
) -> bool {
    let mut any_lit = false;
    for (mesh, material) in surfaces {
        let lit = material.receives_lightgrid(ctx.materials, ctx.q3_materials);
        any_lit |= lit;
        material.spawn_lightgrid_child(commands, mesh.clone(), local, parent, shadow_caster, lit);
    }
    any_lit
}

/// Spawns `parts` under `root` at `local`: one child per surface, or one level entity per LOD
/// driven by [`ModelLods`] (`render::gamemodels::update_model_lods_system`). Lit surfaces carry
/// their template and share one [`LightgridLit`] on `root`. A model that failed to load gets
/// the "ERROR" marker (#27). Returns `false` when the model loaded but has no drawable surface.
fn spawn_model_children(
    commands: &mut Commands,
    root: Entity,
    ctx: &mut Q3ModelAssetCtx<'_>,
    parts: &LiveModelParts,
    local: Transform,
    root_scale: Vec3,
    shadow_caster: bool,
) -> bool {
    if parts.missing {
        spawn_missing_model_marker(commands, ctx, root, local, MARKER_WIDTH);
        return true;
    }
    let Some(first) = parts.lods.first().filter(|lod| !lod.is_empty()) else {
        return false;
    };
    let mut any_lit = false;
    if parts.lods.len() < 2 {
        any_lit = spawn_surfaces(commands, ctx, root, first, local, shadow_caster);
    } else {
        let mut levels = Vec::with_capacity(parts.lods.len());
        for (lod, meshes) in parts.lods.iter().enumerate() {
            let visibility = if lod == 0 {
                Visibility::Inherited
            } else {
                Visibility::Hidden
            };
            let level = commands
                .spawn((Transform::IDENTITY, visibility, ChildOf(root)))
                .id();
            any_lit |= spawn_surfaces(commands, ctx, level, meshes, local, shadow_caster);
            levels.push(level);
        }
        commands.entity(root).insert(ModelLods {
            levels,
            radius: parts.radius * root_scale.abs().max_element(),
            active: 0,
        });
    }
    if any_lit {
        commands.entity(root).insert(LightgridLit::new());
    }
    true
}

/// Spawns a cabinet stand and up to `stock` supply packs placed on the stand's resolved tags
/// (`CG_Cabinet`, #380). Always spawns the stand even when supply art is missing, and bounds
/// spawned packs to the available tag poses.
#[allow(clippy::too_many_arguments)]
fn spawn_cabinet_parts(
    commands: &mut Commands,
    root: Entity,
    ctx: &mut Q3ModelAssetCtx<'_>,
    stand_parts: &LiveModelParts,
    item_parts: &LiveModelParts,
    tag_poses: &[Transform],
    stock: usize,
    root_scale: Vec3,
    shadow_caster: bool,
) -> usize {
    spawn_model_children(
        commands,
        root,
        ctx,
        stand_parts,
        Transform::IDENTITY,
        root_scale,
        shadow_caster,
    );
    if item_parts.lods.first().is_none_or(Vec::is_empty) {
        return 0;
    }
    let count = stock.min(tag_poses.len());
    let mut spawned = 0;
    for &local in &tag_poses[..count] {
        let slot = commands
            .spawn((local, Visibility::Inherited, ChildOf(root)))
            .id();
        if spawn_model_children(
            commands,
            slot,
            ctx,
            item_parts,
            Transform::IDENTITY,
            root_scale,
            shadow_caster,
        ) {
            spawned += 1;
        }
    }
    spawned
}

/// Conservative Bevy Y-up [`Aabb`](bevy::camera::primitives::Aabb) enclosing every finite ET-space
/// `(mins, maxs)` frame box (`None` when all frames are missing or degenerate, #356).
fn union_et_frame_bounds(
    frames: impl IntoIterator<Item = (glam::Vec3, glam::Vec3)>,
) -> Option<bevy::camera::primitives::Aabb> {
    let mut min = Vec3::splat(f32::INFINITY);
    let mut max = Vec3::splat(f32::NEG_INFINITY);
    for (f_min, f_max) in frames {
        if !f_min.is_finite() || !f_max.is_finite() {
            continue;
        }
        let p0 = et_to_bevy_pos(f_min);
        let p1 = et_to_bevy_pos(f_max);
        min = min.min(p0.min(p1));
        max = max.max(p0.max(p1));
    }
    if min.is_finite() && max.is_finite() && (max - min).length_squared() > 1e-6 {
        Some(bevy::camera::primitives::Aabb::from_min_max(min, max))
    } else {
        None
    }
}

/// Exact Bevy-space [`Aabb`](bevy::camera::primitives::Aabb) from a mesh's `ATTRIBUTE_POSITION`
/// vertices, used as a fallback when model frame bounds are degenerate (#356).
fn bevy_mesh_aabb(mesh: &Mesh) -> Option<bevy::camera::primitives::Aabb> {
    let bevy::mesh::VertexAttributeValues::Float32x3(positions) =
        mesh.attribute(Mesh::ATTRIBUTE_POSITION)?
    else {
        return None;
    };
    let mut min = Vec3::splat(f32::INFINITY);
    let mut max = Vec3::splat(f32::NEG_INFINITY);
    for &[x, y, z] in positions {
        let p = Vec3::new(x, y, z);
        if p.is_finite() {
            min = min.min(p);
            max = max.max(p);
        }
    }
    if min.is_finite() && max.is_finite() {
        Some(bevy::camera::primitives::Aabb::from_min_max(min, max))
    } else {
        None
    }
}

/// Spawns per-entity meshes of a multi-frame vertex model under `root` and inserts its
/// [`VertexModelInstance`]; `false` (spawning nothing) for single-frame or missing models,
/// which share the cached [`LiveModelParts`] instead.
#[allow(clippy::too_many_arguments)]
fn spawn_animated_model(
    commands: &mut Commands,
    weapons: &mut WeaponAssetCache,
    ctx: &mut Q3ModelAssetCtx<'_>,
    root: Entity,
    path: &str,
    skin: Option<&str>,
    shader: Option<&str>,
    shadow_caster: bool,
) -> bool {
    let Some(vfs) = ctx.vfs else {
        return false;
    };
    let Some(model) = weapons.model(vfs, path).filter(|m| m.frames.len() > 1) else {
        return false;
    };
    let frame_aabb = union_et_frame_bounds(model.frames.iter().map(|f| (f.mins, f.maxs)));
    let skin_map = skin.and_then(|s| weapons.skin(vfs, s));
    let mut surfaces = Vec::with_capacity(model.surfaces.len());
    let mut any_lit = false;
    for idx in 0..model.surfaces.len() {
        let Some(surface_shader) = model.resolve_shader(idx, skin_map.as_deref()) else {
            continue;
        };
        let Some(material) = model_material_q3(ctx, shader.unwrap_or(surface_shader)) else {
            continue;
        };
        let Ok(eval) = model.evaluate_surface(idx, 0, 0, 0.0) else {
            continue;
        };
        let bevy_mesh = evaluated_mesh_to_bevy_mesh(&eval);
        let aabb = frame_aabb.or_else(|| bevy_mesh_aabb(&bevy_mesh));
        let mesh = ctx.meshes.add(bevy_mesh);
        let lit = material.receives_lightgrid(ctx.materials, ctx.q3_materials);
        any_lit |= lit;
        let child = material.spawn_lightgrid_child(
            commands,
            mesh.clone(),
            Transform::IDENTITY,
            root,
            shadow_caster,
            lit,
        );
        if let Some(aabb) = aabb {
            commands
                .entity(child)
                .insert((aabb, bevy::camera::visibility::NoAutoAabb));
        }
        surfaces.push((idx, mesh));
    }
    if surfaces.is_empty() {
        return false;
    }
    if any_lit {
        commands.entity(root).insert(LightgridLit::new());
    }
    commands.entity(root).insert(VertexModelInstance {
        model,
        surfaces,
        lerp: ModelFrameLerp::default(),
        last: None,
        positions: Vec::new(),
        normals: Vec::new(),
    });
    true
}

/// Draws the festive prop standing in for the stock model at `path` (#23-#25), fitted to that
/// model's frame-0 bounds and placed at `local`, when seasonal swaps are on. Returns `false`
/// (spawning nothing) when there is no swap, so the caller draws the stock model.
#[allow(clippy::too_many_arguments)]
fn spawn_seasonal_swap(
    commands: &mut Commands,
    assets: &LiveAssets,
    weapons: &mut WeaponAssetCache,
    ctx: &mut Q3ModelAssetCtx<'_>,
    root: Entity,
    path: &str,
    local: Transform,
    shadow_caster: bool,
) -> bool {
    let (Some(set), Some(prop)) = (
        assets.seasonal_props.as_deref(),
        SeasonalProp::for_model_path(path),
    ) else {
        return false;
    };
    let Some(fit) = ctx
        .vfs
        .and_then(|vfs| weapons.model(vfs, path))
        .and_then(|model| prop_fit_transform(&model, prop))
    else {
        return false;
    };
    let local = local.mul_transform(fit);
    spawn_seasonal_prop(commands, ctx, root, set, prop, local, shadow_caster)
}

#[allow(clippy::too_many_arguments)]
fn spawn_visual(
    commands: &mut Commands,
    assets: &mut LiveAssets,
    ctx: &mut Q3ModelAssetCtx<'_>,
    cache: &mut CharacterCache,
    weapons: &mut WeaponAssetCache,
    visual: &LiveVisual,
    entity_num: i32,
    transform: Transform,
    pvs: PvsCluster,
    shadow_caster: bool,
) -> Entity {
    let root = commands
        .spawn((
            Name::new(format!("LiveEntity_{entity_num}")),
            LiveEntity { entity_num },
            transform,
            Visibility::Inherited,
            pvs,
            crate::render::multiview::dynamic_scene_layers(),
        ))
        .id();

    let mut visual = visual;
    let fallback;
    let mut fallback_from_character = false;
    if let LiveVisual::Character {
        path,
        rank,
        undressed,
    } = visual
    {
        if spawn_player_character(
            commands, ctx, cache, root, path, entity_num, *rank, *undressed,
        ) {
            return root;
        }
        fallback = LiveVisual::Player(character_fallback_team(path));
        fallback_from_character = ctx.vfs.is_some();
        visual = &fallback;
    }

    match visual {
        LiveVisual::Character { .. } => {}
        LiveVisual::Player(team) => {
            let mesh = assets
                .player_mesh
                .get_or_insert_with(|| {
                    ctx.meshes
                        .add(Capsule3d::new(PLAYER_RADIUS, PLAYER_CAPSULE_LENGTH))
                })
                .clone();
            // One shared material per team (#206), lit through the capsule's own template.
            let material = player_capsule_material(ctx, team_key(*team), team_color(*team));
            material.spawn_child(
                commands,
                mesh,
                Transform::from_xyz(0.0, PLAYER_CENTER_HEIGHT, 0.0),
                root,
                true,
                Some(LightgridLit::new()),
            );
            // The capsule stands in for a `.char` that failed to load (#27): flag it.
            if fallback_from_character {
                let above_head = Transform::from_xyz(0.0, PLAYER_CENTER_HEIGHT + 40.0, 0.0);
                spawn_missing_model_marker(commands, ctx, root, above_head, MARKER_WIDTH);
            }
        }
        LiveVisual::Missile { path, skin, shader } => {
            let spawned = path.as_deref().is_some_and(|p| {
                let local = Transform::IDENTITY;
                spawn_seasonal_swap(commands, assets, weapons, ctx, root, p, local, false) || {
                    let parts = model_parts_q3(assets, weapons, ctx, p, skin.as_deref(), *shader);
                    spawn_model_children(commands, root, ctx, &parts, local, transform.scale, false)
                }
            });
            if !spawned {
                let mesh = assets
                    .missile_mesh
                    .get_or_insert_with(|| ctx.meshes.add(Sphere::new(2.0)))
                    .clone();
                let material = assets
                    .missile_fallback_material
                    .get_or_insert_with(|| {
                        ctx.materials.add(StandardMaterial {
                            base_color: Color::srgb(0.2, 0.2, 0.2),
                            emissive: LinearRgba::rgb(0.6, 0.35, 0.1),
                            ..default()
                        })
                    })
                    .clone();
                commands.spawn((
                    Mesh3d(mesh),
                    MeshMaterial3d(material),
                    Transform::IDENTITY,
                    NotShadowCaster,
                    ChildOf(root),
                ));
            }
        }
        LiveVisual::Model {
            path,
            skin,
            shader,
            animated,
        } => {
            let (skin, shader) = (skin.as_deref(), shader.as_deref());
            let local = Transform::IDENTITY;
            // Static frame-0 entities share cached LOD meshes (`model_parts_q3`) instead of
            // allocating per-entity vertex buffers; only actively animated models allocate a
            // `VertexModelInstance` (#356).
            if !spawn_seasonal_swap(
                commands,
                assets,
                weapons,
                ctx,
                root,
                path,
                local,
                shadow_caster,
            ) && !(*animated
                && spawn_animated_model(
                    commands,
                    weapons,
                    ctx,
                    root,
                    path,
                    skin,
                    shader,
                    shadow_caster,
                ))
            {
                let parts = model_parts_q3(assets, weapons, ctx, path, skin, shader);
                let local = Transform::IDENTITY;
                let scale = transform.scale;
                spawn_model_children(commands, root, ctx, &parts, local, scale, shadow_caster);
            }
        }
        LiveVisual::MdsModel(path) => {
            if let Some(vfs) = ctx.vfs
                && let Some(model) = assets.mds_model(vfs, path)
            {
                let frame_aabb =
                    union_et_frame_bounds(model.frames.iter().map(|f| (f.mins, f.maxs)));
                let parts = mds_parts_q3(&model, 0, None, ctx);
                let mut surfaces = Vec::with_capacity(parts.len());
                let mut any_lit = false;
                for (surf_idx, mesh, material) in parts {
                    let lit = material.receives_lightgrid(ctx.materials, ctx.q3_materials);
                    any_lit |= lit;
                    let child = material.spawn_lightgrid_child(
                        commands,
                        mesh.clone(),
                        Transform::IDENTITY,
                        root,
                        shadow_caster,
                        lit,
                    );
                    // Conservative multi-frame union AABB + `NoAutoAabb` keeps skinned `.mds`
                    // models from sticking on stale frame-0 bounds across poses (#356).
                    if let Some(aabb) =
                        frame_aabb.or_else(|| ctx.meshes.get(&mesh).and_then(bevy_mesh_aabb))
                    {
                        commands
                            .entity(child)
                            .insert((aabb, bevy::camera::visibility::NoAutoAabb));
                    }
                    surfaces.push((surf_idx, mesh));
                }
                if any_lit {
                    commands.entity(root).insert(LightgridLit::new());
                }
                if !surfaces.is_empty() {
                    commands
                        .entity(root)
                        .insert(MdsModelInstance::new(model, surfaces));
                }
            } else if ctx.vfs.is_some() {
                let local = Transform::IDENTITY;
                spawn_missing_model_marker(commands, ctx, root, local, MARKER_WIDTH);
            }
        }
        LiveVisual::OnStand {
            model,
            stand,
            stand_frame,
        } => {
            // `CG_PositionEntityOnTag(&ent, &stand, "tag_stand" / "tag_stand<frame>")`.
            let local = ctx
                .vfs
                .and_then(|vfs| weapons.model(vfs, stand))
                .and_then(|m| resolve_stand_tag(&m, *stand_frame))
                .map_or(Transform::IDENTITY, |tag| tag_transform_to_bevy(&tag));
            if !spawn_seasonal_swap(
                commands,
                assets,
                weapons,
                ctx,
                root,
                model,
                local,
                shadow_caster,
            ) {
                let parts = model_parts_q3(assets, weapons, ctx, model, None, None);
                let scale = transform.scale;
                spawn_model_children(commands, root, ctx, &parts, local, scale, shadow_caster);
            }
        }
        LiveVisual::Cabinet { health, stock } => {
            let (stand_path, item_path, tag_names) = cabinet_assets(*health);
            let stand_parts = model_parts_q3(assets, weapons, ctx, stand_path, None, None);
            let count = usize::from(*stock).min(tag_names.len());
            let item_parts = if count > 0 {
                model_parts_q3(assets, weapons, ctx, item_path, None, None)
            } else {
                Arc::default()
            };
            let mut tag_poses = Vec::with_capacity(count);
            if count > 0
                && item_parts.lods.first().is_some_and(|lod| !lod.is_empty())
                && let Some(vfs) = ctx.vfs
            {
                for &tag_name in &tag_names[..count] {
                    if let Some((origin, axis)) =
                        assets.tag_pose(vfs, stand_path, (0, 0, 0.0), tag_name)
                    {
                        tag_poses.push(tag_pose_to_bevy(&TagPose { origin, axis }));
                    }
                }
            }
            spawn_cabinet_parts(
                commands,
                root,
                ctx,
                &stand_parts,
                &item_parts,
                &tag_poses,
                count,
                transform.scale,
                shadow_caster,
            );
        }
        LiveVisual::Beam {
            shader,
            color_rgb,
            tile_u,
        } => {
            let mesh = assets
                .beam_meshes
                .entry(*tile_u)
                .or_insert_with(|| ctx.meshes.add(beam_ribbon_mesh(*tile_u)))
                .clone();
            let q_rgb = quantize_rgb5(*color_rgb);
            if let Some(shader_name) = shader.as_deref()
                && ctx.vfs.is_some()
            {
                if let Some(base_mat) = model_material_q3(ctx, shader_name) {
                    let mat = if q_rgb == [248, 248, 248] {
                        base_mat
                    } else {
                        let key = (shader_name.to_ascii_lowercase(), q_rgb);
                        if let Some(existing) = assets.beam_tinted_materials.get(&key) {
                            existing.clone()
                        } else {
                            let tinted = tint_beam_material(&base_mat, q_rgb, ctx);
                            if assets.beam_tinted_materials.len() >= MAX_CACHED_EFFECT_MATERIALS {
                                assets.beam_tinted_materials.clear();
                            }
                            assets.beam_tinted_materials.insert(key, tinted.clone());
                            tinted
                        }
                    };
                    let lit = mat.receives_lightgrid(ctx.materials, ctx.q3_materials);
                    if lit {
                        commands.entity(root).insert(LightgridLit::new());
                    }
                    mat.spawn_lightgrid_child(
                        commands,
                        mesh,
                        Transform::IDENTITY,
                        root,
                        false,
                        lit,
                    );
                }
            } else {
                let mat = if let Some(existing) = assets.beam_materials.get(&q_rgb) {
                    existing.clone()
                } else {
                    let [r, g, b] = q_rgb.map(|c| f32::from(c) / 255.0);
                    let handle = ctx.materials.add(StandardMaterial {
                        base_color: Color::srgba(r, g, b, 0.85),
                        emissive: LinearRgba::rgb(r * 2.5, g * 2.5, b * 2.5),
                        alpha_mode: AlphaMode::Add,
                        unlit: true,
                        cull_mode: None,
                        double_sided: true,
                        ..default()
                    });
                    if assets.beam_materials.len() >= MAX_CACHED_EFFECT_MATERIALS {
                        assets.beam_materials.clear();
                    }
                    assets.beam_materials.insert(q_rgb, handle.clone());
                    handle
                };
                commands.spawn((
                    Mesh3d(mesh),
                    MeshMaterial3d(mat),
                    Transform::IDENTITY,
                    NotShadowCaster,
                    ChildOf(root),
                ));
            }
        }
        LiveVisual::Spotlight {
            color_rgb,
            radius_q,
            length_q,
            emit_light,
        } => {
            let cone_mesh = assets
                .spotlight_cone_mesh
                .get_or_insert_with(|| {
                    ctx.meshes.add(Cone {
                        radius: 1.0,
                        height: 1.0,
                    })
                })
                .clone();
            let q_rgb = quantize_rgb5(*color_rgb);
            let [r, g, b] = q_rgb.map(|c| f32::from(c) / 255.0);
            let radius = f32::from(*radius_q).max(16.0);
            let length = f32::from(*length_q).max(64.0);
            let mat = if let Some(existing) = assets.spotlight_materials.get(&q_rgb) {
                existing.clone()
            } else {
                let handle = ctx.materials.add(StandardMaterial {
                    base_color: Color::srgba(r, g, b, 0.18),
                    emissive: LinearRgba::rgb(r * 0.65, g * 0.65, b * 0.65),
                    alpha_mode: AlphaMode::Add,
                    unlit: true,
                    cull_mode: None,
                    double_sided: true,
                    ..default()
                });
                if assets.spotlight_materials.len() >= MAX_CACHED_EFFECT_MATERIALS {
                    assets.spotlight_materials.clear();
                }
                assets.spotlight_materials.insert(q_rgb, handle.clone());
                handle
            };
            // `Cone` apex is at +Y/2 and base at -Y/2; rotate so apex sits at origin and cone
            // opens along entity local +X (model forward).
            let cone_tf = Transform::from_xyz(length * 0.5, 0.0, 0.0)
                .with_rotation(Quat::from_rotation_z(FRAC_PI_2))
                .with_scale(Vec3::new(radius, length, radius));
            commands.spawn((
                Mesh3d(cone_mesh),
                MeshMaterial3d(mat),
                cone_tf,
                NotShadowCaster,
                ChildOf(root),
            ));
            if *emit_light {
                // Bevy `SpotLight` shines down local -Z; rotate so -Z aligns with local +X.
                let half_angle = (radius / length).atan().clamp(0.12, 1.2);
                commands.spawn((
                    SpotLight {
                        color: Color::srgb(r, g, b),
                        intensity: (length * length * 120.0).clamp(4_000_000.0, 120_000_000.0),
                        range: length * 1.25,
                        inner_angle: half_angle * 0.6,
                        outer_angle: half_angle,
                        shadow_maps_enabled: false,
                        affects_lightmapped_mesh_diffuse: true,
                        ..default()
                    },
                    Transform::from_rotation(Quat::from_rotation_y(-FRAC_PI_2)),
                    ChildOf(root),
                ));
            }
        }
        LiveVisual::Corona { color_rgb } => {
            // `CG_Corona`: the shared flare pipeline (`render/flares.rs`) sizes, cone-tests,
            // traces (`MASK_SOLID` + smoke), fades (`r_flareFade`) and gates it with
            // `cg_coronas` / `cg_coronafardist` from `root`'s pose and scale (#286). Spawned as a
            // root entity with `FlareFollowsParent(root)` instead of `ChildOf(root)` so
            // `TransformSystems::Propagate` does not double-transform the billboard (#372).
            let quad = assets
                .corona_quad_mesh
                .get_or_insert_with(|| ctx.meshes.add(Rectangle::new(2.0, 2.0)))
                .clone();
            let tex = assets
                .corona_texture
                .get_or_insert_with(|| {
                    if let Some(vfs) = ctx.vfs {
                        ctx.textures
                            .load_diffuse(vfs, ctx.images, FLARE_TEXTURE, true)
                            .0
                    } else {
                        ctx.textures.missing_fallback(ctx.images)
                    }
                })
                .clone();
            let color = Vec3::from_array(color_rgb.map(|c| f32::from(c) / 255.0));
            commands.spawn(corona_billboard_bundle(
                root,
                color,
                1.0,
                quad,
                &tex,
                &mut assets.corona_materials,
                ctx.materials,
            ));
        }
    }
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

/// Alpha of the latest `CGameRenderEvent::ScreenFade` in `render` (`CS_SCREENFADE`), `0.0`
/// without one.
#[must_use]
pub fn frame_screen_fade(render: &[CGameRenderEvent]) -> f32 {
    render
        .iter()
        .rev()
        .find_map(|ev| match ev {
            CGameRenderEvent::ScreenFade { alpha } => Some(*alpha),
            _ => None,
        })
        .unwrap_or(0.0)
}

/// Renderable model path (`.md3`, `.mdc`, or `.mds`) for a `CS_MODELS` index.
fn cs_model_ref(session: &ClientGameSession, index: i32) -> Option<&str> {
    (index > 0)
        .then(|| session.cgame.state.model_path(index as usize))
        .flatten()
        .filter(|p| is_renderable_model_path(p))
}

/// Single resolved visual representation for a non-constructible model or brush entity
/// (`CG_Mover` / `CG_Explosive` / `CG_General`, #382).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntityRenderModel<'a> {
    /// No drawable model (missing art or non-renderable entity).
    None,
    /// Inline BSP brush submodel (`cgs.inlineDrawModel[index]`).
    InlineBrush(usize),
    /// External `.md3` / `.mdc` / `.mds` model (`cgs.gameModels[...]`).
    External(&'a str),
}

/// Whether `path` resolves to a loadable `.md3` / `.mdc` / `.mds` model with at least one
/// drawable surface, cached per VFS in [`LiveAssets::model_available`] (#382).
fn external_model_available(
    assets: &mut LiveAssets,
    weapons: &mut WeaponAssetCache,
    vfs: Option<&etgold_vfs::Vfs>,
    path: &str,
) -> bool {
    let Some(vfs) = vfs else {
        return false;
    };
    if let Some(&avail) = assets.model_available.get(path) {
        return avail;
    }
    let avail = if is_mds_model_path(path) {
        assets
            .mds_model(vfs, path)
            .is_some_and(|m| !m.surfaces.is_empty())
    } else if is_vertex_model_path(path) {
        weapons
            .model(vfs, path)
            .is_some_and(|m| !m.surfaces.is_empty())
    } else {
        false
    };
    assets.model_available.insert(path.to_owned(), avail);
    avail
}

/// Resolves the single visual model for a non-constructible model/brush entity (`CG_Mover` /
/// `CG_Explosive` / `CG_General`, #382).
///
/// Ordinary movers and breakables draw either their visible secondary external model
/// (`modelindex2`) OR their primary inline BSP brush / model — never both at once. If a
/// secondary external model is missing or unreadable, this falls back gracefully to the primary
/// brush or model (or [`EntityRenderModel::None`] when neither exists).
pub fn resolve_entity_render_model<'a>(
    session: &'a ClientGameSession,
    e_type: i32,
    state: Option<&EntityState>,
    inline_model: Option<usize>,
    model_path: Option<&'a str>,
    mut external_available: impl FnMut(&str) -> bool,
) -> EntityRenderModel<'a> {
    let modelindex2 = state.map_or(0, |s| s.modelindex2);
    let density = state.map_or(0, |s| s.density);
    let secondary_allowed = matches!(
        e_type,
        ET_MOVER | ET_ALARMBOX | ET_CONSTRUCTIBLE_MARKER | ET_EXPLOSIVE
    ) && !(e_type != ET_EXPLOSIVE && density & 2 != 0);
    if secondary_allowed
        && let Some(path) = cs_model_ref(session, modelindex2)
        && external_available(path)
    {
        return EntityRenderModel::External(path);
    }
    if let Some(index) = inline_model {
        return EntityRenderModel::InlineBrush(index);
    }
    let bmodel = state.is_some_and(|s| s.solid == SOLID_BMODEL);
    if !bmodel
        && let Some(path) = model_path.filter(|p| is_renderable_model_path(p))
        && external_available(path)
    {
        return EntityRenderModel::External(path);
    }
    EntityRenderModel::None
}

/// Inputs of [`resolve_tag_attachment`].
struct TagAttachCtx<'a> {
    render: &'a [CGameRenderEvent],
    session: &'a ClientGameSession,
    interp: &'a [InterpolatedEntity],
    interp_index: &'a HashMap<i32, usize>,
    syncs: &'a HashMap<i32, usize>,
    vfs: Option<&'a etgold_vfs::Vfs>,
    /// `(old_frame, frame, backlerp)` animated parents were last drawn with.
    frames: &'a HashMap<i32, (i32, i32, f32)>,
}

/// Deepest `CS_TAGCONNECTS` chain followed (cycles and runaway chains render nothing).
const MAX_TAG_DEPTH: usize = 8;

/// `MAX_CLIENTS`: entity numbers below this are clients, never tag parents.
const MAX_CLIENTS: i32 = 64;

/// Renderable model or `.tag` path for a `CS_MODELS` index (for `CS_TAGCONNECTS` tag lookup).
fn cs_tag_model_ref(session: &ClientGameSession, index: i32) -> Option<&str> {
    (index > 0)
        .then(|| session.cgame.state.model_path(index as usize))
        .flatten()
        .filter(|p| is_renderable_model_path(p) || is_tag_file_path(p))
}

/// Candidate tag-bearing model/tag paths on `entity` (preferring `modelindex2` even when
/// `density & 2 != 0` hides `modelindex2` visually on an `ET_MOVER`, then `model_path`, then
/// `modelindex`).
fn entity_tag_model_paths<'a>(
    session: &'a ClientGameSession,
    state: Option<&EntityState>,
    model_path: Option<&'a str>,
) -> [Option<&'a str>; 3] {
    let m2 = state
        .filter(|s| {
            s.solid == SOLID_BMODEL
                || matches!(
                    s.e_type,
                    ET_MOVER | ET_EXPLOSIVE | ET_ALARMBOX | ET_CONSTRUCTIBLE_MARKER
                )
        })
        .and_then(|s| cs_tag_model_ref(session, s.modelindex2));
    let mp = model_path.filter(|p| is_renderable_model_path(p) || is_tag_file_path(p));
    let m1 = state.and_then(|s| cs_tag_model_ref(session, s.modelindex));
    [m2, mp, m1]
}

/// Stock W:ET tank-top MG42 base (`cgs.media.hMountedMG42Base`), whose `"tag_mg42nest"` elevates
/// the gunner mount ~28 units above `tag_player`.
const MOUNTED_MG42_BASE_MODEL: &str = "models/mapobjects/tanks_sd/mg42nestbase.md3";
/// Stock W:ET tank-top MG42 nest (`cgs.media.hMountedMG42Nest`), whose `"tag_playerpo"` places
/// the gunner behind the tank gun (~3 units above `tag_mg42nest`).
const MOUNTED_MG42_NEST_MODEL: &str = "models/mapobjects/tanks_sd/mg42nest.md3";
/// Exact `"tag_mg42nest"` origin from ET:Legacy `G_PositionEntityOnTag` (`g_main.c:3974`), used
/// when `mg42nestbase.md3` is unavailable in the VFS.
const MOUNTED_MG42_NEST_FALLBACK_ORIGIN: glam::Vec3 =
    glam::Vec3::new(0.03125, -1.171875, 27.984375);
/// Exact `"tag_playerpo"` origin from ET:Legacy `G_PositionEntityOnTag` (`g_main.c:3976`), used
/// when `mg42nest.md3` is unavailable in the VFS.
const MOUNTED_MG42_PLAYERPO_FALLBACK_ORIGIN: glam::Vec3 =
    glam::Vec3::new(3.265625, -1.359375, 2.96875);

/// Stock W:ET tank-top MG42 gun (`cgs.media.hMountedMG42`), riding the nest's `"tag_mg42"`.
const MOUNTED_MG42_GUN_MODEL: &str = "models/mapobjects/tanks_sd/mg42.md3";
/// Stock W:ET tank-top Browning (`cgs.media.hMountedBrowning`, tanks spawned with `gun browning`).
const MOUNTED_BROWNING_GUN_MODEL: &str = "models/multiplayer/browning/thirdperson.md3";
/// `mg42nest.md3` `"tag_mg42"` origin, used when the model is unavailable in the VFS.
const MOUNTED_MG42_GUN_TAG_FALLBACK_ORIGIN: glam::Vec3 =
    glam::Vec3::new(35.421_875, -3.1875, 21.656_25);
/// `tanks_sd/mg42.md3` `"tag_flash"` origin, used when the model is unavailable in the VFS.
const MOUNTED_MG42_FLASH_TAG_FALLBACK_ORIGIN: glam::Vec3 = glam::Vec3::new(26.406_25, 0.0, 0.0);
/// `browning/thirdperson.md3` `"tag_flash"` origin, used when the model is unavailable.
const MOUNTED_BROWNING_FLASH_TAG_FALLBACK_ORIGIN: glam::Vec3 =
    glam::Vec3::new(38.421_875, -0.265_625, -2.515_625);
/// `CG_Scale(&flash, 0.85)`: third-person tank MG muzzle flash scale (`cg_weapons.c:1398`).
const MOUNTED_TANK_FLASH_SCALE_3P: f32 = 0.85;

/// Model-space tags chaining a tank's mounted MG nest (`CG_AttachBitsToTank`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TankBitsTags {
    /// `mg42nestbase.md3` `"tag_mg42nest"`.
    pub nest: (glam::Vec3, glam::Mat3),
    /// `mg42nest.md3` `"tag_mg42"`.
    pub gun: (glam::Vec3, glam::Mat3),
    /// `mg42nest.md3` `"tag_playerpo"`.
    pub player: (glam::Vec3, glam::Mat3),
    /// Gun model `"tag_flash"`.
    pub flash: (glam::Vec3, glam::Mat3),
}

impl TankBitsTags {
    /// Stock W:ET tag values (no VFS access).
    #[must_use]
    pub const fn fallback(browning: bool) -> Self {
        Self {
            nest: (MOUNTED_MG42_NEST_FALLBACK_ORIGIN, glam::Mat3::IDENTITY),
            gun: (MOUNTED_MG42_GUN_TAG_FALLBACK_ORIGIN, glam::Mat3::IDENTITY),
            player: (MOUNTED_MG42_PLAYERPO_FALLBACK_ORIGIN, glam::Mat3::IDENTITY),
            flash: (
                if browning {
                    MOUNTED_BROWNING_FLASH_TAG_FALLBACK_ORIGIN
                } else {
                    MOUNTED_MG42_FLASH_TAG_FALLBACK_ORIGIN
                },
                glam::Mat3::IDENTITY,
            ),
        }
    }

    /// Loads the nest / gun tags from the VFS, keeping [`Self::fallback`] for missing ones.
    fn load(vfs: Option<&etgold_vfs::Vfs>, assets: &mut LiveAssets, browning: bool) -> Self {
        let mut tags = Self::fallback(browning);
        let Some(vfs) = vfs else {
            return tags;
        };
        let frame = (0, 0, 0.0);
        if let Some(t) = assets.tag_pose(vfs, MOUNTED_MG42_BASE_MODEL, frame, "tag_mg42nest") {
            tags.nest = t;
        }
        if let Some(t) = assets.tag_pose(vfs, MOUNTED_MG42_NEST_MODEL, frame, "tag_mg42") {
            tags.gun = t;
        }
        if let Some(t) = assets.tag_pose(vfs, MOUNTED_MG42_NEST_MODEL, frame, "tag_playerpo") {
            tags.player = t;
        }
        if let Some(t) = assets.tag_pose(vfs, mounted_tank_gun_model(browning), frame, "tag_flash")
        {
            tags.flash = t;
        }
        tags
    }
}

/// Third-person tank-top gun model (`hMountedBrowning` / `hMountedMG42`).
#[must_use]
pub const fn mounted_tank_gun_model(browning: bool) -> &'static str {
    if browning {
        MOUNTED_BROWNING_GUN_MODEL
    } else {
        MOUNTED_MG42_GUN_MODEL
    }
}

/// World-space (ET Z-up) poses of a tank's mounted MG nest (`tank->mountedMG42*`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TankBitsPoses {
    /// `mountedMG42Base` (`mg42nestbase.md3` on the tank's `tag_player`).
    pub base: (glam::Vec3, glam::Mat3),
    /// `mountedMG42Nest` (`mg42nest.md3`, yawed toward the gunner's aim).
    pub upper: (glam::Vec3, glam::Mat3),
    /// `mountedMG42` (the gun, pitched with the gunner's aim).
    pub gun: (glam::Vec3, glam::Mat3),
    /// `mountedMG42Player.origin`: where the gunner stands.
    pub player: glam::Vec3,
    /// `mountedMG42Flash`: the gun's `tag_flash`.
    pub flash: (glam::Vec3, glam::Mat3),
}

/// `CG_AttachBitsToTank` (`cg_ents.c:3288-3400`): chains the tank's `tag_player` ->
/// `mg42nestbase.md3` (`tag_mg42nest`) -> `mg42nest.md3` rotated by the gunner's yaw relative to
/// the tank (`tag_mg42` / `tag_playerpo`) -> the gun pitched by the gunner's pitch (`tag_flash`).
/// Unmanned nests (`manned = false`) face the tank's forward with a level gun.
#[must_use]
pub fn tank_bits_poses(
    tank_pose: (glam::Vec3, glam::Vec3),
    tag_player: (glam::Vec3, glam::Mat3),
    player_angles: glam::Vec3,
    manned: bool,
    tags: &TankBitsTags,
) -> TankBitsPoses {
    let player_angles = if manned {
        player_angles
    } else {
        glam::Vec3::ZERO
    };
    let tank_axis = angles_to_axis(tank_pose.1);
    // 1. `CG_PositionEntityOnTag(mg42base, &ent, tagName, 0, NULL)`
    let base = (
        tank_pose.0 + tank_axis * tag_player.0,
        tank_axis * tag_player.1,
    );
    // 2. `CG_PositionRotatedEntityOnTag(mg42upper, mg42base, "tag_mg42nest")`: player angles
    // with no pitch, made relative to the tank when someone mans it.
    let mut upper_angles = glam::Vec3::new(0.0, player_angles.y, player_angles.z);
    if manned {
        upper_angles.y -= tank_pose.1.y;
        upper_angles.x -= tank_pose.1.x;
    }
    let upper = (
        base.0 + base.1 * tags.nest.0,
        base.1 * tags.nest.1 * angles_to_axis(upper_angles),
    );
    // 3. `CG_PositionRotatedEntityOnTag(mg42gun, mg42upper, "tag_mg42")`: pitch only.
    let gun = (
        upper.0 + upper.1 * tags.gun.0,
        upper.1 * tags.gun.1 * angles_to_axis(glam::Vec3::new(player_angles.x, 0.0, 0.0)),
    );
    // 4. `CG_PositionEntityOnTag(player, mg42upper, "tag_playerpo", 0, NULL)`
    let player = upper.0 + upper.1 * tags.player.0;
    // 5. `CG_PositionEntityOnTag(flash, mg42gun, "tag_flash", 0, NULL)`
    let flash = (gun.0 + gun.1 * tags.flash.0, gun.1 * tags.flash.1);
    TankBitsPoses {
        base,
        upper,
        gun,
        player,
        flash,
    }
}

/// Evaluates `tank->mountedMG42Player.origin` (`CG_AttachBitsToTank`, `cg_ents.c:3341-3386`)
/// so mounted gunners sit in the cupola ~31 units above `tag_player` instead of inside the hull.
fn mounted_tank_player_origin(
    vfs: Option<&etgold_vfs::Vfs>,
    assets: &mut LiveAssets,
    tank_pose: (glam::Vec3, glam::Vec3),
    tag_player: (glam::Vec3, glam::Mat3),
    player_angles: glam::Vec3,
) -> glam::Vec3 {
    // The player tag lives on the nest, so the gun model (and its `tag_flash`) is irrelevant.
    let tags = TankBitsTags::load(vfs, assets, false);
    tank_bits_poses(tank_pose, tag_player, player_angles, true, &tags).player
}

/// Evaluates `tag_name` on `target`'s render model / `.tag` file at its animated frame.
fn lookup_entity_tag_pose(
    ctx: &TagAttachCtx<'_>,
    assets: &mut LiveAssets,
    target: i32,
    tag_name: &str,
) -> Option<(glam::Vec3, glam::Mat3)> {
    let vfs = ctx.vfs?;
    let &sync_idx = ctx.syncs.get(&target)?;
    let CGameRenderEvent::EntitySync { model_path, .. } = &ctx.render[sync_idx] else {
        return None;
    };
    let target_state = ctx.interp_index.get(&target).map(|&i| &ctx.interp[i].state);
    let frame = ctx.frames.get(&target).copied().unwrap_or_else(|| {
        let f = target_state.map_or(0, |s| s.frame);
        (f, f, 0.0)
    });
    let candidates = entity_tag_model_paths(ctx.session, target_state, model_path.as_deref());
    let mut tried = [None::<&str>; 3];
    let mut n = 0;
    for path in candidates.into_iter().flatten() {
        if tried[..n].contains(&Some(path)) {
            continue;
        }
        tried[n] = Some(path);
        n += 1;
        if let Some(pose) = assets.tag_pose(vfs, path, frame, tag_name) {
            return Some(pose);
        }
    }
    None
}

/// The render pose `(origin, angles)` of `entity_num` this frame: its `EntitySync` pose, or
/// the pose on its parent's tag when it is `EF_TAGCONNECT`ed (`CG_AddEntityToTag`, parents
/// first so chains resolve).
///
/// For `ET_PLAYER` riders (`EF_MOUNTEDTANK`, #318), missing/out-of-snapshot parents or missing
/// client-side tag geometry fall back to the server-computed networked pose (`origin`, `angles`)
/// instead of hiding the player or collapsing them inside the tank hull. Non-player attachments
/// return `None` when their parent is missing, a client (`tagParent < MAX_CLIENTS`), or cyclic.
fn resolve_tag_attachment(
    ctx: &TagAttachCtx<'_>,
    assets: &mut LiveAssets,
    out: &mut HashMap<i32, Option<(glam::Vec3, glam::Vec3)>>,
    entity_num: i32,
    depth: usize,
) -> Option<(glam::Vec3, glam::Vec3)> {
    let &sync_idx = ctx.syncs.get(&entity_num)?;
    let CGameRenderEvent::EntitySync {
        origin,
        angles_deg,
        e_type,
        ..
    } = &ctx.render[sync_idx]
    else {
        return None;
    };
    let own_pose = (*origin, *angles_deg);
    let is_player = *e_type == ET_PLAYER;
    let cg_state = &ctx.session.cgame.state;
    let ent = ctx.interp_index.get(&entity_num).map(|&i| &ctx.interp[i]);
    let tag_parent = cg_state.tag_parents.get(&entity_num).copied();
    let (Some(ent), Some(parent)) = (ent, tag_parent) else {
        return Some(own_pose);
    };
    if ent.e_flags & EF_TAGCONNECT == 0 {
        return Some(own_pose);
    }
    if let Some(resolved) = out.get(&entity_num) {
        return *resolved;
    }
    // Placeholder first: a cycle back to this entity resolves as hidden.
    out.insert(entity_num, None);
    if parent < MAX_CLIENTS || parent == entity_num || depth >= MAX_TAG_DEPTH {
        if is_player {
            out.insert(entity_num, Some(own_pose));
            return Some(own_pose);
        }
        return None;
    }
    let Some((parent_origin, parent_angles)) =
        resolve_tag_attachment(ctx, assets, out, parent, depth + 1)
    else {
        if is_player {
            out.insert(entity_num, Some(own_pose));
            return Some(own_pose);
        }
        return None;
    };

    // `trap_R_LerpTag` on the parent's model (including `modelindex2` with `density & 2` and
    // companion `.tag` files), falling back to tag-attached children of `parent` (e.g. a tank
    // turret/shell whose model carries `tag_player` when `parent` is a clip-only `script_mover`).
    let tag_name = cg_state.tag_names.get(&entity_num).map(String::as_str);
    let mut anchor = (parent_origin, parent_angles);
    let mut tag = tag_name.and_then(|name| lookup_entity_tag_pose(ctx, assets, parent, name));
    if tag.is_none()
        && let Some(name) = tag_name
        && !name.is_empty()
        && depth + 1 < MAX_TAG_DEPTH
    {
        for child in ctx.interp {
            if child.number == entity_num
                || child.number == parent
                || child.e_flags & EF_TAGCONNECT == 0
                || cg_state.tag_parents.get(&child.number).copied() != Some(parent)
            {
                continue;
            }
            if let Some(child_tag) = lookup_entity_tag_pose(ctx, assets, child.number, name)
                && let Some(child_pose) =
                    resolve_tag_attachment(ctx, assets, out, child.number, depth + 1)
            {
                anchor = child_pose;
                tag = Some(child_tag);
                break;
            }
        }
    }
    let pose = if is_player {
        let Some(tag_pose) = tag else {
            // Never collapse a mounted player into `parent_origin` inside the solid tank hull:
            // W:ET's server already networks the mounted gunner world position in `origin`.
            out.insert(entity_num, Some(own_pose));
            return Some(own_pose);
        };
        // `CG_Player` (`cg_players.c:2868`): third-person `EF_MOUNTEDTANK` gunners stand at
        // `mountedMG42Player.origin` (`tag_player` -> `mg42nestbase` -> `mg42nest`), not raw
        // `tag_player`.
        (
            mounted_tank_player_origin(ctx.vfs, assets, anchor, tag_pose, *angles_deg),
            *angles_deg,
        )
    } else {
        attach_to_tag(
            anchor.0,
            angles_to_axis(anchor.1),
            tag,
            *angles_deg,
            ent.state.density != 0,
            false,
        )
    };
    out.insert(entity_num, Some(pose));
    Some(pose)
}

/// World-space `mountedMG42Player` origin of a mounted tank gunner (`EF_MOUNTEDTANK`) from their
/// `CS_TAGCONNECTS` parent tank (or an `EF_TAGCONNECT` turret/shell child carrying `tag_player`),
/// matching ET:Legacy `CG_AttachBitsToTank` / `CG_CalcViewValues`.
fn resolve_mounted_tank_tag_origin(
    ctx: &TagAttachCtx<'_>,
    assets: &mut LiveAssets,
    out: &mut HashMap<i32, Option<(glam::Vec3, glam::Vec3)>>,
    client_num: i32,
    player_angles: glam::Vec3,
) -> Option<glam::Vec3> {
    let cg_state = &ctx.session.cgame.state;
    let parent = cg_state.tag_parents.get(&client_num).copied()?;
    if parent < MAX_CLIENTS || parent == client_num {
        return None;
    }
    let tag_name = cg_state
        .tag_names
        .get(&client_num)
        .map(String::as_str)
        .filter(|n| !n.is_empty())?;
    let (anchor, tag_pose) = tank_tag_anchor(ctx, assets, out, parent, tag_name, client_num)?;
    Some(mounted_tank_player_origin(
        ctx.vfs,
        assets,
        anchor,
        tag_pose,
        player_angles,
    ))
}

/// Render pose of `tank` and its `tag_name` (model space), falling back to an `EF_TAGCONNECT`
/// child of `tank` carrying the tag (a turret/shell over a clip-only `script_mover`). `exclude`
/// is skipped while searching children (the gunner riding the tag).
fn tank_tag_anchor(
    ctx: &TagAttachCtx<'_>,
    assets: &mut LiveAssets,
    out: &mut HashMap<i32, Option<(glam::Vec3, glam::Vec3)>>,
    tank: i32,
    tag_name: &str,
    exclude: i32,
) -> Option<((glam::Vec3, glam::Vec3), (glam::Vec3, glam::Mat3))> {
    let cg_state = &ctx.session.cgame.state;
    let mut anchor = resolve_tag_attachment(ctx, assets, out, tank, 0)?;
    let mut tag = lookup_entity_tag_pose(ctx, assets, tank, tag_name);
    if tag.is_none() {
        for child in ctx.interp {
            if child.number == exclude
                || child.number == tank
                || child.e_flags & EF_TAGCONNECT == 0
                || cg_state.tag_parents.get(&child.number).copied() != Some(tank)
            {
                continue;
            }
            if let Some(child_tag) = lookup_entity_tag_pose(ctx, assets, child.number, tag_name)
                && let Some(child_pose) = resolve_tag_attachment(ctx, assets, out, child.number, 1)
            {
                anchor = child_pose;
                tag = Some(child_tag);
                break;
            }
        }
    }
    Some((anchor, tag?))
}

/// `CG_Mover_PostProcess` (`cg_ents.c:2026-2104`): resolves the tank-top MG nest of every
/// mounted-gun `script_mover` (`density & 4`) on its `effect3Time` tank, aimed by the gunner
/// riding that tank (the predicted local view for the local gunner).
fn collect_tank_bits(
    ctx: &TagAttachCtx<'_>,
    assets: &mut LiveAssets,
    out: &mut HashMap<i32, Option<(glam::Vec3, glam::Vec3)>>,
    local: (i32, i32, glam::Vec3),
    frames: &mut Vec<TankBitsFrame>,
) {
    frames.clear();
    let (local_client, local_e_flags, local_angles) = local;
    let tag_parents = &ctx.session.cgame.state.tag_parents;
    for mover in ctx.interp {
        if mover.e_type != ET_MOVER || mover.state.density & 4 == 0 {
            continue;
        }
        let tank = mover.state.effect3_time;
        // `tank->currentState.number == 0`: the tank was not received yet.
        if tank <= 0 || !ctx.syncs.contains_key(&tank) {
            continue;
        }
        let gunner = if local_e_flags & EF_MOUNTEDTANK != 0
            && tag_parents.get(&local_client).copied() == Some(tank)
        {
            Some((local_client, local_angles))
        } else {
            ctx.interp
                .iter()
                .find(|p| {
                    (0..MAX_CLIENTS).contains(&p.number)
                        && p.number != local_client
                        && p.e_flags & EF_MOUNTEDTANK != 0
                        && tag_parents.get(&p.number).copied() == Some(tank)
                })
                .map(|p| (p.number, p.angles))
        };
        let exclude = gunner.map_or(-1, |(n, _)| n);
        let Some((tank_pose, tag_player)) =
            tank_tag_anchor(ctx, assets, out, tank, "tag_player", exclude)
        else {
            continue;
        };
        let browning = mover.state.density & 8 != 0;
        let tags = TankBitsTags::load(ctx.vfs, assets, browning);
        let angles = gunner.map_or(glam::Vec3::ZERO, |(_, a)| a);
        let poses = tank_bits_poses(tank_pose, tag_player, angles, gunner.is_some(), &tags);
        if !(poses.base.0.is_finite() && poses.gun.0.is_finite() && poses.flash.0.is_finite()) {
            continue;
        }
        frames.push(TankBitsFrame {
            mover: mover.number,
            tank,
            gunner: gunner.map(|(n, _)| n),
            browning,
            poses,
            flash_tag: tags.flash,
        });
    }
}

/// Unions two [`PvsCluster`] sets: an empty set means "outside clustered BSP / always visible",
/// so unioning with it stays visible everywhere.
fn merge_pvs_clusters(mut base: PvsCluster, extra: PvsCluster) -> PvsCluster {
    if base.clusters.is_empty() || extra.clusters.is_empty() {
        return PvsCluster::from_clusters(Vec::new());
    }
    base.clusters.extend(extra.clusters);
    base.clusters.sort_unstable();
    base.clusters.dedup();
    PvsCluster::from_clusters(base.clusters)
}

/// Padding (Quake units) of a live entity's PVS box: its clusters stay conservative while it
/// drifts up to [`LIVE_PVS_REFRESH_DIST`] from where they were computed.
const LIVE_PVS_PAD: f32 = 64.0;
/// Distance a live entity moves before its [`PvsCluster`] is recomputed.
const LIVE_PVS_REFRESH_DIST: f32 = 32.0;

/// PVS clusters of a live entity at ET `origin` with local `(mins, maxs)` (#214), padded by
/// [`LIVE_PVS_PAD`]; outside the clustered world it stays visible from everywhere.
fn live_pvs_cluster(
    bsp: &BspMap,
    origin: glam::Vec3,
    (mins, maxs): (glam::Vec3, glam::Vec3),
) -> PvsCluster {
    let pad = glam::Vec3::splat(LIVE_PVS_PAD);
    PvsCluster::from_clusters(bsp.box_clusters(origin + mins - pad, origin + maxs + pad))
}

/// PVS clusters of a live entity, unioned with its `CS_TAGCONNECTS` parent's PVS clusters so a
/// rider (e.g. a player manning a tank) stays visible whenever its parent is visible (#318).
fn live_pvs_with_parent(
    bsp: &BspMap,
    origin: glam::Vec3,
    bounds: (glam::Vec3, glam::Vec3),
    parent_box: Option<(glam::Vec3, (glam::Vec3, glam::Vec3))>,
) -> PvsCluster {
    let own = live_pvs_cluster(bsp, origin, bounds);
    match parent_box {
        Some((p_origin, p_bounds)) => {
            merge_pvs_clusters(own, live_pvs_cluster(bsp, p_origin, p_bounds))
        }
        None => own,
    }
}

/// Recomputes `pvs` in place once the entity moved [`LIVE_PVS_REFRESH_DIST`] from its anchor,
/// writing (and so flagging `Changed<PvsCluster>`) only when the clusters differ.
fn refresh_live_pvs(
    bsp: &BspMap,
    anchors: &mut HashMap<i32, glam::Vec3>,
    entity_num: i32,
    origin: glam::Vec3,
    bounds: (glam::Vec3, glam::Vec3),
    parent_box: Option<(glam::Vec3, (glam::Vec3, glam::Vec3))>,
    pvs: &mut Mut<PvsCluster>,
) {
    let anchor = anchors.entry(entity_num).or_insert(origin);
    if anchor.distance_squared(origin) <= LIVE_PVS_REFRESH_DIST * LIVE_PVS_REFRESH_DIST {
        return;
    }
    *anchor = origin;
    let next = live_pvs_with_parent(bsp, origin, bounds, parent_box);
    if pvs.clusters != next.clusters {
        **pvs = next;
    }
}

/// Spawns, moves, and despawns the tank-top MG nest models resolved this frame
/// (`CG_Mover_PostProcess`): the base always, the nest and gun unless the viewed client mans them
/// in first person (the mounted MG viewmodel replaces them).
fn sync_tank_bits(
    commands: &mut Commands,
    world: &mut LiveWorld,
    weapons: &mut WeaponAssetCache,
    ctx: &mut Q3ModelAssetCtx<'_>,
    transforms: &mut Query<(&mut Transform, &mut PvsCluster), With<LiveEntity>>,
    frames: &[TankBitsFrame],
    (view_client, third_person): (i32, bool),
) {
    let pose_transform = |pose: (glam::Vec3, glam::Mat3)| {
        tag_pose_to_bevy(&TagPose {
            origin: pose.0,
            axis: pose.1,
        })
    };
    for bits in frames {
        let tank_pvs = world
            .spawned
            .get(&bits.tank)
            .and_then(|(e, _)| transforms.get(*e).ok())
            .map(|(_, pvs)| pvs.clone())
            .unwrap_or_else(|| PvsCluster::from_clusters(Vec::new()));
        let top_hidden = bits.gunner == Some(view_client) && !third_person;
        let poses = [bits.poses.base, bits.poses.upper, bits.poses.gun];
        let existing = world
            .tank_bits
            .get(&bits.mover)
            .copied()
            .filter(|n| n.browning == bits.browning);
        let mut nodes = if let Some(nodes) = existing {
            for (node, pose) in [nodes.base, nodes.upper, nodes.gun].into_iter().zip(poses) {
                if let Ok((mut t, mut pvs)) = transforms.get_mut(node) {
                    t.set_if_neq(pose_transform(pose));
                    pvs.set_if_neq(tank_pvs.clone());
                }
            }
            nodes
        } else {
            if let Some(old) = world.tank_bits.remove(&bits.mover) {
                for node in [old.base, old.upper, old.gun] {
                    commands.entity(node).try_despawn();
                }
            }
            let models = [
                MOUNTED_MG42_BASE_MODEL,
                MOUNTED_MG42_NEST_MODEL,
                mounted_tank_gun_model(bits.browning),
            ];
            let mut spawned = [Entity::PLACEHOLDER; 3];
            let mut top_meshes = [Entity::PLACEHOLDER; 2];
            for (i, (path, pose)) in models.into_iter().zip(poses).enumerate() {
                let root = commands
                    .spawn((
                        Name::new(format!("TankMountedMg_{}_{i}", bits.mover)),
                        LiveEntity {
                            entity_num: bits.mover,
                        },
                        pose_transform(pose),
                        Visibility::Inherited,
                        tank_pvs.clone(),
                        crate::render::multiview::dynamic_scene_layers(),
                    ))
                    .id();
                // The nest and gun meshes hang off a holder whose `Visibility` the first-person
                // hide owns.
                let holder = if i == 0 {
                    root
                } else {
                    let holder = commands
                        .spawn((Transform::IDENTITY, Visibility::Inherited, ChildOf(root)))
                        .id();
                    top_meshes[i - 1] = holder;
                    holder
                };
                let parts = model_parts_q3(&mut world.assets, weapons, ctx, path, None, None);
                spawn_model_children(
                    commands,
                    holder,
                    ctx,
                    &parts,
                    Transform::IDENTITY,
                    Vec3::ONE,
                    true,
                );
                spawned[i] = root;
            }
            TankBitsNodes {
                base: spawned[0],
                upper: spawned[1],
                gun: spawned[2],
                top_meshes,
                browning: bits.browning,
                top_hidden: false,
                gunner: None,
            }
        };
        if nodes.top_hidden != top_hidden {
            nodes.top_hidden = top_hidden;
            let vis = if top_hidden {
                Visibility::Hidden
            } else {
                Visibility::Inherited
            };
            for holder in nodes.top_meshes {
                commands.entity(holder).insert(vis);
            }
        }
        if nodes.gunner != bits.gunner {
            nodes.gunner = bits.gunner;
            match bits.gunner {
                Some(gunner) => {
                    commands.entity(nodes.gun).insert(MountedGunAnchor { gunner });
                }
                None => {
                    commands.entity(nodes.gun).remove::<MountedGunAnchor>();
                }
            }
        }
        world.tank_bits.insert(bits.mover, nodes);
    }
    world.tank_bits.retain(|mover, nodes| {
        let keep = frames.iter().any(|b| b.mover == *mover);
        if !keep {
            for node in [nodes.base, nodes.upper, nodes.gun] {
                commands.entity(node).try_despawn();
            }
        }
        keep
    });
}

/// `PostUpdate`: spawns, moves, and despawns live entities and brush movers from
/// `CGameRenderEvent::EntitySync`.
#[allow(clippy::too_many_arguments)]
pub fn sync_live_entities_system(
    mut commands: Commands,
    mut frame: ResMut<LiveFrame>,
    session: Res<ClientGameSession>,
    vfs: Option<Res<MapVfsResource>>,
    mut world: ResMut<LiveWorld>,
    mut model_assets: WorldModelAssets,
    mut characters: ResMut<CharacterCache>,
    mut weapons: ResMut<WeaponAssetCache>,
    mut anim_states: Query<&mut CharacterAnimState>,
    mut instances: LiveModelInstances,
    mut transforms: Query<(&mut Transform, &mut PvsCluster), With<LiveEntity>>,
    mut brushes: LiveBrushQueries<'_, '_>,
    mut dlights: ScriptedDlightQuery<'_, '_>,
    mut clear_loops: MessageWriter<ClearLoopingSoundsEvent>,
    (mut scratch, arty): (Local<LiveSyncScratch>, Option<Res<ArtyFlights>>),
) {
    let world = &mut *world;
    if !frame.active {
        if world.was_active {
            for (_, (entity, _)) in world.spawned.drain() {
                commands.entity(entity).despawn();
            }
            world.pvs_anchors.clear();
            for (_, entity) in world.dlights.drain() {
                commands.entity(entity).despawn();
            }
            for (_, _, mut vis) in &mut brushes.placed {
                vis.set_if_neq(Visibility::Inherited);
            }
            for (_, parts) in world.brush_instances.drain() {
                for part in parts {
                    commands.entity(part).try_despawn();
                }
            }
            for (_, overlay) in world.construction_brushes.drain() {
                commands.entity(overlay).try_despawn();
            }
            world.placed_brushes.clear();
            world.placed_brushes_map = None;
            world.model_frames.clear();
            world.dynamite_seen.clear();
            world.rifle_grenade_dirs.clear();
            world.item_spin_angles.clear();
            world.mounted_flashes.clear();
            for (_, bits) in world.tank_bits.drain() {
                for node in [bits.base, bits.upper, bits.gun] {
                    commands.entity(node).try_despawn();
                }
            }
            world.airstrike_planes.clear();
            for flyout in world.airstrike_flyouts.drain(..) {
                commands.entity(flyout.entity).try_despawn();
            }
            // Release match-scoped GPU model/material caches on disconnect to menus (#372).
            world.assets.sync_map(None);
            weapons.sync_gpu_state(
                0,
                u64::from(model_assets.textures.epoch()),
                model_assets.settings.preset,
            );
            clear_loops.write(ClearLoopingSoundsEvent);
            world.was_active = false;
        }
        return;
    }
    world.was_active = true;

    if let Some(vfs) = &vfs {
        weapons.sync_vfs(&vfs.vfs);
        world.assets.sync_vfs(&vfs.vfs);
    }
    let map_bsp = model_assets
        .loaded_map
        .as_deref()
        .and_then(|m| m.bsp.as_ref());
    let map_ptr = map_bsp.map_or(0, |b| Arc::as_ptr(b) as usize);
    let texture_epoch = u64::from(model_assets.textures.epoch());
    weapons.sync_gpu_state(map_ptr, texture_epoch, model_assets.settings.preset);
    world.assets.sync_map(map_bsp);
    world.assets.sync_texture_epoch(texture_epoch);
    let mut ctx = Q3ModelAssetCtx {
        meshes: &mut model_assets.meshes,
        materials: &mut model_assets.materials,
        q3_materials: &mut model_assets.q3_materials,
        material_animations: &mut model_assets.material_animations,
        images: &mut model_assets.images,
        textures: &mut model_assets.textures,
        vfs: vfs.as_ref().map(|r| &*r.vfs),
        shaders: vfs.as_ref().map(|r| &*r.shaders),
        settings: &model_assets.settings,
        material_cache: Some(&mut *model_assets.material_cache),
    };
    let bsp = model_assets
        .loaded_map
        .as_ref()
        .and_then(|m| m.bsp.as_deref());
    let scratch = &mut *scratch;
    let interp_slice = session.cgame.interpolated_entities();
    scratch.interpolated.clear();
    for (idx, e) in interp_slice.iter().enumerate() {
        scratch.interpolated.insert(e.number, idx);
    }
    let ps = session.cgame.prediction.predicted_player_state();
    let legacy = session.cgame.state.game_profile.is_legacy();
    let viewed = session.cgame.state.players.get(&ps.client_num);
    let local_info = session.cgame.state.players.get(&frame.local_client_num);
    let local_team =
        local_info.map_or_else(|| i32::from(ps.persistant[PERS_TEAM]), |p| p.team as i32);
    let mine_viewer = LandmineViewer {
        team: viewed.map_or_else(|| i32::from(ps.persistant[PERS_TEAM]), |p| p.team as i32),
        battle_sense: viewed.map_or(0, |p| p.skill_levels[SkillCategory::BattleSense as usize]),
        shoutcaster: session
            .cgame
            .state
            .cast
            .shoutcasters
            .contains(&frame.local_client_num),
        spectator_hidden: legacy && local_team == CgTeam::Spectator as i32,
    };
    let draw_airstrike_planes = model_assets
        .cvars
        .as_deref()
        .and_then(|c| c.0.get_i32("cg_drawAirstrikePlanes"))
        .is_none_or(|v| v != 0);
    let dynamic_lights = model_assets
        .render_cvars
        .as_deref()
        .is_none_or(|c| c.dynamic_lights);
    let mut spotlight_lights = 0usize;
    let third_person = frame_third_person(&frame.output.render);
    scratch.seen.clear();
    scratch.brush_poses.clear();
    scratch.construction_brushes.clear();
    scratch.dynamite.clear();
    scratch.seen_riflenades.clear();

    // `CS_TAGCONNECTS` attachments (`attachtotag`): place riders on their parent's tag.
    scratch.syncs.clear();
    scratch.attached.clear();
    for (idx, ev) in frame.output.render.iter().enumerate() {
        if let CGameRenderEvent::EntitySync { entity_num, .. } = ev {
            scratch.syncs.insert(*entity_num, idx);
        }
    }
    let camera_angles = frame
        .output
        .render
        .iter()
        .rev()
        .find_map(|ev| match ev {
            CGameRenderEvent::CameraUpdate { angles_deg, .. } => Some(*angles_deg),
            _ => None,
        })
        .unwrap_or(ps.viewangles);
    let mounted_camera_tag = {
        let tag_ctx = TagAttachCtx {
            render: &frame.output.render,
            session: &session,
            interp: interp_slice,
            interp_index: &scratch.interpolated,
            syncs: &scratch.syncs,
            vfs: vfs.as_ref().map(|r| &*r.vfs),
            frames: &world.model_frames,
        };
        for e in interp_slice {
            if e.e_flags & EF_TAGCONNECT != 0
                && session.cgame.state.tag_parents.contains_key(&e.number)
            {
                let pose = resolve_tag_attachment(
                    &tag_ctx,
                    &mut world.assets,
                    &mut scratch.attached,
                    e.number,
                    0,
                );
                scratch.attached.insert(e.number, pose);
            }
        }
        collect_tank_bits(
            &tag_ctx,
            &mut world.assets,
            &mut scratch.attached,
            (ps.client_num, ps.e_flags, ps.viewangles),
            &mut scratch.tank_bits,
        );
        (!third_person && (ps.e_flags & EF_MOUNTEDTANK != 0))
            .then(|| {
                resolve_mounted_tank_tag_origin(
                    &tag_ctx,
                    &mut world.assets,
                    &mut scratch.attached,
                    ps.client_num,
                    camera_angles,
                )
            })
            .flatten()
    };
    sync_tank_bits(
        &mut commands,
        world,
        &mut weapons,
        &mut ctx,
        &mut transforms,
        &scratch.tank_bits,
        (ps.client_num, third_person),
    );
    // ET:Legacy `CG_CalcViewValues` (`cg_view.c:1435`): lock first-person `EF_MOUNTEDTANK` cameras
    // directly onto the rendered tank's `mountedMG42Player.origin` (`tag_player` ->
    // `mg42nestbase.md3` -> `mg42nest.md3`) so the view and mounted tank MG viewmodel sit at the
    // cupola height and never drift or jitter relative to the tank / turret underneath.
    if let Some(tag_origin) = mounted_camera_tag {
        let delta = tag_origin - session.cgame.latest_view_base_origin();
        if delta != glam::Vec3::ZERO && delta.is_finite() && delta.length_squared() < 128.0 * 128.0
        {
            for ev in frame.output.render.iter_mut().rev() {
                if let CGameRenderEvent::CameraUpdate { origin, .. } = ev {
                    *origin += delta;
                    break;
                }
            }
        }
    }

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
        // Riders of a `CS_TAGCONNECTS` parent tag use the resolved pose, or are not drawn.
        let attached = scratch.attached.get(entity_num).copied();
        let (origin, angles_deg) = match &attached {
            Some(Some((origin, angles))) => (origin, angles),
            Some(None) => continue,
            None => (origin, angles_deg),
        };
        let ent = scratch
            .interpolated
            .get(entity_num)
            .map(|&i| &interp_slice[i]);
        let state = ent.map(|e| &e.state);
        let e_flags = ent.map_or(0, |e| e.e_flags);
        // `CG_Player`: stationary MG42 / AA gunners are drawn clamped behind their gun.
        let gunner_origin;
        let origin = if *e_type == ET_PLAYER {
            let flags = if is_local && ent.is_none() {
                ps.e_flags
            } else {
                e_flags
            };
            gunner_origin =
                mounted_gunner_origin(*entity_num, flags, *origin, *angles_deg, interp_slice);
            &gunner_origin
        } else {
            origin
        };
        let translation = et_to_bevy_pos(*origin);
        let kind = match entity_visual_kind(*e_type) {
            // Vanilla 2.60b numbers `ET_EVENTS` at `61`.
            EntityVisualKind::AirstrikePlane if !legacy => EntityVisualKind::Hidden,
            kind => kind,
        };
        let under_construction = state.is_some_and(|s| s.powerups == STATE_UNDERCONSTRUCTION);

        // Inline brush models (`cgs.inlineDrawModel`): movers, explosives, constructibles. Like
        // `CG_Mover` / `CG_Explosive` / `CG_Constructible`, brushes ignore `EF_NODRAW` (the game
        // only sets it on items).
        let brush_pose =
            Transform::from_translation(translation).with_rotation(model_rotation(*angles_deg));
        if kind == EntityVisualKind::Constructible {
            // `CG_Constructible`: the built stage (`modelindex`) is drawn as is; the next stage
            // (`modelindex2`) wears `genericConstructionShader` while `STATE_UNDERCONSTRUCTION`.
            for (index, blueprint) in state.into_iter().flat_map(constructible_stages).flatten() {
                let pose = (index, *entity_num, brush_pose);
                if blueprint {
                    scratch.construction_brushes.push(pose);
                } else {
                    scratch.brush_poses.push(pose);
                }
            }
            continue;
        }
        // `CG_Mover` / `CG_Explosive` / `CG_General`: resolve the single render model once so
        // ordinary movers and breakables draw either their visible secondary external model OR
        // their inline BSP brush, never both at once (#382).
        let resolved_model = if kind == EntityVisualKind::Model {
            match resolve_entity_render_model(
                &session,
                *e_type,
                state,
                *inline_model,
                model_path.as_deref(),
                |p| external_model_available(&mut world.assets, &mut weapons, ctx.vfs, p),
            ) {
                EntityRenderModel::InlineBrush(index) => {
                    let pose = (index, *entity_num, brush_pose);
                    if under_construction && matches!(*e_type, ET_MOVER | ET_ALARMBOX) {
                        // `CG_Mover`: the whole entity is drawn with the construction shader.
                        scratch.construction_brushes.push(pose);
                    } else {
                        scratch.brush_poses.push(pose);
                    }
                    continue;
                }
                EntityRenderModel::External(path) => Some(path),
                EntityRenderModel::None => continue,
            }
        } else {
            None
        };
        // `CG_Item` / `CG_Player`: "if set to invisible, skip".
        if e_flags & EF_NODRAW != 0 {
            continue;
        }
        // `CG_Mover` / `CG_General` under construction: `customShader` on the model.
        let model_shader = (under_construction
            && matches!(
                *e_type,
                ET_MOVER
                    | ET_ALARMBOX
                    | ET_CONSTRUCTIBLE_MARKER
                    | ET_GENERAL
                    | ET_GAMEMODEL
                    | ET_MG42_BARREL
                    | ET_AAGUN
            ))
        .then_some(CONSTRUCTION_SHADER);
        let mut frame_anim = None;
        let mut model_fade = None;

        let mut scale = Vec3::ONE;
        let mut pending_translation = None;
        // Velocity (ET) of an incoming artillery shell drawn on its visual arc.
        let mut bent_shell: Option<glam::Vec3> = None;
        let mut weapon_assets_holder = None;
        let mut character_team = None;
        let mut dynamite = None;
        let (mut visual, rotation) = match kind {
            // Flame chunks and smoker columns are drawn by `vfx::entity_fx` (#287 / #288).
            EntityVisualKind::Hidden
            | EntityVisualKind::Constructible
            | EntityVisualKind::FlamethrowerChunk
            | EntityVisualKind::Smoke => continue,
            EntityVisualKind::Character => {
                let mut undressed = false;
                let (path, team, rank, powerups) = if *e_type == ET_CORPSE {
                    let s = state.map_or((0, 0), |s| (s.modelindex, s.modelindex2));
                    let team = if s.0 % 4 == CgTeam::Axis as i32 {
                        CgTeam::Axis
                    } else {
                        CgTeam::Allies
                    };
                    // `time2 == 1`: a Covert Ops took this corpse's uniform.
                    undressed = state.is_some_and(|s| s.time2 == 1);
                    // `BODY_CHARACTER` (`onFireStart`) indexes `CS_CHARACTERS`.
                    let custom = state
                        .filter(|s| (0..MAX_CHARACTERS).contains(&s.on_fire_start))
                        .and_then(|s| game_character(&session, s.on_fire_start));
                    let path = custom.or_else(|| corpse_character(s.0, s.1));
                    (path, team, 0, 0)
                } else if is_local {
                    let team = match ps.persistant[PERS_TEAM] {
                        1 => CgTeam::Axis,
                        2 => CgTeam::Allies,
                        _ => continue,
                    };
                    let class = ps.stats[STAT_PLAYER_CLASS].max(0) as usize;
                    // `CG_CharacterForPlayerstate`: the predicted disguise powerups.
                    let powerups = playerstate_powerup_bits(&ps.powerups);
                    let player = session.cgame.state.players.get(&ps.client_num);
                    let rank = player.map_or(0, |p| {
                        if powerups & (1 << PW_OPS_DISGUISED) != 0 {
                            p.disguised_rank
                        } else {
                            p.rank
                        }
                    });
                    let path = custom_player_character(&session, ps.client_num, powerups)
                        .or_else(|| player_character(team, class, powerups));
                    (path, team, rank, powerups)
                } else {
                    let player = session.cgame.state.players.get(entity_num);
                    let team = player.map_or(CgTeam::Free, |p| p.team);
                    if team == CgTeam::Spectator {
                        continue;
                    }
                    let class = player.map_or(0, |p| p.class as usize);
                    let powerups = state.map_or(0, |s| s.powerups);
                    let rank = player.map_or(0, |p| {
                        if powerups & (1 << PW_OPS_DISGUISED) != 0 {
                            p.disguised_rank
                        } else {
                            p.rank
                        }
                    });
                    let path = custom_player_character(&session, *entity_num, powerups)
                        .or_else(|| player_character(team, class, powerups));
                    (path, team, rank, powerups)
                };
                let held_weapon = if is_local && ent.is_none() {
                    ps.weapon
                } else {
                    ent.map_or(0, |e| e.weapon)
                };
                character_team = Some(held_weapon_skin_team(team, held_weapon, powerups));
                match path {
                    Some(path) => (
                        LiveVisualRef::Character {
                            path: Cow::Borrowed(path),
                            rank,
                            undressed,
                        },
                        Quat::IDENTITY,
                    ),
                    None => {
                        let yaw_only = glam::Vec3::new(0.0, angles_deg.y, 0.0);
                        (LiveVisualRef::Player(team), model_rotation(yaw_only))
                    }
                }
            }
            EntityVisualKind::Item => {
                let legacy = session.cgame.state.game_profile.is_legacy();
                let Some(item) = state.and_then(|s| item_by_index_for(s.modelindex, legacy)) else {
                    continue;
                };
                let model2 = state.and_then(|s| cs_model_ref(&session, s.modelindex2));
                let weapon_file = if item.item_type == ItemType::Weapon
                    && let Some(vfs) = ctx.vfs
                {
                    Some(
                        &weapon_assets_holder
                            .insert(weapons.weapon(vfs, item.weapon as i32))
                            .file,
                    )
                } else {
                    None
                };
                let ground_entity_num = state.map_or(ENTITYNUM_NONE, |s| s.ground_entity_num);
                let item_frame = state.map_or(0, |s| s.frame);
                let last_spin = (item.item_type == ItemType::Weapon && e_flags & EF_SPINNING != 0)
                    .then(|| world.item_spin_angles.entry(*entity_num).or_insert(None));
                let Some(pres) = resolve_item_presentation(
                    item.item_type,
                    item.model(),
                    model2,
                    weapon_file,
                    e_flags,
                    ground_entity_num,
                    item_frame,
                    *angles_deg,
                    frame.cg_time_ms,
                    last_spin,
                ) else {
                    continue;
                };
                scale = pres.scale;
                let custom_shader = dropped_item_custom_shader(
                    item.item_type,
                    item.weapon,
                    state.map_or(0, |s| s.modelindex2),
                    state.map_or(0, |s| s.density),
                    weapon_file,
                );
                let visual = if is_mds_model_path(pres.model) {
                    LiveVisualRef::MdsModel(pres.model)
                } else if let Some(stand) = pres.stand {
                    LiveVisualRef::OnStand {
                        model: pres.model,
                        stand,
                        stand_frame: pres.stand_frame,
                    }
                } else {
                    LiveVisualRef::Model {
                        path: pres.model,
                        skin: None,
                        shader: custom_shader,
                        animated: false,
                    }
                };
                (visual, model_rotation(pres.angles_deg))
            }
            EntityVisualKind::Missile => {
                let w = weapon.map_or_else(|| ent.map_or(0, |e| e.weapon), |w| w as i32);
                let mut translation = translation;
                let mut look = LandmineLook::Mine;
                if w == WP_LANDMINE
                    && let Some(e) = ent
                {
                    look = landmine_look(
                        e.state.effect1_time,
                        e.team_num,
                        e.state.modelindex2 != 0,
                        e.state.density - 1 == ps.client_num,
                        origin.distance(ps.origin),
                        &mine_viewer,
                    );
                    if look == LandmineLook::Hidden {
                        continue;
                    }
                    // Armed / buried mines sit 8 units into the ground; the marker flag is
                    // raised back by 8 (`CG_DrawMineMarkerFlag`).
                    if matches!(e.state.effect1_time, 1 | 2) && look != LandmineLook::Flag {
                        translation.y -= 8.0;
                    }
                }
                if w == WP_DYNAMITE {
                    dynamite = Some(state.map_or(0, |s| s.effect1_time));
                }
                let assets = ctx
                    .vfs
                    .map(|vfs| &**weapon_assets_holder.insert(weapons.weapon(vfs, w)));
                // Incoming artillery flies the visual arc of `vfx::arty_flight`.
                if let (Some(flights), Some(s)) = (arty.as_deref(), state) {
                    match flights.view(*entity_num, *e_type, w, s, frame.cg_time_ms as f32) {
                        ShellView::Arc { pos, vel } => {
                            translation = et_to_bevy_pos(pos);
                            bent_shell = Some(vel);
                        }
                        ShellView::Pending => continue,
                        ShellView::Plain => {}
                    }
                }
                pending_translation = Some(translation);
                let velocity_et = ent.map_or(glam::Vec3::ZERO, |e| e.velocity);
                let riflenade_state = if is_riflenade_weapon(w) {
                    scratch.seen_riflenades.insert(*entity_num);
                    Some(world.rifle_grenade_dirs.entry(*entity_num).or_default())
                } else {
                    None
                };
                let missile_rot = missile_model_rotation(
                    w,
                    *angles_deg,
                    *origin,
                    velocity_et,
                    state,
                    frame.cg_time_ms,
                    riflenade_state,
                );
                let missile_rot = bent_shell.map_or(missile_rot, |vel| {
                    let spin = frame.cg_time_ms as f32 * 0.25;
                    et_axis_to_bevy_rotation(missile_axis_from_forward(vel, spin))
                });
                let (visual, rot) = match (look, assets) {
                    (LandmineLook::Flag, Some(assets)) => {
                        let team = ent.map_or(0, |e| e.team_num);
                        match assets.file.mod_models[mine_flag_slot(team)].as_deref() {
                            Some(flag) => {
                                frame_anim = Some(FrameAnim::Loop {
                                    first: 0,
                                    count: MINE_FLAG_FRAMES,
                                    frame_ms: MINE_FLAG_FRAME_MS,
                                    offset: state.map_or(0, |s| s.frame),
                                    stop_at_end: false,
                                    hold_last: false,
                                    restart_token: 0,
                                });
                                (LiveVisualRef::model(flag), mine_flag_rotation(*angles_deg))
                            }
                            None => (
                                LiveVisualRef::Missile {
                                    path: assets.file.missile_model.as_deref(),
                                    skin: missile_team_skin(team, &assets.file),
                                    shader: None,
                                },
                                missile_rot,
                            ),
                        }
                    }
                    _ => {
                        let (path, skin) = if *e_type == ET_FLAMEBARREL {
                            (Some(FLAMEBARREL_MODEL), None)
                        } else {
                            let team = ent.map_or(0, |e| e.team_num);
                            (
                                assets.and_then(|a| a.file.missile_model.as_deref()),
                                assets.and_then(|a| missile_team_skin(team, &a.file)),
                            )
                        };
                        let shader = (look == LandmineLook::Ghost).then_some(CONSTRUCTION_SHADER);
                        (LiveVisualRef::Missile { path, skin, shader }, missile_rot)
                    }
                };
                (visual, rot)
            }
            EntityVisualKind::Cabinet(health) => {
                let stock =
                    state.map_or(0, |s| cabinet_stock_count(s.on_fire_start, s.on_fire_end)) as u8;
                (
                    LiveVisualRef::Cabinet { health, stock },
                    model_rotation(*angles_deg),
                )
            }
            EntityVisualKind::AirstrikePlane => {
                // `CG_MovePlane`: removable, and hidden while `time < 0` (ETGold: except the
                // pre-roll, see `airstrike_plane_drawn`).
                if !draw_airstrike_planes || state.is_some_and(|s| !airstrike_plane_drawn(s.time)) {
                    continue;
                }
                let axis = ent.is_some_and(|e| e.team_num == CgTeam::Axis as i32);
                let (path, plane_scale) = airstrike_plane(bsp, axis);
                if plane_scale != glam::Vec3::ZERO {
                    scale = et_scale_to_bevy(plane_scale);
                }
                let anim = FrameAnim::Loop {
                    first: 0,
                    count: PROPELLER_FRAMES,
                    frame_ms: PROPELLER_FRAME_MS,
                    offset: state.map_or(0, |s| s.frame),
                    stop_at_end: false,
                    hold_last: false,
                    restart_token: 0,
                };
                frame_anim = Some(anim);
                let first_seen_ms = world
                    .airstrike_planes
                    .get(entity_num)
                    .map_or(frame.cg_time_ms, |f| f.first_seen_ms);
                world.airstrike_planes.insert(
                    *entity_num,
                    AirstrikeFlight {
                        first_seen_ms,
                        last_ms: frame.cg_time_ms,
                        origin: *origin,
                        velocity: state.map_or(glam::Vec3::ZERO, |s| s.pos.tr_delta),
                        angles: *angles_deg,
                        scale,
                        anim,
                    },
                );
                model_fade = Some(airstrike_fade_in_alpha(
                    frame.cg_time_ms.wrapping_sub(first_seen_ms),
                ));
                (LiveVisualRef::model(path), model_rotation(*angles_deg))
            }
            EntityVisualKind::Model => {
                let s = state;
                let Some(path) = resolved_model else {
                    continue;
                };
                if let Some(s) = s
                    && (*e_type == ET_GAMEMODEL || (*e_type == ET_MOVER && s.density & 1 != 0))
                {
                    scale = entity_model_scale(s.angles2);
                }
                // Mounted guns track the viewed gunner's predicted view (`CG_General`,
                // `cg_ents.c:404-429`), including when spectating (`ps.client_num`, #399).
                let angles = mounted_barrel_render_angles(
                    *e_type,
                    s.map_or(-1, |s| s.other_entity_num),
                    *angles_deg,
                    ps.client_num,
                    ps.viewlocked,
                    ps.viewangles,
                );
                let visual = if is_mds_model_path(path) {
                    LiveVisualRef::MdsModel(path)
                } else {
                    // `CG_General`: `ET_GAMEMODEL` `customSkin = gameModelSkins[modelindex2]`.
                    let skin = s
                        .filter(|s| *e_type == ET_GAMEMODEL && s.modelindex2 > 0)
                        .and_then(|s| game_model_skin(&session, s.modelindex2));
                    // `CG_Explosive` always draws frame 0.
                    frame_anim = Some(match s {
                        Some(s) if *e_type != ET_EXPLOSIVE => FrameAnim::for_entity(*e_type, s),
                        _ => FrameAnim::Fixed(0),
                    });
                    LiveVisualRef::Model {
                        path,
                        skin,
                        shader: model_shader,
                        animated: false,
                    }
                };
                (visual, model_rotation(angles))
            }
            EntityVisualKind::Beam => {
                let (start_et, end_et) = match state {
                    Some(s) => {
                        beam_endpoints_at(s, frame.cg_time_ms, session.cgame.interpolator.splines())
                    }
                    None => (*origin, *origin + glam::Vec3::X * 32.0),
                };
                let start_bevy = et_to_bevy_pos(start_et);
                let end_bevy = et_to_bevy_pos(end_et);
                let delta = end_bevy - start_bevy;
                let len = delta.length();
                if len < 0.5 {
                    continue;
                }
                // `CG_Beam_2` (`ET_BEAM_2`): `frame = 2` (`spanWidth = 2`), `radius = 8` UV tile;
                // `CG_Beam` (`ET_BEAM`): `frame = 0` (`spanWidth = 1`), `256`-unit UV tile.
                let (radius, tile_period) = if *e_type == ET_BEAM_2 {
                    (2.0_f32, 8.0_f32)
                } else {
                    (1.0_f32, 256.0_f32)
                };
                let color_rgb = state.map_or([255, 255, 255], |s| beam_color_rgb(s.angles2));
                let shader = beam_shader_name(&session, *e_type, state);
                let tile_u = beam_tile_u_bucket(len, tile_period);
                pending_translation = Some((start_bevy + end_bevy) * 0.5);
                scale = Vec3::new(radius, len, radius);
                let dir = delta / len;
                let rot = Quat::from_rotation_arc(Vec3::Y, dir);
                (
                    LiveVisualRef::Beam {
                        shader,
                        color_rgb,
                        tile_u,
                    },
                    rot,
                )
            }
            EntityVisualKind::Spotlight => {
                let color_rgb = unpack_packed_rgb(
                    state.map_or(0, |s| s.dl_intensity | s.constant_light),
                    [255, 245, 210],
                );
                let radius = state
                    .map(|s| s.frame as f32)
                    .filter(|&r| r >= 8.0)
                    .unwrap_or(48.0)
                    .clamp(16.0, 256.0);
                let length = state
                    .map(|s| s.density as f32)
                    .filter(|&l| l >= 32.0)
                    .unwrap_or(512.0)
                    .clamp(64.0, 2048.0);
                let rot = if let Some(s) = state
                    && (s.origin2 - *origin).length_squared() > 1.0
                {
                    let dir = (et_to_bevy_pos(s.origin2) - translation).normalize_or_zero();
                    if dir.length_squared() > 1e-4 {
                        Quat::from_rotation_arc(Vec3::X, dir)
                    } else {
                        model_rotation(*angles_deg)
                    }
                } else {
                    model_rotation(*angles_deg)
                };
                let emit_light = dynamic_lights && spotlight_lights < MAX_DYNAMIC_SPOTLIGHTS;
                if emit_light {
                    spotlight_lights += 1;
                }
                (
                    LiveVisualRef::Spotlight {
                        color_rgb,
                        radius_q: radius.round() as u16,
                        length_q: length.round() as u16,
                        emit_light,
                    },
                    rot,
                )
            }
            EntityVisualKind::Corona => {
                let raw_scale = state.map_or(255, |s| s.density);
                let corona_scale = if raw_scale == 0 {
                    1.0
                } else {
                    ((raw_scale & 0x3FF) as f32 / 255.0).clamp(0.15, 4.0)
                };
                let color_rgb =
                    unpack_packed_rgb(state.map_or(0, |s| s.dl_intensity), [255, 240, 210]);
                scale = Vec3::splat(corona_scale);
                (LiveVisualRef::Corona { color_rgb }, Quat::IDENTITY)
            }
        };
        let effective_anim =
            frame_anim.unwrap_or_else(|| FrameAnim::Fixed(state.map_or(0, |s| s.frame)));
        if let LiveVisualRef::Model { animated, .. } = &mut visual {
            *animated = !matches!(effective_anim, FrameAnim::Fixed(0));
        }
        let transform = Transform::from_translation(pending_translation.unwrap_or(translation))
            .with_rotation(rotation)
            .with_scale(scale);
        scratch.seen.insert(*entity_num);

        // PVS box of the entity (#214): beams and spotlight cones reach far beyond it.
        // Tag-attached riders (e.g. players manning a tank) also inherit their parent's PVS
        // clusters so they stay visible whenever the parent vehicle is visible (#318).
        // Bent artillery shells start far outside the map: never PVS-cull them.
        let long_range = matches!(kind, EntityVisualKind::Beam | EntityVisualKind::Spotlight)
            || bent_shell.is_some();
        let pvs_bounds = (!long_range).then(|| {
            state.map_or((glam::Vec3::splat(-8.0), glam::Vec3::splat(8.0)), |s| {
                unpack_entity_bbox(s, bsp)
            })
        });
        let parent_pvs_box = attached
            .is_some()
            .then(|| session.cgame.state.tag_parents.get(entity_num).copied())
            .flatten()
            .and_then(|parent| {
                let p_origin = scratch
                    .attached
                    .get(&parent)
                    .copied()
                    .flatten()
                    .map(|(o, _)| o)
                    .or_else(|| {
                        scratch.syncs.get(&parent).and_then(|&idx| {
                            match &frame.output.render[idx] {
                                CGameRenderEvent::EntitySync { origin, .. } => Some(*origin),
                                _ => None,
                            }
                        })
                    })?;
                let p_bounds = scratch
                    .interpolated
                    .get(&parent)
                    .map(|&i| unpack_entity_bbox(&interp_slice[i].state, bsp))
                    .unwrap_or((glam::Vec3::splat(-8.0), glam::Vec3::splat(8.0)));
                Some((p_origin, p_bounds))
            });
        let needs_spawn = match world.spawned.get(entity_num) {
            Some((entity, existing)) if existing.matches(&visual) => {
                if let Ok((mut t, mut pvs)) = transforms.get_mut(*entity) {
                    t.set_if_neq(transform);
                    if let (Some(bsp), Some((mins, maxs))) = (bsp, pvs_bounds) {
                        refresh_live_pvs(
                            bsp,
                            &mut world.pvs_anchors,
                            *entity_num,
                            *origin,
                            (mins, maxs),
                            parent_pvs_box,
                            &mut pvs,
                        );
                    }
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
            let owned_visual = visual.into_owned();
            world.pvs_anchors.insert(*entity_num, *origin);
            let pvs = match (bsp, pvs_bounds) {
                (Some(bsp), Some(bounds)) => {
                    live_pvs_with_parent(bsp, *origin, bounds, parent_pvs_box)
                }
                _ => PvsCluster::from_clusters(Vec::new()),
            };
            // Projectiles, landmines and pickups are too small for the shadow cascades (#213).
            let shadow_caster = !matches!(kind, EntityVisualKind::Missile | EntityVisualKind::Item);
            let entity = spawn_visual(
                &mut commands,
                &mut world.assets,
                &mut ctx,
                &mut characters,
                &mut weapons,
                &owned_visual,
                *entity_num,
                transform,
                pvs,
                shadow_caster,
            );
            debug!(entity_num, e_type, visual = ?owned_visual, "spawned live entity");
            world.spawned.insert(*entity_num, (entity, owned_visual));
        }
        if let Some(alpha) = model_fade
            && let Some((entity, _)) = world.spawned.get(entity_num)
        {
            commands.entity(*entity).insert(ModelFade(alpha));
        }
        // Networked animation state for the character rig (inserted on spawn, so it is
        // available from the next frame). The local body comes from the predicted playerstate
        // (`BG_PlayerStateToEntityState`).
        if let Some((entity, LiveVisual::Character { .. })) = world.spawned.get(entity_num)
            && let Ok(mut anim) = anim_states.get_mut(*entity)
        {
            // Lean (`CG_PredictLean`): the predicted `ps->leanf` for the view body, ET:Legacy's
            // `STAT_PS_FLAGS` lean bits in `constantLight` for everyone else.
            let lean = if is_local && ent.is_none() {
                LeanInput::Offset(ps.leanf)
            } else if legacy {
                LeanInput::Flags(state.map_or(0, |s| s.constant_light))
            } else {
                LeanInput::None
            };
            anim.set_presentation(
                character_team.unwrap_or_default(),
                *e_type == ET_CORPSE,
                lean,
            );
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
                anim.set_on_ground(Some(ps.ground_entity_num != ENTITYNUM_NONE));
            } else if let Some(ent) = ent {
                // When `next_snap` is temporarily absent for a `TR_INTERPOLATE` player,
                // `ent.velocity` drops to zero; fall back to the server's `pos.trDelta` velocity
                // so travel lean and locomotion speed do not snap to zero on a late snapshot.
                let velocity = if ent.velocity == glam::Vec3::ZERO
                    && ent.state.pos.tr_type == TrajectoryType::Interpolate
                    && ent.state.pos.tr_delta.is_finite()
                {
                    ent.state.pos.tr_delta
                } else {
                    ent.velocity
                };
                if ent.teleported {
                    anim.reset_velocity_smoothing();
                }
                anim.set_entity_state(
                    ent.state.legs_anim,
                    ent.state.torso_anim,
                    *angles_deg,
                    ent.state.angles2.y,
                    ent.e_flags,
                    ent.weapon,
                    velocity,
                );
                // Only a live player's body has a meaningful ground entity (ragdoll landing).
                anim.set_on_ground(
                    (*e_type == ET_PLAYER).then_some(ent.state.ground_entity_num != ENTITYNUM_NONE),
                );
            }
        }
        // Update animated `.mds` skeletal entity frames in place when `state.frame` advances,
        // reusing the instance's pose and vertex scratch (#205). Hidden (PVS-culled or
        // otherwise invisible) instances keep their old frame and catch up once visible.
        if let Some((entity, LiveVisual::MdsModel(_))) = world.spawned.get(entity_num)
            && let Some(s) = state
            && let Ok((mut inst, visible)) = instances.mds.get_mut(*entity)
            && visible.get()
        {
            let target_frame =
                (s.frame.max(0) as usize).min(inst.model.frames.len().saturating_sub(1));
            if target_frame != inst.last_frame && inst.skin_frame(target_frame, ctx.meshes) {
                inst.last_frame = target_frame;
            }
        }
        // Animated `.md3` / `.mdc` vertex models (#275): `s.frame`, `torsoAnim` loops,
        // propellers and mine flags. Hidden instances keep their pose until visible again.
        if let Some((entity, LiveVisual::Model { .. })) = world.spawned.get(entity_num)
            && let Ok((mut inst, visible)) = instances.vertex.get_mut(*entity)
        {
            if visible.get() {
                let drawn = inst.animate(effective_anim, frame.cg_time_ms, ctx.meshes);
                scratch.model_frames.insert(*entity_num, drawn);
            } else if let Some(last) = world.model_frames.get(entity_num) {
                scratch.model_frames.insert(*entity_num, *last);
            }
        }
        if let Some(effect1_time) = dynamite {
            scratch.dynamite.push((*entity_num, *origin, effect1_time));
        }
        // #399: attach `mg42muzzleflash` and `MuzzleAnchor` to `ET_MG42_BARREL`, `ET_AAGUN`,
        // and third-person `EF_MOUNTEDTANK` gunners so 3D flashes and muzzle anchors work even
        // though handheld weapons are hidden while mounted.
        let flash_e_flags = if is_local && ent.is_none() {
            ps.e_flags
        } else {
            ent.map_or(0, |e| e.e_flags)
        };
        let flash_spec = mounted_flash_spec(
            *entity_num,
            *e_type,
            flash_e_flags,
            state.map_or(-1, |s| s.other_entity_num),
            state.map_or(0, |s| s.modelindex2),
            ps.client_num,
            third_person,
        );
        // Third-person tank gunners flash at the tank-top gun's `tag_flash`
        // (`mountedMG42Flash`); without a resolved nest, fall back to the gunner's facing.
        let flash_mount = flash_spec.and_then(|spec| {
            let tank_gun = (*e_type == ET_PLAYER && flash_e_flags & EF_MOUNTEDTANK != 0)
                .then(|| {
                    scratch
                        .tank_bits
                        .iter()
                        .find(|b| b.gunner == Some(*entity_num))
                })
                .flatten()
                .and_then(|b| world.tank_bits.get(&b.mover).map(|n| (n.gun, b.flash_tag)));
            if let Some((gun, flash_tag)) = tank_gun {
                let local = tag_pose_to_bevy(&TagPose {
                    origin: flash_tag.0,
                    axis: flash_tag.1,
                })
                .with_scale(Vec3::splat(spec.scale));
                return Some((spec, gun, local));
            }
            let &(parent, _) = world.spawned.get(entity_num)?;
            let local = if *e_type == ET_PLAYER {
                // Character roots carry no rotation: orient the offset by the gunner's aim.
                let axis = angles_to_axis(*angles_deg);
                tag_pose_to_bevy(&TagPose {
                    origin: axis * spec.local_pos_et,
                    axis,
                })
            } else {
                Transform::from_translation(et_to_bevy_pos(spec.local_pos_et))
            }
            .with_scale(Vec3::splat(spec.scale));
            Some((spec, parent, local))
        });
        if let Some((spec, parent, local)) = flash_mount {
            let fired_now = entity_fired_this_frame(&frame.output, spec.shooter_entity)
                || entity_fired_this_frame(&frame.output, *entity_num);
            if let Some(entry) = world
                .mounted_flashes
                .get_mut(entity_num)
                .filter(|f| f.parent == parent)
            {
                if fired_now {
                    entry.fired_ms = Some(frame.cg_time_ms);
                }
                let want_vis = entry.fired_ms.is_some_and(|t| {
                    frame.cg_time_ms.wrapping_sub(t) < MUZZLE_FLASH_TIME_MS.max(1)
                        || t == frame.cg_time_ms
                });
                if entry.visible != want_vis {
                    entry.visible = want_vis;
                    commands.entity(entry.node).insert(if want_vis {
                        Visibility::Inherited
                    } else {
                        Visibility::Hidden
                    });
                }
                if entry.anchor_entity != spec.anchor_entity {
                    entry.anchor_entity = spec.anchor_entity;
                    commands.entity(entry.node).insert(MuzzleAnchor {
                        entity_num: spec.anchor_entity,
                        left_hand: false,
                    });
                }
                if entry.local != local {
                    entry.local = local;
                    commands.entity(entry.node).insert(local);
                }
            } else {
                if let Some(old) = world.mounted_flashes.remove(entity_num) {
                    commands.entity(old.node).try_despawn();
                }
                let node = commands
                    .spawn((
                        Name::new("MountedMuzzleFlash"),
                        local,
                        if fired_now {
                            Visibility::Inherited
                        } else {
                            Visibility::Hidden
                        },
                        MuzzleAnchor {
                            entity_num: spec.anchor_entity,
                            left_hand: false,
                        },
                        ChildOf(parent),
                    ))
                    .id();
                if let Some(parts) = weapons.static_parts(MG42_MUZZLE_FLASH_MODEL, None, &mut ctx) {
                    for (mesh, material) in parts.iter() {
                        let child = material
                            .spawn_mesh(&mut commands, mesh.clone(), Transform::IDENTITY, node)
                            .insert(NotShadowCaster)
                            .id();
                        tag_model_deform_entity(
                            &mut commands,
                            child,
                            mesh,
                            ctx.material_animations,
                        );
                    }
                }
                world.mounted_flashes.insert(
                    *entity_num,
                    MountedFlashState {
                        parent,
                        node,
                        anchor_entity: spec.anchor_entity,
                        visible: fired_now,
                        local,
                        fired_ms: fired_now.then_some(frame.cg_time_ms),
                    },
                );
            }
        } else if let Some(old) = world.mounted_flashes.remove(entity_num) {
            commands.entity(old.node).try_despawn();
        }
    }
    std::mem::swap(&mut world.model_frames, &mut scratch.model_frames);
    scratch.model_frames.clear();

    world.spawned.retain(|num, (entity, _)| {
        let keep = scratch.seen.contains(num);
        if !keep {
            // A plane the server freed (gone from the snapshot, not merely undrawn) flies on.
            match world.airstrike_planes.remove(num) {
                Some(flight)
                    if draw_airstrike_planes && !scratch.interpolated.contains_key(num) =>
                {
                    world.airstrike_flyouts.push(AirstrikeFlyout {
                        entity: *entity,
                        flight,
                    });
                }
                _ => commands.entity(*entity).despawn(),
            }
        }
        keep
    });
    world
        .airstrike_planes
        .retain(|num, _| world.spawned.contains_key(num));
    let now_ms = frame.cg_time_ms;
    world.airstrike_flyouts.retain(|flyout| {
        let f = &flyout.flight;
        let t = now_ms.wrapping_sub(f.last_ms) as f32 / 1000.0;
        let pose = airstrike_flyout_pose(f, t).filter(|_| draw_airstrike_planes);
        let Some((origin, angles, alpha)) = pose else {
            commands.entity(flyout.entity).try_despawn();
            return false;
        };
        let Ok((mut tf, mut pvs)) = transforms.get_mut(flyout.entity) else {
            commands.entity(flyout.entity).try_despawn();
            return false;
        };
        tf.set_if_neq(
            Transform::from_translation(et_to_bevy_pos(origin))
                .with_rotation(model_rotation(angles))
                .with_scale(f.scale),
        );
        commands.entity(flyout.entity).insert(ModelFade(alpha));
        // It leaves the clustered world: never PVS-cull it (depth still occludes it).
        if !pvs.clusters.is_empty() {
            *pvs = PvsCluster::from_clusters(Vec::new());
        }
        if let Ok((mut inst, visible)) = instances.vertex.get_mut(flyout.entity)
            && visible.get()
        {
            inst.animate(f.anim, now_ms, ctx.meshes);
        }
        true
    });
    world
        .pvs_anchors
        .retain(|num, _| world.spawned.contains_key(num));
    world
        .rifle_grenade_dirs
        .retain(|num, _| scratch.seen_riflenades.contains(num));
    world
        .item_spin_angles
        .retain(|num, _| world.spawned.contains_key(num));
    world
        .mounted_flashes
        .retain(|num, _| world.spawned.contains_key(num));

    // Scripted `CS_DLIGHTS` light styles are gated by `r_dynamiclight`, while dynamite fuse glow
    // (`CG_DynamiteTrail`, `REF_FORCE_DLIGHT`) is always emitted even under `r_dynamiclight 0`
    // (#396).
    collect_frame_lights(
        &frame.output.render,
        &scratch.dynamite,
        &mut world.dynamite_seen,
        frame.cg_time_ms,
        dynamic_lights,
        &mut scratch.lights,
    );
    sync_scripted_dlights(
        &mut commands,
        &scratch.lights,
        ps.origin,
        &mut world.dlights,
        &mut dlights,
        &mut scratch.lit,
    );

    // Brush entities only render while present in the snapshot, at their networked pose
    // (`CG_Mover` draws `cgs.inlineDrawModel[modelindex]` once per entity, #281): the first
    // entity of a BSP-placed `*N` drives the pre-spawned parts, every other one gets its own
    // live instance.
    let bsp_key = model_assets
        .loaded_map
        .as_deref()
        .and_then(|m| m.bsp.as_ref())
        .map_or(0, |bsp| Arc::as_ptr(bsp) as usize);
    if world.placed_brushes_map != Some(bsp_key) || !brushes.added.is_empty() {
        world.placed_brushes.clear();
        world
            .placed_brushes
            .extend(brushes.placed.iter().map(|(brush, _, _)| brush.model_index));
        world.placed_brushes_map = Some(bsp_key);
    }
    let extra = assign_brush_poses(
        &mut scratch.brush_poses,
        &world.placed_brushes,
        &mut scratch.placed_brush_poses,
    );
    for (brush, mut transform, mut vis) in &mut brushes.placed {
        if let Some(pose) = scratch.placed_brush_poses.get(&brush.model_index) {
            transform.set_if_neq(*pose);
            vis.set_if_neq(Visibility::Inherited);
        } else {
            vis.set_if_neq(Visibility::Hidden);
        }
    }
    sync_construction_brushes(
        &mut commands,
        &mut ctx,
        model_assets.loaded_map.as_deref(),
        world,
        &scratch.construction_brushes,
        &mut brushes.instances,
    );
    sync_live_brush_instances(
        &mut commands,
        &mut model_assets.meshes,
        model_assets.loaded_map.as_deref(),
        world,
        &scratch.brush_poses[..extra],
        &mut brushes.instances,
    );
}

/// Spawns / places / despawns the [`CONSTRUCTION_SHADER`] overlays of `poses` (`CG_Mover` /
/// `CG_Constructible` `customShader` while `STATE_UNDERCONSTRUCTION`): the brush's own surfaces
/// are replaced by the translucent blueprint, never drawn opaquely underneath it.
fn sync_construction_brushes(
    commands: &mut Commands,
    ctx: &mut Q3ModelAssetCtx<'_>,
    loaded_map: Option<&LoadedMapAssets>,
    world: &mut LiveWorld,
    poses: &[(usize, i32, Transform)],
    instances: &mut LiveBrushInstanceQuery<'_, '_>,
) {
    if !world.construction_brushes.is_empty() {
        if poses.is_empty() {
            for (_, overlay) in world.construction_brushes.drain() {
                commands.entity(overlay).try_despawn();
            }
        } else {
            world.active_brush_keys.clear();
            world
                .active_brush_keys
                .extend(poses.iter().map(|&(m, e, _)| (e, m)));
            let active = &world.active_brush_keys;
            world.construction_brushes.retain(|key, overlay| {
                let keep = active.contains(key);
                if !keep {
                    commands.entity(*overlay).try_despawn();
                }
                keep
            });
        }
    }
    for &(model_index, entity_num, pose) in poses {
        if let Some(&overlay) = world.construction_brushes.get(&(entity_num, model_index)) {
            if let Ok((_, mut transform)) = instances.get_mut(overlay) {
                transform.set_if_neq(pose);
            }
            continue;
        }
        let Some(parts) = loaded_map.and_then(|m| m.inline_models.get(&model_index)) else {
            continue;
        };
        let Some(material) = model_material_q3(ctx, CONSTRUCTION_SHADER) else {
            continue;
        };
        let overlay = commands
            .spawn((
                Name::new(format!("Construction_{entity_num}_{model_index}")),
                LiveBrushInstance {
                    entity_num,
                    model_index,
                },
                pose,
                Visibility::Inherited,
            ))
            .id();
        for part in parts {
            if part.shadow_only_material.is_some() {
                continue;
            }
            material
                .spawn_mesh(commands, part.mesh.clone(), Transform::IDENTITY, overlay)
                .insert(NotShadowCaster);
        }
        world
            .construction_brushes
            .insert((entity_num, model_index), overlay);
    }
}

/// Sorts `poses` by `(model index, entity number)` (deduplicated) and splits them: the first
/// entity of every model in `placed` is written to `placed_poses`; the remaining poses (extra
/// instances and unplaced models) are moved to the front of `poses`. Returns their count.
fn assign_brush_poses(
    poses: &mut Vec<(usize, i32, Transform)>,
    placed: &HashSet<usize>,
    placed_poses: &mut HashMap<usize, Transform>,
) -> usize {
    poses.sort_by_key(|(model, entity, _)| (*model, *entity));
    poses.dedup_by_key(|(model, entity, _)| (*model, *entity));
    placed_poses.clear();
    let mut extra = 0;
    for i in 0..poses.len() {
        let (model, _, pose) = poses[i];
        if placed.contains(&model) && !placed_poses.contains_key(&model) {
            placed_poses.insert(model, pose);
        } else {
            poses.swap(extra, i);
            extra += 1;
        }
    }
    extra
}

/// Spawns / places / despawns the live-only inline brush instances of `extra` from
/// [`LoadedMapAssets::inline_models`] (#281).
fn sync_live_brush_instances(
    commands: &mut Commands,
    meshes: &mut Assets<Mesh>,
    loaded_map: Option<&LoadedMapAssets>,
    world: &mut LiveWorld,
    extra: &[(usize, i32, Transform)],
    instances: &mut LiveBrushInstanceQuery<'_, '_>,
) {
    let map_key = loaded_map
        .and_then(|m| m.bsp.as_ref())
        .map_or(0, |bsp| Arc::as_ptr(bsp) as usize);
    if world.brush_instances_map != map_key {
        // The previous map's parts were despawned with its `MapEntity`s.
        world.brush_instances.clear();
        world.brush_instances_map = map_key;
    }
    if !world.brush_instances.is_empty() {
        if extra.is_empty() {
            for (_, mut parts) in world.brush_instances.drain() {
                for part in parts.drain(..) {
                    commands.entity(part).try_despawn();
                }
            }
        } else {
            world.active_brush_keys.clear();
            world
                .active_brush_keys
                .extend(extra.iter().map(|&(m, e, _)| (e, m)));
            let active = &world.active_brush_keys;
            world.brush_instances.retain(|key, parts| {
                let keep = active.contains(key);
                if !keep {
                    for part in parts.drain(..) {
                        commands.entity(part).try_despawn();
                    }
                }
                keep
            });
        }
    }
    for &(model_index, entity_num, pose) in extra {
        let key = (entity_num, model_index);
        if let Some(parts) = world.brush_instances.get(&key) {
            for &part in parts {
                if let Ok((_, mut transform)) = instances.get_mut(part) {
                    transform.set_if_neq(pose);
                }
            }
            continue;
        }
        let parts = loaded_map
            .and_then(|m| m.inline_models.get(&model_index))
            .map(|parts| {
                parts
                    .iter()
                    .enumerate()
                    .map(|(part_idx, part)| {
                        let mut ec = spawn_inline_model_part(
                            commands,
                            meshes,
                            model_index,
                            part_idx,
                            part,
                            pose,
                        );
                        ec.insert(LiveBrushInstance {
                            entity_num,
                            model_index,
                        });
                        ec.id()
                    })
                    .collect()
            })
            .unwrap_or_default();
        world.brush_instances.insert(key, parts);
    }
}

/// The `CS_SCREENFADE` overlay (disjoint from the viewmodel visibility query).
type ScreenFadeQuery<'w, 's> = Query<
    'w,
    's,
    (&'static mut BackgroundColor, &'static mut Visibility),
    (With<ScreenFadeOverlay>, Without<FirstPersonViewModel>),
>;

/// Show the black `CS_SCREENFADE` overlay at `alpha` (spawned on first use, behind the HUD).
fn sync_screen_fade(commands: &mut Commands, overlay: &mut ScreenFadeQuery<'_, '_>, alpha: f32) {
    let alpha = alpha.clamp(0.0, 1.0);
    let color = BackgroundColor(Color::srgba(0.0, 0.0, 0.0, alpha));
    let visibility = if alpha > 0.0 {
        Visibility::Inherited
    } else {
        Visibility::Hidden
    };
    if overlay.is_empty() {
        if alpha > 0.0 {
            commands.spawn((
                ScreenFadeOverlay,
                Node {
                    position_type: PositionType::Absolute,
                    width: Val::Percent(100.0),
                    height: Val::Percent(100.0),
                    ..default()
                },
                color,
                visibility,
                GlobalZIndex(-1),
            ));
        }
        return;
    }
    for (mut bg, mut vis) in overlay.iter_mut() {
        bg.set_if_neq(color);
        vis.set_if_neq(visibility);
    }
}

/// Pooled scripted dlights (disjoint from live entities and brush models).
type ScriptedDlightQuery<'w, 's> = Query<
    'w,
    's,
    (&'static mut Transform, &'static mut PointLight),
    (
        With<ScriptedDlight>,
        Without<LiveEntity>,
        Without<InlineBrushModel>,
    ),
>;

/// One pooled entity light of a frame: a `CS_DLIGHTS` light style or a dynamite dlight.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FrameLight {
    /// Pool key: the entity number of scripted lights, `-(n + 1)` for dynamite `n`.
    pub key: i32,
    /// ET origin.
    pub origin: glam::Vec3,
    /// Linear RGB.
    pub color: [f32; 3],
    /// Brightness (`1.0` = full).
    pub intensity: f32,
    /// Radius (units).
    pub radius: f32,
}

/// The `CGameRenderEvent::ScriptedLight`s (`CG_AddLightstyle` dlights) of `render`.
fn scripted_frame_lights(render: &[CGameRenderEvent]) -> impl Iterator<Item = FrameLight> + '_ {
    render.iter().filter_map(|ev| match ev {
        CGameRenderEvent::ScriptedLight {
            entity_num,
            origin,
            color,
            intensity,
            radius,
        } => Some(FrameLight {
            key: *entity_num,
            origin: *origin,
            color: *color,
            intensity: *intensity,
            radius: *radius,
        }),
        _ => None,
    })
}

/// `CG_DynamiteTrail` (`REF_FORCE_DLIGHT`, radius 320): armed dynamite (`effect1Time` = arm
/// time) pulses red ever faster over its 30 s fuse; unarmed dynamite glows yellow, fading out
/// over 15.5 s from when it was first drawn (`trailTime`).
#[must_use]
pub fn dynamite_light(
    entity_num: i32,
    origin: glam::Vec3,
    effect1_time: i32,
    first_seen_ms: i32,
    now_ms: i32,
) -> FrameLight {
    let (color, intensity) = if effect1_time != 0 {
        let elapsed = now_ms.saturating_sub(effect1_time) as f32;
        let mult = 0.004 * elapsed / 30_000.0;
        ([1.0, 0.0, 0.0], (elapsed * mult).sin().abs())
    } else {
        let mult = 1.0 - now_ms.saturating_sub(first_seen_ms) as f32 / 15_500.0;
        ([1.0, 1.0, 0.0], mult.clamp(0.0, 1.0))
    };
    FrameLight {
        key: -(entity_num + 1),
        origin,
        color,
        intensity,
        radius: 320.0,
    }
}

/// Collects this frame's dynamic lights into `out`: ordinary scripted `CS_DLIGHTS` obey
/// `dynamic_lights` (`r_dynamiclight`), while dynamite fuse glow (`REF_FORCE_DLIGHT` in
/// `CG_DynamiteTrail`) is always preserved even when `r_dynamiclight 0` (#396).
pub fn collect_frame_lights(
    render: &[CGameRenderEvent],
    dynamite: &[(i32, glam::Vec3, i32)],
    dynamite_seen: &mut HashMap<i32, i32>,
    cg_time_ms: i32,
    dynamic_lights: bool,
    out: &mut Vec<FrameLight>,
) {
    out.clear();
    if dynamic_lights {
        out.extend(scripted_frame_lights(render));
    }
    dynamite_seen.retain(|num, _| dynamite.iter().any(|(n, ..)| n == num));
    for &(entity_num, origin, effect1_time) in dynamite {
        let seen = *dynamite_seen.entry(entity_num).or_insert(cg_time_ms);
        out.push(dynamite_light(
            entity_num,
            origin,
            effect1_time,
            seen,
            cg_time_ms,
        ));
    }
}

/// Returns `true` when `light` has finite coordinates, colour, radius and positive intensity.
fn is_valid_frame_light(light: &FrameLight) -> bool {
    light.origin.is_finite()
        && light.intensity.is_finite()
        && light.intensity > 0.0
        && light.radius.is_finite()
        && light.color.iter().all(|c| c.is_finite())
}

/// Distance-attenuated brightness score for selecting the top [`MAX_SCRIPTED_DLIGHTS`] (#366).
fn scripted_light_priority(light: &FrameLight, viewer_et: glam::Vec3) -> f32 {
    let dist_sq = light.origin.distance_squared(viewer_et);
    let range_sq = (light.radius * light.radius).max(1.0);
    light.intensity / (1.0 + dist_sq / range_sq)
}

/// Pooled point lights for this frame's [`FrameLight`]s, capped at [`MAX_SCRIPTED_DLIGHTS`]
/// keeping the closest/brightest lights to `viewer_et` (#366). `seen` is scratch space.
fn sync_scripted_dlights(
    commands: &mut Commands,
    frame_lights: &[FrameLight],
    viewer_et: glam::Vec3,
    pool: &mut HashMap<i32, Entity>,
    lights: &mut ScriptedDlightQuery<'_, '_>,
    seen: &mut HashSet<i32>,
) {
    seen.clear();
    let viewer_et = if viewer_et.is_finite() {
        viewer_et
    } else {
        glam::Vec3::ZERO
    };
    let mut selected_indices: Vec<usize> = Vec::new();
    let use_selection = frame_lights.len() > MAX_SCRIPTED_DLIGHTS;
    if use_selection {
        selected_indices.extend(
            frame_lights
                .iter()
                .enumerate()
                .filter(|(_, l)| is_valid_frame_light(l))
                .map(|(i, _)| i),
        );
        if selected_indices.len() > MAX_SCRIPTED_DLIGHTS {
            selected_indices.select_nth_unstable_by(MAX_SCRIPTED_DLIGHTS, |&a, &b| {
                let sa = scripted_light_priority(&frame_lights[a], viewer_et);
                let sb = scripted_light_priority(&frame_lights[b], viewer_et);
                sb.total_cmp(&sa)
            });
            selected_indices.truncate(MAX_SCRIPTED_DLIGHTS);
        }
    }
    let iter_len = if use_selection {
        selected_indices.len()
    } else {
        frame_lights.len()
    };
    for pos in 0..iter_len {
        let light = if use_selection {
            &frame_lights[selected_indices[pos]]
        } else {
            &frame_lights[pos]
        };
        if !use_selection && !is_valid_frame_light(light) {
            continue;
        }
        let FrameLight {
            key: entity_num,
            origin,
            color,
            intensity,
            radius,
        } = light;
        seen.insert(*entity_num);
        let transform = Transform::from_translation(et_to_bevy_pos(*origin));
        let light = PointLight {
            color: Color::linear_rgb(color[0], color[1], color[2]),
            intensity: intensity * SCRIPTED_DLIGHT_LUMENS,
            range: radius.max(1.0),
            shadow_maps_enabled: false,
            ..default()
        };
        if let Some(&entity) = pool.get(entity_num)
            && let Ok((mut t, mut l)) = lights.get_mut(entity)
        {
            t.set_if_neq(transform);
            if l.color != light.color
                || (l.intensity - light.intensity).abs() > 1.0
                || (l.range - light.range).abs() > 0.5
            {
                *l = light;
            }
            continue;
        }
        let entity = commands
            .spawn((
                ScriptedDlight {
                    entity_num: *entity_num,
                },
                light,
                transform,
                Visibility::Inherited,
            ))
            .id();
        pool.insert(*entity_num, entity);
    }
    pool.retain(|num, entity| {
        let keep = seen.contains(num);
        if !keep {
            commands.entity(*entity).despawn();
        }
        keep
    });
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
    mut commands: Commands,
    mut fade_overlay: ScreenFadeQuery<'_, '_>,
    mut zoom: ResMut<ZoomOverlayState>,
    mut live_camera: Local<bool>,
) {
    // `CG_DrawFlashFade`: cleared whenever no cgame runs (disconnect, map change).
    let fade_alpha = if frame.active {
        frame_screen_fade(&frame.output.render)
    } else {
        0.0
    };
    sync_screen_fade(&mut commands, &mut fade_overlay, fade_alpha);

    if !frame.active {
        if *zoom != ZoomOverlayState::default() {
            *zoom = ZoomOverlayState::default();
        }
        if *live_camera {
            for (_, mut projection, controller) in &mut cameras {
                if let Some(mut controller) = controller
                    && !controller.enabled
                {
                    controller.enabled = true;
                }
                if let Projection::Perspective(perspective) = &*projection
                    && (perspective.near - DEFAULT_CAMERA_NEAR).abs() > 1e-6
                    && let Projection::Perspective(perspective) = &mut *projection
                {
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
    // `FirstPersonViewModel` visibility (third person, scopes, death, limbo, `cg_drawGun`...)
    // is owned solely by `render::viewmodel::sync_viewmodel_system`: toggling it here as well
    // flip-flopped it every frame the viewmodel is hidden (#218).
    if let Some((.., state)) = camera
        && *zoom != state
    {
        *zoom = state;
    }
    for (mut transform, mut projection, controller) in &mut cameras {
        if let Some(mut controller) = controller
            && controller.enabled
        {
            controller.enabled = false;
        }
        let Some((origin, angles, fov_x, fov_y, _)) = camera else {
            continue;
        };
        let next_pos = et_to_bevy_pos(origin);
        let next_rot = et_angles_to_bevy_quat(angles);
        if transform.translation != next_pos || transform.rotation != next_rot {
            transform.translation = next_pos;
            transform.rotation = next_rot;
        }
        if let Projection::Perspective(perspective) = &*projection {
            let target_fov = projection_fov_y_rad(fov_x, fov_y, perspective.aspect_ratio);
            // The depth-compressed viewmodel (`render::viewmodel`) sits this close to the eye.
            let target_near = crate::render::viewmodel::LIVE_CAMERA_NEAR;
            if ((perspective.fov - target_fov).abs() > 1e-6
                || (perspective.near - target_near).abs() > 1e-6)
                && let Projection::Perspective(perspective) = &mut *projection
            {
                perspective.fov = target_fov;
                perspective.near = target_near;
            }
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

/// Reusable per-frame scratch buffers for [`sync_dynamic_motion_vectors_system`] (`#375`).
#[derive(Default)]
pub struct DynamicMotionHistoryState {
    last_teleport_bits: HashMap<i32, i32>,
    active_nums: HashSet<i32>,
    teleported_nums: HashSet<i32>,
}

/// Sanitizes or snaps a single mesh entity's [`PreviousGlobalTransform`] to its current finite
/// [`GlobalTransform`] when newly spawned, teleported (`EF_TELEPORT_BIT`), jumped further than
/// [`TELEPORT_RESET_DISTANCE_UNITS`], or carrying a non-finite previous transform (`#375`).
fn sanitize_or_snap_previous_transform(
    entity: Entity,
    gt: &GlobalTransform,
    prev_gt: Option<Mut<'_, PreviousGlobalTransform>>,
    force_snap: bool,
    commands: &mut Commands,
) {
    let cur_affine = gt.affine();
    if !affine_is_finite(&cur_affine) {
        if let Some(mut prev) = prev_gt
            && !affine_is_finite(&prev.0)
        {
            prev.0 = Affine3A::IDENTITY;
        }
        return;
    }
    match prev_gt {
        None => {
            commands
                .entity(entity)
                .try_insert(PreviousGlobalTransform(cur_affine));
        }
        Some(mut prev) => {
            let prev_finite = affine_is_finite(&prev.0);
            let jumped = if prev_finite {
                let delta_sq = Vec3::from(cur_affine.translation)
                    .distance_squared(Vec3::from(prev.0.translation));
                !delta_sq.is_finite()
                    || delta_sq > TELEPORT_RESET_DISTANCE_UNITS * TELEPORT_RESET_DISTANCE_UNITS
            } else {
                true
            };
            if (force_snap || !prev_finite || jumped) && prev.0 != cur_affine {
                prev.0 = cur_affine;
            }
        }
    }
}

/// `PostUpdate` (after `TransformSystems::Propagate` and `sync_camera_motion_history_system`):
/// maintains per-object [`PreviousGlobalTransform`] cut resets for dynamic world entities
/// (`LiveEntity` hierarchies, `InlineBrushModel` / `LiveBrushInstance` movers) and keeps
/// `FirstPersonViewModel` child meshes camera-coherent so iron sights and scopes never smear
/// (`#375`).
///
/// Bevy 0.20's `PrepassPlugin` copies last frame's `GlobalTransform` into
/// `PreviousGlobalTransform` during `PreUpdate`, so running after `TransformSystems::Propagate`
/// sees both the previous-frame transform and the freshly propagated current-frame transform
/// before `ExtractSchedule` uploads them to the render world.
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
pub fn sync_dynamic_motion_vectors_system(
    mut commands: Commands,
    config: Res<VisualLabConfig>,
    settings: Res<RenderSettings>,
    loaded_map: Res<LoadedMapAssets>,
    cached_eff: Option<Res<CachedEffectiveVisualLab>>,
    (live_frame, session): (Option<Res<LiveFrame>>, Option<Res<ClientGameSession>>),
    live_roots: Query<(Entity, &LiveEntity, Ref<LiveEntity>)>,
    brush_roots: Query<
        (Entity, Option<&LiveBrushInstance>, Ref<Visibility>),
        (
            Or<(With<InlineBrushModel>, With<LiveBrushInstance>)>,
            Without<LiveEntity>,
        ),
    >,
    viewmodel_roots: Query<Entity, With<FirstPersonViewModel>>,
    cameras: Query<
        (&GlobalTransform, Option<&PreviousViewData>),
        (
            With<Camera3d>,
            Without<SkyPortalCamera>,
            Without<crate::render::multiview::MultiviewCamera>,
        ),
    >,
    children_q: Query<&Children>,
    mut meshes: Query<(
        &GlobalTransform,
        Option<&mut PreviousGlobalTransform>,
        Has<Mesh3d>,
    )>,
    mut state: Local<DynamicMotionHistoryState>,
) {
    let state = &mut *state;
    let eff =
        CachedEffectiveVisualLab::resolve(cached_eff.as_deref(), &config, &settings, &loaded_map);
    if !motion_vectors_needed(&eff) {
        if !state.last_teleport_bits.is_empty() {
            state.last_teleport_bits.clear();
            state.active_nums.clear();
            state.teleported_nums.clear();
        }
        return;
    }

    // Track `EF_TELEPORT_BIT` flips (and first appearance) across interpolated live entities.
    state.teleported_nums.clear();
    let live_active = live_frame.as_deref().is_some_and(|f| f.active);
    if live_active && let Some(session) = session.as_deref() {
        state.active_nums.clear();
        for ent in session.cgame.interpolated_entities() {
            let bit = ent.e_flags & EF_TELEPORT_BIT;
            state.active_nums.insert(ent.number);
            match state.last_teleport_bits.insert(ent.number, bit) {
                Some(prev_bit) if prev_bit != bit => {
                    state.teleported_nums.insert(ent.number);
                }
                None => {
                    state.teleported_nums.insert(ent.number);
                }
                _ => {}
            }
        }
        state
            .last_teleport_bits
            .retain(|num, _| state.active_nums.contains(num));
    } else if !state.last_teleport_bits.is_empty() {
        state.last_teleport_bits.clear();
    }

    // 1. Dynamic `LiveEntity` hierarchies (characters, projectiles, items, props, vehicles).
    for (root, live, live_ref) in &live_roots {
        let force_snap = live_ref.is_added() || state.teleported_nums.contains(&live.entity_num);
        if let Ok((gt, prev_gt, has_mesh)) = meshes.get_mut(root)
            && has_mesh
        {
            sanitize_or_snap_previous_transform(root, gt, prev_gt, force_snap, &mut commands);
        }
        for desc in children_q.iter_descendants(root) {
            if let Ok((gt, prev_gt, has_mesh)) = meshes.get_mut(desc)
                && has_mesh
            {
                sanitize_or_snap_previous_transform(desc, gt, prev_gt, force_snap, &mut commands);
            }
        }
    }

    // 2. Inline BSP brush movers (`ET_MOVER`, doors, elevators, tanks, constructibles).
    for (root, brush_inst, vis) in &brush_roots {
        let unhidden_or_new = vis.is_changed() && *vis != Visibility::Hidden;
        let teleported =
            brush_inst.is_some_and(|inst| state.teleported_nums.contains(&inst.entity_num));
        let force_snap = unhidden_or_new || teleported;
        if let Ok((gt, prev_gt, has_mesh)) = meshes.get_mut(root)
            && has_mesh
        {
            sanitize_or_snap_previous_transform(root, gt, prev_gt, force_snap, &mut commands);
        }
        for desc in children_q.iter_descendants(root) {
            if let Ok((gt, prev_gt, has_mesh)) = meshes.get_mut(desc)
                && has_mesh
            {
                sanitize_or_snap_previous_transform(desc, gt, prev_gt, force_snap, &mut commands);
            }
        }
    }

    // 3. `FirstPersonViewModel` child meshes: map current mesh world pose back through the
    // camera's `cam_prev * cam_cur^-1` so viewmodel screen-space velocity stays zero across
    // smooth turns, weapon switches, and hard cuts (when `PreviousViewData` was snapped).
    let vm_prev_from_cur: Option<Affine3A> =
        cameras.iter().next().and_then(|(cam_gt, prev_view)| {
            let cam_cur = cam_gt.affine();
            if !affine_is_finite(&cam_cur) {
                return None;
            }
            let prev_view = prev_view?;
            if !prev_view.view_from_world.is_finite() {
                return None;
            }
            let cam_prev_mat = prev_view.view_from_world.inverse();
            if !cam_prev_mat.is_finite() {
                return None;
            }
            let delta = Affine3A::from_mat4(cam_prev_mat) * cam_cur.inverse();
            affine_is_finite(&delta).then_some(delta)
        });
    let mut update_viewmodel_mesh = |ent: Entity| {
        if let Ok((gt, prev_gt, has_mesh)) = meshes.get_mut(ent)
            && has_mesh
        {
            let cur_affine = gt.affine();
            if !affine_is_finite(&cur_affine) {
                if let Some(mut prev) = prev_gt
                    && !affine_is_finite(&prev.0)
                {
                    prev.0 = Affine3A::IDENTITY;
                }
            } else {
                let target_prev = vm_prev_from_cur
                    .map(|delta| delta * cur_affine)
                    .filter(affine_is_finite)
                    .unwrap_or(cur_affine);
                match prev_gt {
                    Some(mut prev) => {
                        if prev.0 != target_prev {
                            prev.0 = target_prev;
                        }
                    }
                    None => {
                        commands
                            .entity(ent)
                            .try_insert(PreviousGlobalTransform(target_prev));
                    }
                }
            }
        }
    };
    for root in &viewmodel_roots {
        update_viewmodel_mesh(root);
        for desc in children_q.iter_descendants(root) {
            update_viewmodel_mesh(desc);
        }
    }
}

/// Unpack an entity's local ET Z-up bounding box `(mins, maxs)` from `entityState_t::solid`
/// (`SOLID_BMODEL` looks up the inline BSP model bounds; positive `solid` unpacks the standard
/// Quake 3 / W:ET 24-bit bbox encoding).
#[must_use]
pub fn unpack_entity_bbox(state: &EntityState, bsp: Option<&BspMap>) -> (glam::Vec3, glam::Vec3) {
    if state.solid == SOLID_BMODEL
        && let Some(bsp) = bsp
        && let Ok(idx) = usize::try_from(state.modelindex)
        && let Some(model) = bsp.models.get(idx)
    {
        return (model.mins, model.maxs);
    }
    if state.solid > 0 && state.solid != SOLID_BMODEL {
        let s = state.solid as u32;
        let x = (s & 255) as f32;
        let zd = ((s >> 8) & 255) as f32;
        let zu = ((s >> 16) & 255) as f32 - 32.0;
        if x > 0.0 {
            return (glam::Vec3::new(-x, -x, -zd), glam::Vec3::new(x, x, zu));
        }
    }
    if state.e_type == ET_PLAYER || state.e_type == ET_CORPSE {
        return (
            glam::Vec3::new(-18.0, -18.0, -24.0),
            glam::Vec3::new(18.0, 18.0, 48.0),
        );
    }
    (glam::Vec3::splat(-8.0), glam::Vec3::splat(8.0))
}

fn bbox_color_for_type(e_type: i32, selected: bool) -> Color {
    if selected {
        return Color::srgb(1.0, 0.15, 0.95);
    }
    match entity_visual_kind(e_type) {
        EntityVisualKind::Character => Color::srgb(0.95, 0.78, 0.25),
        EntityVisualKind::Missile => Color::srgb(0.95, 0.25, 0.20),
        EntityVisualKind::Item => Color::srgb(0.25, 0.92, 0.35),
        EntityVisualKind::Model | EntityVisualKind::Constructible => Color::srgb(0.25, 0.85, 0.95),
        EntityVisualKind::Cabinet(_) => Color::srgb(0.45, 0.95, 0.65),
        _ => Color::srgb(0.85, 0.85, 0.85),
    }
}

/// Draws wireframe bounding boxes for live entities when `r_showbboxes 1` is active (#124).
/// Spotted / friendly landmines show W:ET's team marker flags instead of debug outlines.
#[allow(clippy::too_many_arguments)]
pub fn draw_entity_bboxes_system(
    mut gizmos: Gizmos,
    cvars: Option<Res<CvarStore>>,
    devtools: Option<Res<DevToolsState>>,
    frame: Option<Res<LiveFrame>>,
    session: Option<Res<ClientGameSession>>,
    loaded_map: Option<Res<LoadedMapAssets>>,
    live_entities: Query<(&LiveEntity, &GlobalTransform)>,
    mut cached_cvar: Local<(Option<u64>, Option<bool>)>,
) {
    let cvar_show = cvars.as_ref().and_then(|c| {
        let cvar_gen = c.0.generation();
        if cached_cvar.0 != Some(cvar_gen) {
            cached_cvar.0 = Some(cvar_gen);
            cached_cvar.1 = c.0.get_bool("r_showbboxes");
        }
        cached_cvar.1
    });
    let show_bboxes = cvar_show
        .or_else(|| devtools.as_ref().map(|d| d.show_bboxes))
        .unwrap_or(false);
    if !show_bboxes {
        return;
    }

    let selected = devtools.as_ref().and_then(|d| d.selected_entity_num);
    let bsp = loaded_map.as_ref().and_then(|m| m.bsp.as_deref());

    if let (Some(frame), Some(session)) = (frame, session)
        && frame.active
    {
        let mut drawn = HashSet::new();
        for ent in session.cgame.interpolated_entities() {
            let (mins, maxs) = unpack_entity_bbox(&ent.state, bsp);
            let center_et = ent.origin + (mins + maxs) * 0.5;
            let size_et = (maxs - mins).abs().max(glam::Vec3::splat(2.0));
            let center_bevy = et_to_bevy_pos(center_et);
            let size_bevy = Vec3::new(size_et.x, size_et.z, size_et.y);
            let color = bbox_color_for_type(ent.state.e_type, selected == Some(ent.number));
            gizmos.cube(
                Transform::from_translation(center_bevy).with_scale(size_bevy),
                color,
            );
            drawn.insert(ent.number);
        }
        // Also cover any live entities present in EntitySync without an interpolated entry.
        for (live, tf) in &live_entities {
            if drawn.contains(&live.entity_num) {
                continue;
            }
            let color = if selected == Some(live.entity_num) {
                Color::srgb(1.0, 0.15, 0.95)
            } else {
                Color::srgb(0.85, 0.85, 0.85)
            };
            gizmos.cube(
                Transform::from_translation(tf.translation()).with_scale(Vec3::splat(24.0)),
                color,
            );
        }
    } else {
        for (live, tf) in &live_entities {
            let color = if selected == Some(live.entity_num) {
                Color::srgb(1.0, 0.15, 0.95)
            } else {
                Color::srgb(0.85, 0.85, 0.85)
            };
            gizmos.cube(
                Transform::from_translation(tf.translation()).with_scale(Vec3::splat(24.0)),
                color,
            );
        }
    }
}

/// Build the sorted [`InspectedEntity`] list for Dev Tools' Entity Inspector from the current
/// [`LiveFrame`] and [`ClientGameSession`] (#124).
#[must_use]
pub fn build_inspected_entities(
    frame: &LiveFrame,
    session: &ClientGameSession,
) -> Vec<InspectedEntity> {
    if !frame.active {
        return Vec::new();
    }
    let interpolated: HashMap<i32, &InterpolatedEntity> = session
        .cgame
        .interpolated_entities()
        .iter()
        .map(|e| (e.number, e))
        .collect();

    let mut by_num: HashMap<i32, InspectedEntity> = HashMap::new();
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

        let ent = interpolated.get(entity_num).copied();
        let model_info = if let Some(idx) = inline_model {
            format!("*{idx}")
        } else if let Some(path) = model_path.as_deref().filter(|s| !s.is_empty()) {
            path.to_owned()
        } else if let Some(e) = ent
            && e.state.modelindex > 0
        {
            session
                .cgame
                .state
                .model_path(e.state.modelindex as usize)
                .map(str::to_owned)
                .unwrap_or_else(|| format!("model#{}", e.state.modelindex))
        } else {
            "(none)".to_owned()
        };

        let detail = if let Some(player) = session.cgame.state.players.get(entity_num) {
            format!(
                "{} | {:?} {:?} r{} | wp={:?} ef=0x{:x}",
                player.clean_name,
                player.team,
                player.class,
                player.rank,
                weapon.unwrap_or(player.weapon),
                ent.map_or(0, |e| e.e_flags),
            )
        } else if let Some(e) = ent {
            format!(
                "ef=0x{:x} solid={} frame={} wp={}",
                e.e_flags, e.state.solid, e.state.frame, e.weapon
            )
        } else {
            format!("wp={:?}", weapon)
        };

        by_num.insert(
            *entity_num,
            InspectedEntity {
                entity_num: *entity_num,
                entity_type: entity_type_name(*e_type).to_owned(),
                origin: [origin.x, origin.y, origin.z],
                angles: [angles_deg.x, angles_deg.y, angles_deg.z],
                model_info,
                detail,
            },
        );
    }

    let mut out: Vec<InspectedEntity> = by_num.into_values().collect();
    out.sort_by_key(|e| e.entity_num);
    out
}

/// Populates [`DevToolsState::inspected_entities`] from [`LiveFrame`] while the Dev Tools window
/// is open (#124).
pub fn populate_devtools_inspector_system(
    overlays: Option<Res<UiOverlays>>,
    frame: Option<Res<LiveFrame>>,
    session: Option<Res<ClientGameSession>>,
    devtools: Option<ResMut<DevToolsState>>,
) {
    let Some(mut devtools) = devtools else {
        return;
    };
    let open = overlays.as_ref().is_some_and(|o| o.show_dev_tools);
    if !open {
        if !devtools.inspected_entities.is_empty() {
            devtools.inspected_entities.clear();
        }
        return;
    }
    if let (Some(frame), Some(session)) = (frame, session) {
        devtools.inspected_entities = build_inspected_entities(&frame, &session);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn brush_poses_drive_placed_parts_once_and_spawn_extra_instances() {
        let pose = |x: f32| Transform::from_xyz(x, 0.0, 0.0);
        // `*3` is BSP-placed; entities 40 and 12 share it, entity 7 draws unplaced `*9`.
        let mut poses = vec![
            (3, 40, pose(40.0)),
            (9, 7, pose(7.0)),
            (3, 12, pose(12.0)),
            (3, 12, pose(12.0)),
        ];
        let placed: HashSet<usize> = [3].into();
        let mut placed_poses = HashMap::new();
        let extra = assign_brush_poses(&mut poses, &placed, &mut placed_poses);
        // The lowest entity number keeps the pre-spawned parts.
        assert_eq!(placed_poses.get(&3), Some(&pose(12.0)));
        let mut extra_keys: Vec<(usize, i32)> =
            poses[..extra].iter().map(|(m, e, _)| (*m, *e)).collect();
        extra_keys.sort_unstable();
        assert_eq!(extra_keys, vec![(3, 40), (9, 7)]);
    }

    #[test]
    fn live_brush_instances_spawn_per_entity_and_despawn_when_gone() {
        use crate::render::SubmodelMeshPart;
        let mut app = App::new();
        app.init_resource::<Assets<Mesh>>();
        let mut loaded = LoadedMapAssets::default();
        loaded.inline_models.insert(
            5,
            vec![SubmodelMeshPart {
                mesh: Handle::default(),
                material: Handle::default(),
                lightmap: None,
                lightmap_uv_rect: Rect::new(0.0, 0.0, 1.0, 1.0),
                deform: None,
                deform_aabb: None,
                casts_shadows: true,
                shadow_only_material: None,
                is_liquid_submodel: false,
                light_beams: Vec::new(),
            }],
        );
        app.insert_resource(loaded);

        #[derive(Resource, Default)]
        struct Extra(Vec<(usize, i32, Transform)>);
        #[derive(Resource, Default)]
        struct WorldRes(LiveWorld);
        fn run(
            mut commands: Commands,
            mut meshes: ResMut<Assets<Mesh>>,
            loaded: Res<LoadedMapAssets>,
            extra: Res<Extra>,
            mut world: ResMut<WorldRes>,
            mut q: LiveBrushInstanceQuery<'_, '_>,
        ) {
            sync_live_brush_instances(
                &mut commands,
                &mut meshes,
                Some(&loaded),
                &mut world.0,
                &extra.0,
                &mut q,
            );
        }
        app.init_resource::<WorldRes>()
            .insert_resource(Extra(vec![
                (5, 20, Transform::from_xyz(1.0, 0.0, 0.0)),
                (5, 21, Transform::from_xyz(2.0, 0.0, 0.0)),
            ]))
            .add_systems(Update, run);
        app.update();
        let count = |app: &mut App| {
            app.world_mut()
                .query::<&LiveBrushInstance>()
                .iter(app.world())
                .count()
        };
        assert_eq!(count(&mut app), 2, "one instance per entity sharing *5");

        app.world_mut().resource_mut::<Extra>().0 =
            vec![(5, 21, Transform::from_xyz(3.0, 0.0, 0.0))];
        app.update();
        app.update();
        assert_eq!(count(&mut app), 1);
        let moved = app
            .world_mut()
            .query::<(&LiveBrushInstance, &Transform)>()
            .iter(app.world())
            .map(|(b, t)| (b.entity_num, t.translation.x))
            .collect::<Vec<_>>();
        assert_eq!(moved, vec![(21, 3.0)]);
    }

    #[test]
    fn model_rotation_keeps_et_forward_on_the_view_direction() {
        let forward_et = glam::Vec3::new(0.0, 1.0, 0.0); // yaw 90 faces +Y (north)
        let q = model_rotation(glam::Vec3::new(0.0, 90.0, 0.0));
        let model_forward = q * Vec3::X;
        let expected = et_to_bevy_pos(forward_et);
        assert!((model_forward - expected).length() < 1e-5);
    }

    #[test]
    fn server_models_accept_md3_mdc_and_mds() {
        assert!(is_vertex_model_path("models/mapobjects/tree.MD3"));
        assert!(is_vertex_model_path("models/mapobjects/flag.mdc"));
        assert!(!is_vertex_model_path("models/players/body.mds"));
        assert!(is_mds_model_path("models/players/body.mds"));
        assert!(is_renderable_model_path("models/players/body.mds"));
        assert!(is_renderable_model_path("models/mapobjects/tree.MD3"));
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
        assert_eq!(entity_visual_kind(ET_BEAM), K::Beam);
        assert_eq!(entity_visual_kind(ET_BEAM_2), K::Beam);
        assert_eq!(
            entity_visual_kind(ET_FLAMETHROWER_CHUNK),
            K::FlamethrowerChunk
        );
        assert_eq!(entity_visual_kind(ET_EF_SPOTLIGHT), K::Spotlight);
        assert_eq!(entity_visual_kind(ET_SMOKER), K::Smoke);
        assert_eq!(entity_visual_kind(ET_FIRE_COLUMN_SMOKE), K::Smoke);
        assert_eq!(entity_visual_kind(ET_CORONA), K::Corona);
        // ET_SPEAKER, triggers, invisible remain Hidden.
        for hidden in [7, 9, 10, 46] {
            assert_eq!(entity_visual_kind(hidden), K::Hidden, "e_type {hidden}");
        }
    }

    #[test]
    fn characters_follow_team_class_disguise_and_corpse_state() {
        assert_eq!(
            player_character(CgTeam::Axis, 1, 0),
            Some("characters/temperate/axis/medic.char")
        );
        assert_eq!(player_character(CgTeam::Spectator, 0, 0), None);
        // Allied covert ops disguised as an Axis engineer.
        let disguise = (1 << PW_OPS_DISGUISED) | (2 << PW_OPS_CLASS_1);
        assert_eq!(
            player_character(CgTeam::Allies, 4, disguise),
            Some("characters/temperate/axis/engineer.char")
        );
        assert_eq!(
            corpse_character(1, 3),
            Some("characters/temperate/axis/fieldops.char")
        );
        assert_eq!(
            corpse_character(6, 0),
            Some("characters/temperate/allied/soldier.char")
        );
    }

    #[test]
    fn static_character_files_match_the_models_crate_table() {
        // #218: the allocation-free table must agree with `etgold_models::character_file`.
        for axis in [false, true] {
            for class in 0..8 {
                assert_eq!(
                    character_file(axis, class),
                    etgold_models::character_file(axis, class).as_deref(),
                    "axis {axis} class {class}"
                );
            }
        }
    }

    #[test]
    fn landmines_follow_cg_missile_marker_flag_and_trap_awareness_rules() {
        use LandmineLook as L;
        let allies = |battle_sense| LandmineViewer {
            team: CgTeam::Allies as i32,
            battle_sense,
            ..LandmineViewer::default()
        };
        let (axis, allied) = (CgTeam::Axis as i32, CgTeam::Allies as i32);
        // Unarmed (being planted) mines are plain models for everyone.
        assert_eq!(
            landmine_look(0, axis, false, false, 9e3, &allies(0)),
            L::Mine
        );
        // Triggered (stepped-on) mines are always visible as plain models so they can be defused.
        assert_eq!(
            landmine_look(2, axis, false, false, 10.0, &allies(0)),
            L::Mine
        );
        // Armed friendly mines show the team marker flag instead of the buried mine.
        assert_eq!(
            landmine_look(1, allied, false, false, 9e3, &allies(0)),
            L::Flag
        );
        // Armed enemy mines: hidden, spotted -> flag, the planter's own -> construction ghost.
        assert_eq!(
            landmine_look(1, axis, false, false, 10.0, &allies(0)),
            L::Hidden
        );
        assert_eq!(
            landmine_look(1, axis, true, false, 9e3, &allies(0)),
            L::Flag
        );
        assert_eq!(
            landmine_look(1, axis, false, true, 9e3, &allies(0)),
            L::Ghost
        );
        // Battle Sense 4 trap awareness: a ghost within 256 units only.
        assert_eq!(
            landmine_look(1, axis, false, false, 200.0, &allies(4)),
            L::Ghost
        );
        assert_eq!(
            landmine_look(1, axis, false, false, 300.0, &allies(4)),
            L::Hidden
        );
        assert_eq!(
            landmine_look(1, axis, false, false, 100.0, &allies(3)),
            L::Hidden
        );
        // Vanilla spectators see what the followed player's team sees (free-floating: spotted
        // mines of both teams); ET:Legacy hides mines from non-shoutcaster spectators.
        let free_spec = LandmineViewer {
            team: CgTeam::Spectator as i32,
            ..LandmineViewer::default()
        };
        assert_eq!(
            landmine_look(1, axis, true, false, 9e3, &free_spec),
            L::Flag
        );
        assert_eq!(
            landmine_look(1, axis, false, false, 9e3, &free_spec),
            L::Hidden
        );
        let legacy_spec = LandmineViewer {
            spectator_hidden: true,
            ..free_spec
        };
        assert_eq!(
            landmine_look(1, axis, true, false, 9e3, &legacy_spec),
            L::Hidden
        );
        let caster = LandmineViewer {
            shoutcaster: true,
            ..legacy_spec
        };
        assert_eq!(landmine_look(1, axis, false, false, 9e3, &caster), L::Mine);
        assert_eq!(landmine_look(1, axis, true, false, 9e3, &caster), L::Flag);
        // `modModels[1]` is the Axis marker, `[0]` the Allied one.
        assert_eq!(mine_flag_slot(axis), 1);
        assert_eq!(mine_flag_slot(allied), 0);
        assert!((BATTLE_SENSE_MINE_REVEAL_DIST - 256.0).abs() < f32::EPSILON);
    }

    #[test]
    fn constructibles_draw_the_next_stage_as_a_blueprint_only_while_building() {
        let mut s = EntityState {
            modelindex: 3,
            modelindex2: 4,
            ..EntityState::default()
        };
        assert_eq!(
            constructible_stages(&s),
            [Some((3, false)), Some((4, false))]
        );
        s.powerups = STATE_UNDERCONSTRUCTION;
        assert_eq!(
            constructible_stages(&s),
            [Some((3, false)), Some((4, true))]
        );
        // An unbuilt crate (`modelindex 0`) only shows the blueprint, never an opaque copy.
        s.modelindex = 0;
        assert_eq!(constructible_stages(&s), [None, Some((4, true))]);
    }

    #[test]
    fn airstrike_planes_draw_their_pre_roll_and_fade_in() {
        assert!(!airstrike_plane_drawn(-2));
        assert!(airstrike_plane_drawn(-1));
        assert!(airstrike_plane_drawn(0));
        assert_eq!(airstrike_fade_in_alpha(0), 0.0);
        assert_eq!(airstrike_fade_in_alpha(-50), 0.0);
        let mid = airstrike_fade_in_alpha(AIRSTRIKE_FADE_IN_MS / 2);
        assert!((mid - 0.5).abs() < 1e-6);
        assert_eq!(airstrike_fade_in_alpha(AIRSTRIKE_FADE_IN_MS), 1.0);
        assert_eq!(airstrike_fade_in_alpha(i32::MAX), 1.0);
    }

    #[test]
    fn freed_airstrike_planes_climb_away_and_fade_out() {
        let flight = AirstrikeFlight {
            first_seen_ms: 0,
            last_ms: 6000,
            origin: glam::Vec3::new(100.0, 200.0, 1500.0),
            velocity: glam::Vec3::new(1500.0, 0.0, 0.0),
            angles: glam::Vec3::new(0.0, 0.0, 0.0),
            scale: Vec3::ONE,
            anim: FrameAnim::Fixed(0),
        };
        // Continuous hand-off: same pose and full size at t = 0.
        let (o, a, k) = airstrike_flyout_pose(&flight, 0.0).unwrap();
        assert_eq!(o, flight.origin);
        assert_eq!(a, glam::Vec3::ZERO);
        assert_eq!(k, 1.0);
        // Keeps its heading at no less than its run speed, climbing nose up.
        let mut prev = flight.origin;
        for i in 1..=13 {
            let (o, a, _) = airstrike_flyout_pose(&flight, i as f32).unwrap();
            assert!(o.x - prev.x >= 1500.0 - 1e-2 && o.y == flight.origin.y);
            assert!(o.z > prev.z && a.x < 0.0);
            prev = o;
        }
        let (_, _, k) = airstrike_flyout_pose(&flight, AIRSTRIKE_FLYOUT_FADE_SECS).unwrap();
        assert_eq!(k, 1.0);
        let (_, _, k) = airstrike_flyout_pose(&flight, AIRSTRIKE_FLYOUT_SECS - 0.01).unwrap();
        assert!(k < 0.01);
        assert!(airstrike_flyout_pose(&flight, AIRSTRIKE_FLYOUT_SECS).is_none());
        assert!(airstrike_flyout_pose(&flight, f32::NAN).is_none());
        let parked = AirstrikeFlight {
            velocity: glam::Vec3::ZERO,
            ..flight
        };
        assert!(airstrike_flyout_pose(&parked, 1.0).is_none());
    }

    #[test]
    fn airstrike_planes_render_on_legacy_with_worldspawn_overrides() {
        assert_eq!(
            entity_visual_kind(ET_AIRSTRIKE_PLANE),
            EntityVisualKind::AirstrikePlane
        );
        assert_eq!(entity_type_name(ET_AIRSTRIKE_PLANE), "ET_AIRSTRIKE_PLANE");
        assert_eq!(entity_type_name(62), "ET_EVENT");
        let (axis, scale) = airstrike_plane(None, true);
        assert_eq!(axis, "models/mapobjects/etl_plane/junker88.md3");
        assert_eq!(scale, glam::Vec3::ZERO);
        assert_eq!(
            airstrike_plane(None, false).0,
            "models/mapobjects/etl_plane/b-25.md3"
        );
    }

    #[test]
    fn looping_models_follow_cg_mover_and_gamemodel_lerp_frames() {
        // `torsoAnim` loop: frames 10..14 at 100 ms, shown 1 frame ahead (`s->frame`).
        let s = EntityState {
            legs_anim: 10,
            torso_anim: 4,
            weapon: 100,
            frame: 1,
            ..EntityState::default()
        };
        let anim = FrameAnim::for_entity(ET_MOVER, &s);
        assert_eq!(
            anim,
            FrameAnim::Loop {
                first: 10,
                count: 4,
                frame_ms: 100,
                offset: 1,
                stop_at_end: false,
                hold_last: false,
                restart_token: 0,
            }
        );
        let mut lerp = ModelFrameLerp::default();
        assert_eq!(lerp.advance(anim, 1000), (11, 12, 1.0));
        let (old, frame, back) = lerp.advance(anim, 1050);
        assert_eq!((old, frame), (11, 12));
        assert!((back - 0.5).abs() < 1e-4);
        // The offset frame wraps back to `legsAnim` (`ent.frame -= torsoAnim`)...
        assert_eq!(lerp.advance(anim, 1200).1, 10);
        // ...and the loop itself restarts at `legsAnim`.
        assert_eq!(lerp.advance(anim, 1300).1, 11);
        // Without `torsoAnim` the networked frame is drawn as is (`CG_General`).
        let fixed = EntityState {
            frame: 7,
            ..EntityState::default()
        };
        assert_eq!(
            FrameAnim::for_entity(ET_GENERAL, &fixed),
            FrameAnim::Fixed(7)
        );
        assert_eq!(lerp.advance(FrameAnim::Fixed(7), 2000), (7, 7, 0.0));
        // `ET_GAMEMODEL` `clientNum` holds the last frame, `teamNum == 1` stops at the end.
        let hold = FrameAnim::for_entity(
            ET_GAMEMODEL,
            &EntityState {
                client_num: 1,
                frame: 0,
                ..s
            },
        );
        let mut lerp = ModelFrameLerp::default();
        lerp.advance(hold, 0);
        assert_eq!(
            lerp.advance(hold, 5000).1,
            13,
            "held on the last loop frame"
        );
    }

    /// A one-triangle, two-frame `.md3` whose vertices move `+64` on X in frame 1.
    fn two_frame_model() -> Md3Model {
        let frame = etgold_models::Md3Frame {
            mins: glam::Vec3::ZERO,
            maxs: glam::Vec3::ONE,
            local_origin: glam::Vec3::ZERO,
            radius: 1.0,
            name: String::new(),
        };
        let v = |x: i16| etgold_models::Md3Vertex {
            xyz: [x, 0, 0],
            normal_encoded: 0,
        };
        let frame0 = [v(0), v(64), v(128)];
        let frame1 = [v(64 * 64), v(64 * 65), v(64 * 66)];
        Md3Model {
            name: "test".to_owned(),
            flags: 0,
            num_tags: 0,
            frames: vec![frame.clone(), frame],
            tag_names: Vec::new(),
            tag_poses: Vec::new(),
            surfaces: vec![etgold_models::Md3Surface {
                name: "s".to_owned(),
                flags: 0,
                num_frames: 2,
                num_verts: 3,
                shaders: Vec::new(),
                triangles: vec![[0, 1, 2]],
                uvs: vec![[0.0, 0.0]; 3],
                vertices: frame0.into_iter().chain(frame1).collect(),
            }],
        }
    }

    #[test]
    fn animated_vertex_models_relerp_their_own_buffers_in_place() {
        use bevy::mesh::VertexAttributeValues;

        let model = Arc::new(two_frame_model());
        let mut meshes = Assets::<Mesh>::default();
        let eval = model.evaluate_surface(0, 0, 0, 0.0).unwrap();
        let mesh = meshes.add(evaluated_mesh_to_bevy_mesh(&eval));
        let mut inst = VertexModelInstance {
            model,
            surfaces: vec![(0, mesh.clone())],
            lerp: ModelFrameLerp::default(),
            last: None,
            positions: Vec::new(),
            normals: Vec::new(),
        };
        let first_x = |meshes: &Assets<Mesh>| match meshes
            .get(&mesh)
            .unwrap()
            .attribute(Mesh::ATTRIBUTE_POSITION)
        {
            Some(VertexAttributeValues::Float32x3(p)) => p[0][0],
            _ => panic!("positions"),
        };
        assert_eq!(
            inst.animate(FrameAnim::Fixed(1), 0, &mut meshes),
            (1, 1, 0.0)
        );
        assert!((first_x(&meshes) - 64.0).abs() < 1e-3);
        // Half way between frame 0 and 1 (`backlerp` 0.5).
        let anim = FrameAnim::Loop {
            first: 0,
            count: 2,
            frame_ms: 100,
            offset: 0,
            stop_at_end: false,
            hold_last: false,
            restart_token: 0,
        };
        inst.animate(anim, 1000, &mut meshes);
        let (old, frame, back) = inst.animate(anim, 1050, &mut meshes);
        assert_eq!((old, frame), (0, 1));
        assert!((back - 0.5).abs() < 1e-4);
        assert!(
            (first_x(&meshes) - 32.0).abs() < 1e-3,
            "{}",
            first_x(&meshes)
        );
    }

    #[test]
    fn dynamite_pulses_red_when_armed_and_fades_yellow_when_not() {
        let unarmed = dynamite_light(5, glam::Vec3::ZERO, 0, 1000, 1000);
        assert_eq!(unarmed.color, [1.0, 1.0, 0.0]);
        assert!((unarmed.intensity - 1.0).abs() < 1e-4);
        assert_eq!(
            unarmed.key, -6,
            "never collides with entity-number dlight keys"
        );
        assert!(dynamite_light(5, glam::Vec3::ZERO, 0, 1000, 20_000).intensity == 0.0);
        let armed = dynamite_light(5, glam::Vec3::ZERO, 10_000, 0, 25_000);
        assert_eq!(armed.color, [1.0, 0.0, 0.0]);
        assert!((0.0..=1.0).contains(&armed.intensity));
        assert!((armed.radius - 320.0).abs() < f32::EPSILON);
    }

    #[test]
    fn disguise_and_custom_character_helpers() {
        let mut ps_powerups = [0; 16];
        ps_powerups[PW_OPS_DISGUISED as usize] = 1;
        ps_powerups[PW_OPS_CLASS_1 as usize + 1] = 1;
        let bits = playerstate_powerup_bits(&ps_powerups);
        assert_eq!(bits, (1 << PW_OPS_DISGUISED) | (2 << PW_OPS_CLASS_1));
        // The local third-person body wears its own disguise (Allied as Axis engineer).
        assert_eq!(
            player_character(CgTeam::Allies, 4, bits),
            Some("characters/temperate/axis/engineer.char")
        );
        assert_eq!(uniform_team(CgTeam::Allies, bits), CgTeam::Axis as i32);
        assert_eq!(uniform_team(CgTeam::Axis, 0), CgTeam::Axis as i32);
        let info = r"\n\Bob\t\1\ch\3\c\2";
        assert_eq!(info_value(info, "ch"), Some("3"));
        assert_eq!(info_value(info, "c"), Some("2"));
        assert_eq!(info_value(info, "x"), None);
    }

    #[test]
    fn unpack_entity_bbox_decodes_packed_solid_and_player_defaults() {
        let mut st = EntityState {
            e_type: ET_MOVER,
            solid: 16 | (24 << 8) | ((48 + 32) << 16),
            ..Default::default()
        };
        let (mins, maxs) = unpack_entity_bbox(&st, None);
        assert_eq!(mins, glam::Vec3::new(-16.0, -16.0, -24.0));
        assert_eq!(maxs, glam::Vec3::new(16.0, 16.0, 48.0));

        st.e_type = ET_PLAYER;
        st.solid = 0;
        let (pmins, pmaxs) = unpack_entity_bbox(&st, None);
        assert_eq!(pmins, glam::Vec3::new(-18.0, -18.0, -24.0));
        assert_eq!(pmaxs, glam::Vec3::new(18.0, 18.0, 48.0));
    }

    #[test]
    fn build_inspected_entities_populates_live_entities_sorted_by_num() {
        let mut frame = LiveFrame {
            active: true,
            ..Default::default()
        };
        frame.output.render.push(CGameRenderEvent::EntitySync {
            entity_num: 42,
            origin: glam::Vec3::new(100.0, 200.0, 30.0),
            angles_deg: glam::Vec3::new(0.0, 90.0, 0.0),
            inline_model: Some(3),
            model_path: None,
            weapon: None,
            e_type: ET_MOVER,
        });
        frame.output.render.push(CGameRenderEvent::EntitySync {
            entity_num: 2,
            origin: glam::Vec3::new(10.0, 20.0, 30.0),
            angles_deg: glam::Vec3::ZERO,
            inline_model: None,
            model_path: Some("models/weapons2/mp40/mp40.md3".to_owned()),
            weapon: None,
            e_type: ET_PLAYER,
        });
        let session = ClientGameSession::default();
        let list = build_inspected_entities(&frame, &session);
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].entity_num, 2);
        assert_eq!(list[0].entity_type, "ET_PLAYER");
        assert_eq!(list[0].model_info, "models/weapons2/mp40/mp40.md3");
        assert_eq!(list[1].entity_num, 42);
        assert_eq!(list[1].entity_type, "ET_MOVER");
        assert_eq!(list[1].model_info, "*3");
    }

    #[test]
    fn tag_connected_entities_ride_their_parent_and_hide_without_one() {
        let sync = |entity_num: i32, origin: glam::Vec3, yaw: f32| CGameRenderEvent::EntitySync {
            entity_num,
            origin,
            angles_deg: glam::Vec3::new(0.0, yaw, 0.0),
            inline_model: None,
            model_path: None,
            weapon: None,
            e_type: ET_GENERAL,
        };
        let interp = |number: i32, e_flags: i32| InterpolatedEntity {
            number,
            e_type: ET_GENERAL,
            e_flags,
            origin: glam::Vec3::ZERO,
            angles: glam::Vec3::ZERO,
            velocity: glam::Vec3::ZERO,
            inline_model_index: None,
            model_index: 0,
            weapon: 0,
            client_num: 0,
            team_num: 0,
            teleported: false,
            state: EntityState {
                number,
                ..EntityState::default()
            },
        };
        // Tank 100 (yaw 90) carries turret 101, which carries barrel 102 (multi-level);
        // 103 rides a parent that left the snapshot, 104 a client, 105 / 106 each other.
        let render = vec![
            sync(100, glam::Vec3::new(500.0, 0.0, 0.0), 90.0),
            sync(101, glam::Vec3::ZERO, 10.0),
            sync(102, glam::Vec3::ZERO, 0.0),
            sync(103, glam::Vec3::new(7.0, 7.0, 7.0), 0.0),
            sync(104, glam::Vec3::ZERO, 0.0),
            sync(105, glam::Vec3::ZERO, 0.0),
            sync(106, glam::Vec3::ZERO, 0.0),
            sync(107, glam::Vec3::new(1.0, 2.0, 3.0), 0.0),
        ];
        let entities: Vec<_> = (100..=107)
            .map(|n| interp(n, if n == 100 { 0 } else { EF_TAGCONNECT }))
            .collect();
        let mut session = ClientGameSession::default();
        let state = &mut session.cgame.state;
        let connects = [
            (101, 100),
            (102, 101),
            (103, 900),
            (104, 3),
            (105, 106),
            (106, 105),
        ];
        for (child, parent) in connects {
            state.tag_parents.insert(child, parent);
            state.tag_names.insert(child, "tag_turret".to_owned());
        }
        let interp_index = entities
            .iter()
            .enumerate()
            .map(|(i, e)| (e.number, i))
            .collect();
        let syncs = render
            .iter()
            .enumerate()
            .filter_map(|(i, ev)| match ev {
                CGameRenderEvent::EntitySync { entity_num, .. } => Some((*entity_num, i)),
                _ => None,
            })
            .collect();
        let ctx = TagAttachCtx {
            render: &render,
            session: &session,
            interp: &entities,
            interp_index: &interp_index,
            syncs: &syncs,
            vfs: None,
            frames: &HashMap::new(),
        };
        let mut assets = LiveAssets::default();
        let mut out = HashMap::new();
        let mut resolve = |n| resolve_tag_attachment(&ctx, &mut assets, &mut out, n, 0);

        // Without the parent model's tag the rider sits on the parent origin and turns with it.
        let (origin, angles) = resolve(101).expect("turret rides the tank");
        assert!((origin - glam::Vec3::new(500.0, 0.0, 0.0)).length() < 1e-3);
        assert!((angles.y - 100.0).abs() < 1e-3, "{angles:?}");
        let (origin, angles) = resolve(102).expect("barrel rides the turret");
        assert!((origin - glam::Vec3::new(500.0, 0.0, 0.0)).length() < 1e-3);
        assert!((angles.y - 100.0).abs() < 1e-3, "{angles:?}");
        assert_eq!(resolve(103), None, "parent outside the snapshot: not drawn");
        assert_eq!(resolve(104), None, "client parents are not tag parents");
        assert_eq!(resolve(105), None, "cycles are not drawn");
        // Not tag connected: its own networked pose.
        assert_eq!(
            resolve(107),
            Some((glam::Vec3::new(1.0, 2.0, 3.0), glam::Vec3::ZERO))
        );
    }

    #[test]
    fn live_models_spawn_lod_levels_sharing_one_root_lightgrid() {
        use bevy::ecs::world::CommandQueue;

        use crate::render::lighting::LightgridTemplate;

        let mut meshes = Assets::<Mesh>::default();
        let mut std_mats = Assets::<StandardMaterial>::default();
        let mut q3_mats = Assets::<Q3EnhancedMaterial>::default();
        let mut anims = Q3MaterialAnimations::default();
        let mut images = Assets::<Image>::default();
        let mut textures = TextureCache::default();
        let settings = RenderSettings::default();
        let mesh = meshes.add(Cuboid::new(1.0, 1.0, 1.0));
        let lit = ModelMaterial::Standard(std_mats.add(StandardMaterial::default()));
        let glow = ModelMaterial::Standard(std_mats.add(StandardMaterial {
            unlit: true,
            ..default()
        }));
        let mut ctx = Q3ModelAssetCtx {
            meshes: &mut meshes,
            materials: &mut std_mats,
            q3_materials: &mut q3_mats,
            material_animations: &mut anims,
            images: &mut images,
            textures: &mut textures,
            vfs: None,
            shaders: None,
            settings: &settings,
            material_cache: None,
        };
        let parts = LiveModelParts {
            lods: vec![
                vec![(mesh.clone(), lit.clone()), (mesh.clone(), glow)],
                vec![(mesh, lit)],
            ],
            radius: 10.0,
            missing: false,
        };

        let mut world = World::new();
        let mut queue = CommandQueue::default();
        let (root, bare) = {
            let mut commands = Commands::new(&mut queue, &world);
            let root = commands.spawn(Transform::IDENTITY).id();
            let local = Transform::IDENTITY;
            let scale = Vec3::splat(2.0);
            let ok =
                spawn_model_children(&mut commands, root, &mut ctx, &parts, local, scale, false);
            assert!(ok);
            let bare = commands.spawn(Transform::IDENTITY).id();
            let empty = LiveModelParts::default();
            let none =
                spawn_model_children(&mut commands, bare, &mut ctx, &empty, local, scale, true);
            assert!(!none, "no drawable surface");
            (root, bare)
        };
        queue.apply(&mut world);

        let lods = world
            .get::<ModelLods>(root)
            .expect("multi-LOD root")
            .clone();
        assert_eq!(lods.levels.len(), 2);
        assert!(
            (lods.radius - 20.0).abs() < 1e-5,
            "radius scales with the entity"
        );
        assert_eq!(
            world.get::<Visibility>(lods.levels[0]),
            Some(&Visibility::Inherited)
        );
        assert_eq!(
            world.get::<Visibility>(lods.levels[1]),
            Some(&Visibility::Hidden)
        );
        assert!(
            world.get::<LightgridLit>(root).is_some(),
            "one lightgrid sample per root"
        );
        assert!(world.get::<LightgridLit>(bare).is_none());

        let mut surfaces = world.query::<(&Mesh3d, Has<LightgridTemplate>, Has<NotShadowCaster>)>();
        let surfaces: Vec<_> = surfaces.iter(&world).map(|(_, t, n)| (t, n)).collect();
        assert_eq!(surfaces.len(), 3);
        assert_eq!(surfaces.iter().filter(|(template, _)| *template).count(), 2);
        assert!(surfaces.iter().all(|(_, no_shadow)| *no_shadow));
        assert_eq!(team_key(CgTeam::Axis), "axis");
        assert_eq!(team_key(CgTeam::Allies), "allies");
    }

    #[derive(Resource, Default)]
    struct TestRender(Vec<CGameRenderEvent>);

    #[derive(Resource, Default)]
    struct TestDlightPool(HashMap<i32, Entity>);

    fn test_dlight_system(
        mut commands: Commands,
        render: Res<TestRender>,
        mut pool: ResMut<TestDlightPool>,
        mut lights: ScriptedDlightQuery<'_, '_>,
        mut seen: Local<HashSet<i32>>,
    ) {
        let frame_lights: Vec<_> = scripted_frame_lights(&render.0).collect();
        sync_scripted_dlights(
            &mut commands,
            &frame_lights,
            glam::Vec3::ZERO,
            &mut pool.0,
            &mut lights,
            &mut seen,
        );
    }

    fn test_fade_system(
        mut commands: Commands,
        render: Res<TestRender>,
        mut overlay: ScreenFadeQuery<'_, '_>,
    ) {
        let alpha = frame_screen_fade(&render.0);
        sync_screen_fade(&mut commands, &mut overlay, alpha);
    }

    #[test]
    fn scripted_dlights_are_pooled_per_entity_and_removed_when_off() {
        let mut app = App::new();
        app.init_resource::<TestRender>()
            .init_resource::<TestDlightPool>()
            .add_systems(Update, test_dlight_system);
        let light = |entity_num, intensity| CGameRenderEvent::ScriptedLight {
            entity_num,
            origin: glam::Vec3::new(1.0, 2.0, 3.0),
            color: [1.0, 0.5, 0.0],
            intensity,
            radius: 256.0,
        };
        let lights = |app: &mut App| {
            let mut q = app
                .world_mut()
                .query::<(&ScriptedDlight, &PointLight, &Transform)>();
            let mut out: Vec<_> = q
                .iter(app.world())
                .map(|(d, l, t)| (d.entity_num, l.intensity, l.range, t.translation))
                .collect();
            out.sort_by_key(|l| l.0);
            out
        };

        app.world_mut().resource_mut::<TestRender>().0 = vec![light(70, 1.0), light(71, 0.5)];
        app.update();
        assert_eq!(lights(&mut app).len(), 2);

        // The style animates: the same pooled light is updated in place.
        app.world_mut().resource_mut::<TestRender>().0 = vec![light(70, 0.25)];
        app.update();
        let now = lights(&mut app);
        assert_eq!(now.len(), 1, "entity 71 switched off");
        let (num, intensity, range, translation) = now[0];
        assert_eq!(num, 70);
        assert!((intensity - 0.25 * SCRIPTED_DLIGHT_LUMENS).abs() < 1e-3);
        assert_eq!(range, 256.0);
        assert_eq!(translation, et_to_bevy_pos(glam::Vec3::new(1.0, 2.0, 3.0)));

        // Map change / disconnect: no cgame frame emits the light any more.
        app.world_mut().resource_mut::<TestRender>().0.clear();
        app.update();
        assert!(lights(&mut app).is_empty());
    }

    #[test]
    fn scripted_dlights_cap_and_prioritize_closest_brightest() {
        let mut app = App::new();
        app.init_resource::<TestRender>()
            .init_resource::<TestDlightPool>()
            .add_systems(Update, test_dlight_system);

        // Emit 24 lights: 8 very distant dim lights (1..=8) + 16 nearby bright lights (100..116).
        let mut events = Vec::new();
        for i in 1..=8 {
            events.push(CGameRenderEvent::ScriptedLight {
                entity_num: i,
                origin: glam::Vec3::new(10_000.0 + i as f32 * 100.0, 0.0, 0.0),
                color: [1.0, 1.0, 1.0],
                intensity: 0.2,
                radius: 200.0,
            });
        }
        for i in 100..116 {
            events.push(CGameRenderEvent::ScriptedLight {
                entity_num: i,
                origin: glam::Vec3::new((i - 100) as f32 * 10.0, 0.0, 0.0),
                color: [1.0, 0.8, 0.4],
                intensity: 1.0,
                radius: 320.0,
            });
        }
        app.world_mut().resource_mut::<TestRender>().0 = events;
        app.update();

        let mut q = app.world_mut().query::<&ScriptedDlight>();
        let mut kept: Vec<i32> = q.iter(app.world()).map(|d| d.entity_num).collect();
        kept.sort_unstable();
        assert_eq!(kept.len(), MAX_SCRIPTED_DLIGHTS);
        assert_eq!(kept, (100..116).collect::<Vec<_>>());
    }

    #[test]
    fn live_assets_quantizes_effect_colors_and_clears_caches_on_map_and_epoch_change() {
        assert_eq!(quantize_rgb5([255, 131, 7]), [248, 128, 0]);
        let mut assets = LiveAssets::default();
        assets.beam_materials.insert([248, 0, 0], Handle::default());
        assets
            .spotlight_materials
            .insert([248, 248, 0], Handle::default());
        assets.corona_texture = Some(Handle::default());
        assets.map_id = 1;

        // Disconnecting (`sync_map(None)`) clears map-scoped models and effect material caches.
        assets.sync_map(None);
        assert!(assets.beam_materials.is_empty());
        assert!(assets.spotlight_materials.is_empty());
        assert_eq!(assets.map_id, 0);

        // `vid_restart` (`sync_texture_epoch`) clears cached GPU textures and materials.
        assets.beam_materials.insert([0, 248, 0], Handle::default());
        assets.corona_texture = Some(Handle::default());
        assets.sync_texture_epoch(1);
        assert!(assets.beam_materials.is_empty());
        assert!(assets.corona_texture.is_none());
    }

    #[test]
    fn screen_fade_overlay_follows_the_cgame_alpha() {
        let mut app = App::new();
        app.init_resource::<TestRender>()
            .add_systems(Update, test_fade_system);
        let overlay = |app: &mut App| {
            let mut q = app
                .world_mut()
                .query_filtered::<(&BackgroundColor, &Visibility), With<ScreenFadeOverlay>>();
            q.iter(app.world())
                .map(|(bg, vis)| (bg.0.to_srgba().alpha, *vis))
                .collect::<Vec<_>>()
        };

        app.update();
        assert!(
            overlay(&mut app).is_empty(),
            "nothing spawned without a fade"
        );

        app.world_mut().resource_mut::<TestRender>().0 =
            vec![CGameRenderEvent::ScreenFade { alpha: 0.4 }];
        app.update();
        app.update();
        let state = overlay(&mut app);
        assert_eq!(state.len(), 1);
        assert!((state[0].0 - 0.4).abs() < 1e-4, "{state:?}");
        assert_eq!(state[0].1, Visibility::Inherited);

        app.world_mut().resource_mut::<TestRender>().0.clear();
        app.update();
        assert_eq!(overlay(&mut app)[0].1, Visibility::Hidden);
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

    #[test]
    fn mine_flag_rotation_stands_upright_along_ground_normal() {
        use crate::render::et_to_bevy_normal;

        // #318 item 19: flat ground encodes `vectoangles((0, 0, 1)) = (-90 / 270, yaw, 0)`.
        // `model_rotation` laid the flag sideways; `mine_flag_rotation` stands local +Y upright.
        let flat_rot = mine_flag_rotation(glam::Vec3::new(270.0, 0.0, 0.0));
        let flat_up = flat_rot * Vec3::Y;
        assert!(
            (flat_up - Vec3::Y).length() < 1e-4,
            "flat flag up must point +Y, got {flat_up:?}"
        );
        // Yaw rotates the flag's forward (+X in model space) around the vertical pole.
        let north_rot = mine_flag_rotation(glam::Vec3::new(270.0, 90.0, 0.0));
        assert!(((north_rot * Vec3::Y) - Vec3::Y).length() < 1e-4);
        assert!(((north_rot * Vec3::X) - Vec3::NEG_Z).length() < 1e-4);

        // 30-degree slope facing +X: `groundNormal = (0.5, 0, cos 30°)` -> pitch = -60° (300°).
        let slope_angles = glam::Vec3::new(300.0, 0.0, 0.0);
        let slope_normal = angles_to_axis(slope_angles).x_axis.normalize();
        let slope_axis = mine_flag_axis(slope_angles);
        assert!((slope_axis.determinant() - 1.0).abs() < 1e-4);
        assert!((slope_axis.z_axis - slope_normal).length() < 1e-4);
        let slope_up = mine_flag_rotation(slope_angles) * Vec3::Y;
        assert!((slope_up - et_to_bevy_normal(slope_normal)).length() < 1e-4);

        // Vertical wall normal `(1, 0, 0)` (pitch = 0, yaw = 0) stays finite and orthonormal.
        let wall_axis = mine_flag_axis(glam::Vec3::ZERO);
        assert!((wall_axis.determinant() - 1.0).abs() < 1e-4);
        assert!((wall_axis.z_axis - glam::Vec3::X).length() < 1e-4);
    }

    #[test]
    fn mounted_tank_player_stays_visible_and_resolves_tag_attachments() {
        use etgold_models::{TAG_MAGIC_WET, TAG_VERSION};

        let sync = |entity_num: i32, e_type: i32, origin: glam::Vec3, yaw: f32| {
            CGameRenderEvent::EntitySync {
                entity_num,
                origin,
                angles_deg: glam::Vec3::new(0.0, yaw, 0.0),
                inline_model: (e_type == ET_MOVER).then_some(1),
                model_path: None,
                weapon: None,
                e_type,
            }
        };
        let interp = |number: i32, e_type: i32, e_flags: i32, modelindex2: i32, density: i32| {
            InterpolatedEntity {
                number,
                e_type,
                e_flags,
                origin: glam::Vec3::ZERO,
                angles: glam::Vec3::ZERO,
                velocity: glam::Vec3::ZERO,
                inline_model_index: (e_type == ET_MOVER).then_some(1),
                model_index: 0,
                weapon: 0,
                client_num: if e_type == ET_PLAYER { number } else { 0 },
                team_num: 0,
                teleported: false,
                state: EntityState {
                    number,
                    e_type,
                    e_flags,
                    modelindex2,
                    density,
                    solid: if e_type == ET_MOVER { SOLID_BMODEL } else { 0 },
                    ..EntityState::default()
                },
            }
        };

        // Write a tiny `.tag` fixture with `tag_player` at `(0, 0, 64)` in an isolated temp VFS.
        let root = std::env::temp_dir().join(format!("etgold_tank_tag_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let tag_rel = "models/mapobjects/tanks_sd/test_tank.tag";
        let tag_full = root.join("etmain").join(tag_rel);
        std::fs::create_dir_all(tag_full.parent().expect("parent")).expect("mkdir");
        let mut bytes = Vec::new();
        bytes.extend_from_slice(TAG_MAGIC_WET);
        bytes.extend_from_slice(&TAG_VERSION.to_le_bytes());
        bytes.extend_from_slice(&1_i32.to_le_bytes());
        bytes.extend_from_slice(&(16_i32 + 112_i32).to_le_bytes());
        let mut name = [0_u8; 64];
        name[..10].copy_from_slice(b"tag_player");
        bytes.extend_from_slice(&name);
        for v in [0.0_f32, 0.0, 64.0] {
            bytes.extend_from_slice(&v.to_le_bytes());
        }
        for v in [1.0_f32, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0] {
            bytes.extend_from_slice(&v.to_le_bytes());
        }
        std::fs::write(&tag_full, &bytes).expect("write .tag");
        let vfs = etgold_vfs::Vfs::mount(etgold_vfs::VfsConfig::new(&root, "", "etmain"))
            .expect("mount temp VFS");

        // Player 3 rides tank 120 (ET_MOVER with `density & 2` + `.tag` in `modelindex2`);
        // Player 4 rides tank 121 (no model/tag -> must keep own networked pose, not vanish or
        // collapse into tank origin); Player 5 rides out-of-snapshot tank 900 -> stays visible.
        let render = vec![
            sync(120, ET_MOVER, glam::Vec3::new(100.0, 200.0, 10.0), 90.0),
            sync(121, ET_MOVER, glam::Vec3::new(300.0, 400.0, 10.0), 0.0),
            sync(3, ET_PLAYER, glam::Vec3::new(1.0, 2.0, 3.0), 45.0),
            sync(4, ET_PLAYER, glam::Vec3::new(300.0, 400.0, 74.0), 30.0),
            sync(5, ET_PLAYER, glam::Vec3::new(500.0, 600.0, 74.0), 15.0),
        ];
        let entities = vec![
            interp(120, ET_MOVER, 0, 7, 2),
            interp(121, ET_MOVER, 0, 0, 0),
            interp(3, ET_PLAYER, EF_TAGCONNECT, 0, 0),
            interp(4, ET_PLAYER, EF_TAGCONNECT, 0, 0),
            interp(5, ET_PLAYER, EF_TAGCONNECT, 0, 0),
        ];
        let mut session = ClientGameSession::default();
        session
            .cgame
            .state
            .set_model_path(7, Some(tag_rel.to_owned()));
        for (child, parent) in [(3, 120), (4, 121), (5, 900)] {
            session.cgame.state.tag_parents.insert(child, parent);
            session
                .cgame
                .state
                .tag_names
                .insert(child, "tag_player".to_owned());
        }
        let interp_index = entities
            .iter()
            .enumerate()
            .map(|(i, e)| (e.number, i))
            .collect();
        let syncs = render
            .iter()
            .enumerate()
            .filter_map(|(i, ev)| match ev {
                CGameRenderEvent::EntitySync { entity_num, .. } => Some((*entity_num, i)),
                _ => None,
            })
            .collect();
        let ctx = TagAttachCtx {
            render: &render,
            session: &session,
            interp: &entities,
            interp_index: &interp_index,
            syncs: &syncs,
            vfs: Some(&vfs),
            frames: &HashMap::new(),
        };
        let mut assets = LiveAssets::default();
        let mut out = HashMap::new();

        // Player 3 resolves onto tank 120's `mountedMG42Player` (`tag_player` + `mg42nestbase`
        // `tag_mg42nest` + rotated `mg42nest` `tag_playerpo`, ~31 units above `tag_player`) even
        // with `density & 2`.
        let expected_p3 = glam::Vec3::new(100.0, 200.0, 74.0)
            + angles_to_axis(glam::Vec3::new(0.0, 90.0, 0.0)) * MOUNTED_MG42_NEST_FALLBACK_ORIGIN
            + angles_to_axis(glam::Vec3::new(0.0, 45.0, 0.0))
                * MOUNTED_MG42_PLAYERPO_FALLBACK_ORIGIN;
        let (p3_origin, p3_angles) =
            resolve_tag_attachment(&ctx, &mut assets, &mut out, 3, 0).expect("player 3 visible");
        assert!(
            (p3_origin - expected_p3).length() < 1e-3,
            "got {p3_origin:?}, expected {expected_p3:?}"
        );
        assert!((p3_origin.z - 104.953_125).abs() < 1e-3);
        assert!((p3_angles.y - 45.0).abs() < 1e-3);

        // First-person `EF_MOUNTEDTANK` camera anchor matches `mountedMG42Player.origin` too.
        let cam_origin = resolve_mounted_tank_tag_origin(
            &ctx,
            &mut assets,
            &mut out,
            3,
            glam::Vec3::new(-10.0, 45.0, 0.0),
        )
        .expect("mounted tank camera origin");
        assert!(
            (cam_origin - expected_p3).length() < 1e-3,
            "got {cam_origin:?}, expected {expected_p3:?}"
        );

        // Player 4 keeps its networked `tag_player` pose instead of sinking into tank 121's origin.
        let (p4_origin, _) =
            resolve_tag_attachment(&ctx, &mut assets, &mut out, 4, 0).expect("player 4 visible");
        assert!((p4_origin - glam::Vec3::new(300.0, 400.0, 74.0)).length() < 1e-3);

        // Player 5 stays visible at its networked pose even when tank 900 is absent from snapshot.
        let (p5_origin, _) =
            resolve_tag_attachment(&ctx, &mut assets, &mut out, 5, 0).expect("player 5 visible");
        assert!((p5_origin - glam::Vec3::new(500.0, 600.0, 74.0)).length() < 1e-3);

        // When VFS carries `mg42nestbase` / `mg42nest` tag data, `mounted_tank_player_origin`
        // evaluates both tags in sequence rather than the fallback offsets.
        let write_single_tag = |rel: &str, tag_name: &str, origin: [f32; 3]| {
            let mut buf = Vec::new();
            buf.extend_from_slice(TAG_MAGIC_WET);
            buf.extend_from_slice(&TAG_VERSION.to_le_bytes());
            buf.extend_from_slice(&1_i32.to_le_bytes());
            buf.extend_from_slice(&(16_i32 + 112_i32).to_le_bytes());
            let mut tname = [0_u8; 64];
            tname[..tag_name.len()].copy_from_slice(tag_name.as_bytes());
            buf.extend_from_slice(&tname);
            for v in origin {
                buf.extend_from_slice(&v.to_le_bytes());
            }
            for v in [1.0_f32, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0] {
                buf.extend_from_slice(&v.to_le_bytes());
            }
            std::fs::write(root.join("etmain").join(rel), &buf).expect("write sibling .tag");
        };
        write_single_tag(
            "models/mapobjects/tanks_sd/mg42nestbase.tag",
            "tag_mg42nest",
            [0.0, 0.0, 28.0],
        );
        write_single_tag(
            "models/mapobjects/tanks_sd/mg42nest.tag",
            "tag_playerpo",
            [4.0, 0.0, 3.0],
        );
        let vfs_with_nest = etgold_vfs::Vfs::mount(etgold_vfs::VfsConfig::new(&root, "", "etmain"))
            .expect("remount temp VFS");
        let mut nest_assets = LiveAssets::default();
        let chained = mounted_tank_player_origin(
            Some(&vfs_with_nest),
            &mut nest_assets,
            (
                glam::Vec3::new(10.0, 20.0, 30.0),
                glam::Vec3::new(0.0, 90.0, 0.0),
            ),
            (glam::Vec3::new(0.0, 0.0, 50.0), glam::Mat3::IDENTITY),
            glam::Vec3::new(0.0, 0.0, 0.0),
        );
        // Tank at (10,20,30) yaw 90 + tag_player (0,0,50) + tag_mg42nest (0,0,28) +
        // player aiming yaw 0 so tag_playerpo (4,0,3) shifts +4 X, +3 Z -> (14, 20, 111).
        assert!(
            (chained - glam::Vec3::new(14.0, 20.0, 111.0)).length() < 1e-3,
            "got {chained:?}"
        );

        // PVS cluster union keeps both rider and parent clusters.
        let merged = merge_pvs_clusters(
            PvsCluster::from_clusters(vec![2, 5]),
            PvsCluster::from_clusters(vec![1, 5, 9]),
        );
        assert_eq!(merged.clusters, vec![1, 2, 5, 9]);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn union_frame_bounds_and_static_model_promotion() {
        // #356: multi-frame ET Z-up bounds convert to conservative Bevy Y-up AABB (with -Y flip)
        // and exceed the old hardcoded [-96, 96] box for large animated props/vehicles.
        let aabb = union_et_frame_bounds([
            (
                glam::Vec3::new(-200.0, -50.0, 0.0),
                glam::Vec3::new(200.0, 120.0, 80.0),
            ),
            (
                glam::Vec3::new(-180.0, -150.0, -10.0),
                glam::Vec3::new(240.0, 90.0, 160.0),
            ),
            (glam::Vec3::NAN, glam::Vec3::splat(999.0)),
        ])
        .expect("finite multi-frame union AABB");
        // ET X -> Bevy X: [-200, 240], ET Z -> Bevy Y: [-10, 160], ET Y -> Bevy -Z: [-120, 150].
        assert!((Vec3::from(aabb.min()) - Vec3::new(-200.0, -10.0, -120.0)).length() < 1e-4);
        assert!((Vec3::from(aabb.max()) - Vec3::new(240.0, 160.0, 150.0)).length() < 1e-4);

        // Degenerate or empty frame bounds return `None` to fall back to frame-0 mesh bounds.
        assert!(union_et_frame_bounds([]).is_none());
        assert!(union_et_frame_bounds([(glam::Vec3::ZERO, glam::Vec3::ZERO)]).is_none());

        // Static frame-0 `LiveVisual::Model` promotes when animation begins, without thrashing
        // back to static if an animated instance later pauses on frame 0.
        let static_vis = LiveVisual::Model {
            path: "models/props/flag.md3".to_owned(),
            skin: None,
            shader: None,
            animated: false,
        };
        let animated_vis = LiveVisual::Model {
            path: "models/props/flag.md3".to_owned(),
            skin: None,
            shader: None,
            animated: true,
        };
        let ref_static = LiveVisualRef::model("models/props/flag.md3");
        let ref_animated = LiveVisualRef::Model {
            path: "models/props/flag.md3",
            skin: None,
            shader: None,
            animated: true,
        };
        assert!(static_vis.matches(&ref_static));
        assert!(!static_vis.matches(&ref_animated));
        assert!(animated_vis.matches(&ref_animated));
        assert!(animated_vis.matches(&ref_static));
    }

    #[test]
    fn dynamic_motion_vectors_snaps_teleports_non_finite_and_preserves_smooth_motion() {
        use crate::render::presets::VisualPreset;

        let mut app = App::new();
        app.insert_resource(RenderSettings::with_preset(VisualPreset::EtGold))
            .init_resource::<LoadedMapAssets>()
            .init_resource::<VisualLabConfig>()
            .add_systems(PostUpdate, sync_dynamic_motion_vectors_system);

        // LiveEntity root with a child Mesh3d (simulates character/vehicle/projectile rig).
        let live_root = app
            .world_mut()
            .spawn((LiveEntity { entity_num: 7 }, GlobalTransform::IDENTITY))
            .id();
        let initial_prev = Affine3A::from_translation(Vec3::new(0.0, 0.0, 0.0));
        let smooth_cur = GlobalTransform::from_translation(Vec3::new(40.0, 0.0, 0.0));
        let live_mesh = app
            .world_mut()
            .spawn((
                Mesh3d::default(),
                smooth_cur,
                PreviousGlobalTransform(initial_prev),
                ChildOf(live_root),
            ))
            .id();

        // InlineBrushModel mover Mesh3d with non-finite PreviousGlobalTransform.
        let mover_cur = GlobalTransform::from_translation(Vec3::new(10.0, 20.0, 30.0));
        let mover_mesh = app
            .world_mut()
            .spawn((
                InlineBrushModel { model_index: 1 },
                Visibility::Inherited,
                Mesh3d::default(),
                mover_cur,
                PreviousGlobalTransform(Affine3A::from_translation(Vec3::NAN)),
            ))
            .id();

        // Newly spawned LiveEntity mesh without `PreviousGlobalTransform`.
        let fresh_root = app
            .world_mut()
            .spawn((LiveEntity { entity_num: 8 }, GlobalTransform::IDENTITY))
            .id();
        let fresh_cur = GlobalTransform::from_translation(Vec3::new(5.0, 6.0, 7.0));
        let fresh_mesh = app
            .world_mut()
            .spawn((Mesh3d::default(), fresh_cur, ChildOf(fresh_root)))
            .id();

        // FirstPersonViewModel child mesh + main camera with `PreviousViewData`.
        let cam_prev = GlobalTransform::from_translation(Vec3::new(100.0, 50.0, 0.0));
        let cam_cur = GlobalTransform::from_translation(Vec3::new(110.0, 50.0, 0.0));
        let prev_view = PreviousViewData {
            view_from_world: Mat4::from(cam_prev.affine().inverse()),
            clip_from_world: Mat4::IDENTITY,
            unjittered_clip_from_world: Mat4::IDENTITY,
            clip_from_view: Mat4::IDENTITY,
            world_from_clip: Mat4::IDENTITY,
            view_from_clip: Mat4::IDENTITY,
        };
        app.world_mut()
            .spawn((Camera3d::default(), cam_cur, prev_view));
        let vm_root = app
            .world_mut()
            .spawn((FirstPersonViewModel, GlobalTransform::IDENTITY))
            .id();
        let vm_cur = GlobalTransform::from_translation(Vec3::new(112.0, 49.0, -2.0));
        let vm_mesh = app
            .world_mut()
            .spawn((
                Mesh3d::default(),
                vm_cur,
                PreviousGlobalTransform(Affine3A::from_translation(Vec3::new(-999.0, 0.0, 0.0))),
                ChildOf(vm_root),
            ))
            .id();

        // Disabled by default: system must be a complete no-op.
        app.update();
        assert_eq!(
            app.world()
                .get::<PreviousGlobalTransform>(live_mesh)
                .unwrap()
                .0,
            initial_prev
        );
        assert!(
            app.world()
                .get::<PreviousGlobalTransform>(fresh_mesh)
                .is_none()
        );

        // Enable `r_expMotionVectors`: first tick initializes newly spawned entities and snaps
        // non-finite `PreviousGlobalTransform` & viewmodel coherence.
        {
            let mut cfg = app.world_mut().resource_mut::<VisualLabConfig>();
            cfg.enabled = true;
            cfg.motion_vectors = true;
        }
        app.update();
        // `live_root` was added on tick 1, so tick 2 tests steady-state smooth vs teleport.
        assert_eq!(
            app.world()
                .get::<PreviousGlobalTransform>(mover_mesh)
                .unwrap()
                .0,
            mover_cur.affine()
        );
        assert_eq!(
            app.world()
                .get::<PreviousGlobalTransform>(fresh_mesh)
                .unwrap()
                .0,
            fresh_cur.affine()
        );
        // Viewmodel `PreviousGlobalTransform` equals `cam_prev * cam_cur^-1 * vm_cur` (-10 X).
        let expected_vm_prev = cam_prev.affine() * cam_cur.affine().inverse() * vm_cur.affine();
        let actual_vm_prev = app
            .world()
            .get::<PreviousGlobalTransform>(vm_mesh)
            .unwrap()
            .0;
        assert!(
            (Vec3::from(actual_vm_prev.translation) - Vec3::from(expected_vm_prev.translation))
                .length()
                < 1e-4
        );

        // Tick 2: smooth motion (< 128 Quake units) preserves `PreviousGlobalTransform` untouched!
        let prev_smooth = Affine3A::from_translation(Vec3::new(40.0, 0.0, 0.0));
        let next_smooth = GlobalTransform::from_translation(Vec3::new(90.0, 0.0, 0.0));
        app.world_mut()
            .entity_mut(live_mesh)
            .insert((next_smooth, PreviousGlobalTransform(prev_smooth)));
        app.update();
        assert_eq!(
            app.world()
                .get::<PreviousGlobalTransform>(live_mesh)
                .unwrap()
                .0,
            prev_smooth
        );

        // Tick 3: teleport (> 128 Quake units jump) snaps `PreviousGlobalTransform` to current!
        let teleported_cur = GlobalTransform::from_translation(Vec3::new(
            90.0 + TELEPORT_RESET_DISTANCE_UNITS + 32.0,
            0.0,
            0.0,
        ));
        app.world_mut()
            .entity_mut(live_mesh)
            .insert((teleported_cur, PreviousGlobalTransform(prev_smooth)));
        app.update();
        assert_eq!(
            app.world()
                .get::<PreviousGlobalTransform>(live_mesh)
                .unwrap()
                .0,
            teleported_cur.affine()
        );

        // Tick 4: Classic preset disables dynamic motion-vector system cleanly (no-op).
        app.world_mut()
            .resource_mut::<RenderSettings>()
            .set_preset(VisualPreset::Classic);
        let nan_prev = Affine3A::from_translation(Vec3::NAN);
        app.world_mut()
            .entity_mut(mover_mesh)
            .insert(PreviousGlobalTransform(nan_prev));
        app.update();
        assert!(!affine_is_finite(
            &app.world()
                .get::<PreviousGlobalTransform>(mover_mesh)
                .unwrap()
                .0
        ));
    }

    #[test]
    fn health_and_ammo_cabinets_track_stock_tags_and_missing_item_art() {
        use bevy::ecs::world::CommandQueue;

        // #380: verify full, partial, empty, refill, infinite-stock, and untrusted values.
        assert_eq!(cabinet_stock_count(100, 100), MAX_CABINET_TAGS);
        assert_eq!(cabinet_stock_count(50, 100), 3);
        assert_eq!(cabinet_stock_count(1, 100), 1);
        assert_eq!(cabinet_stock_count(0, 100), 0);
        assert_eq!(cabinet_stock_count(0, 0), 0);
        assert_eq!(cabinet_stock_count(50, 0), 0);
        assert_eq!(cabinet_stock_count(250, 100), MAX_CABINET_TAGS);
        assert_eq!(cabinet_stock_count(-5, 100), 0);
        assert_eq!(cabinet_stock_count(10, -5), 0);
        assert_eq!(
            cabinet_stock_count(CABINET_INFINITE_STOCK, CABINET_INFINITE_STOCK),
            MAX_CABINET_TAGS
        );
        assert_eq!(
            cabinet_stock_count(CABINET_INFINITE_STOCK, 20),
            MAX_CABINET_TAGS
        );
        assert_eq!(cabinet_stock_count(CABINET_INFINITE_STOCK, 0), 0);

        // Refill sequence: empty -> partial -> full.
        assert_eq!(cabinet_stock_count(0, 60), 0);
        assert_eq!(cabinet_stock_count(20, 60), 2);
        assert_eq!(cabinet_stock_count(60, 60), 6);

        // Both cabinet types expose exact ET:Legacy stand/item paths and 6 tags.
        let (h_stand, h_item, h_tags) = cabinet_assets(true);
        assert_eq!(h_stand, "models/mapobjects/supplystands/stand_health.md3");
        assert_eq!(h_item, "models/multiplayer/supplies/healthbox_wm.md3");
        assert_eq!(h_tags.len(), MAX_CABINET_TAGS);
        assert_eq!(h_tags[0], "tag_Medikit_01");
        assert_eq!(h_tags[5], "tag_Medikit_06");

        let (a_stand, a_item, a_tags) = cabinet_assets(false);
        assert_eq!(a_stand, "models/mapobjects/supplystands/stand_ammo.md3");
        assert_eq!(a_item, "models/multiplayer/supplies/ammobox_wm.md3");
        assert_eq!(a_tags.len(), MAX_CABINET_TAGS);
        assert_eq!(a_tags[0], "tag_ammo01");
        assert_eq!(a_tags[5], "tag_ammo06");

        // Visual reconciliation detects stock depletion/refill and cabinet type switches.
        let full_health = LiveVisual::Cabinet {
            health: true,
            stock: 6,
        };
        assert!(full_health.matches(&LiveVisualRef::Cabinet {
            health: true,
            stock: 6,
        }));
        assert!(!full_health.matches(&LiveVisualRef::Cabinet {
            health: true,
            stock: 3,
        }));
        assert!(!full_health.matches(&LiveVisualRef::Cabinet {
            health: false,
            stock: 6,
        }));

        // Spawning verifies full, partial, empty, refill, tag-count bounding, and missing item art.
        let mut meshes = Assets::<Mesh>::default();
        let mut std_mats = Assets::<StandardMaterial>::default();
        let mut q3_mats = Assets::<Q3EnhancedMaterial>::default();
        let mut anims = Q3MaterialAnimations::default();
        let mut images = Assets::<Image>::default();
        let mut textures = TextureCache::default();
        let settings = RenderSettings::default();
        let mesh = meshes.add(Cuboid::new(1.0, 1.0, 1.0));
        let mat = ModelMaterial::Standard(std_mats.add(StandardMaterial::default()));
        let mut ctx = Q3ModelAssetCtx {
            meshes: &mut meshes,
            materials: &mut std_mats,
            q3_materials: &mut q3_mats,
            material_animations: &mut anims,
            images: &mut images,
            textures: &mut textures,
            vfs: None,
            shaders: None,
            settings: &settings,
            material_cache: None,
        };
        let stand_parts = LiveModelParts {
            lods: vec![vec![(mesh.clone(), mat.clone())]],
            radius: 16.0,
            missing: false,
        };
        let item_parts = LiveModelParts {
            lods: vec![vec![(mesh, mat)]],
            radius: 6.0,
            missing: false,
        };
        let missing_parts = LiveModelParts::default();
        let six_tags: Vec<Transform> = (0..MAX_CABINET_TAGS)
            .map(|i| Transform::from_xyz(i as f32 * 8.0, 12.0, 0.0))
            .collect();
        let two_tags = &six_tags[..2];

        let mut ecs = World::new();
        let mut queue = CommandQueue::default();
        let (full_root, partial_root, empty_root, bounded_root, missing_item_root) = {
            let mut commands = Commands::new(&mut queue, &ecs);
            let mut spawn_case = |commands: &mut Commands,
                                  item: &LiveModelParts,
                                  tags: &[Transform],
                                  stock: usize| {
                let root = commands.spawn(Transform::IDENTITY).id();
                let packs = spawn_cabinet_parts(
                    commands,
                    root,
                    &mut ctx,
                    &stand_parts,
                    item,
                    tags,
                    stock,
                    Vec3::ONE,
                    true,
                );
                (root, packs)
            };
            let (full_root, full_packs) = spawn_case(&mut commands, &item_parts, &six_tags, 6);
            assert_eq!(full_packs, 6);
            let (partial_root, partial_packs) =
                spawn_case(&mut commands, &item_parts, &six_tags, 3);
            assert_eq!(partial_packs, 3);
            let (empty_root, empty_packs) = spawn_case(&mut commands, &item_parts, &six_tags, 0);
            assert_eq!(empty_packs, 0);
            let (bounded_root, bounded_packs) = spawn_case(&mut commands, &item_parts, two_tags, 6);
            assert_eq!(bounded_packs, 2, "stock bounded to available tags");
            let (missing_item_root, missing_packs) =
                spawn_case(&mut commands, &missing_parts, &six_tags, 6);
            assert_eq!(missing_packs, 0, "missing supply art spawns zero packs");
            (
                full_root,
                partial_root,
                empty_root,
                bounded_root,
                missing_item_root,
            )
        };
        queue.apply(&mut ecs);

        let count_meshes = |ecs: &mut World, root: Entity| -> usize {
            let mut stack = vec![root];
            let mut total = 0;
            while let Some(e) = stack.pop() {
                if ecs.get::<Mesh3d>(e).is_some() {
                    total += 1;
                }
                if let Some(children) = ecs.get::<Children>(e) {
                    stack.extend_from_slice(children);
                }
            }
            total
        };
        // Stand (1 mesh) + N supply pack meshes.
        assert_eq!(count_meshes(&mut ecs, full_root), 1 + 6);
        assert_eq!(count_meshes(&mut ecs, partial_root), 1 + 3);
        assert_eq!(count_meshes(&mut ecs, empty_root), 1);
        assert_eq!(count_meshes(&mut ecs, bounded_root), 1 + 2);
        assert_eq!(
            count_meshes(&mut ecs, missing_item_root),
            1,
            "stand remains visible when supply item art is missing"
        );
    }

    #[test]
    fn capture_flag_trap_animations_track_states_and_pvs_entry() {
        let trap_state = |team_num: i32, frame: i32| EntityState {
            e_type: ET_TRAP,
            team_num,
            frame,
            ..EntityState::default()
        };

        // Neutral (state 0): fixed on frame 0.
        let neutral = FrameAnim::for_entity(ET_TRAP, &trap_state(1, 0));
        let mut lerp = ModelFrameLerp::default();
        assert_eq!(lerp.advance(neutral, 1000), (0, 0, 0.0));
        assert_eq!(lerp.advance(neutral, 2000), (0, 0, 0.0));

        // Axis flag rising (state 1): plays frames 0..=14 and holds frame 14 on same lerp.
        let axis_raise = FrameAnim::for_entity(ET_TRAP, &trap_state(1, 1));
        assert_eq!(lerp.advance(axis_raise, 2000), (0, 1, 1.0));
        assert_eq!(lerp.advance(axis_raise, 2000 + 14 * 66), (14, 14, 0.0));
        assert_eq!(lerp.advance(axis_raise, 5000), (14, 14, 0.0));

        // Axis flag raised loop (state 3): resets to frame 20 and loops 20..231.
        let axis_raised = FrameAnim::for_entity(ET_TRAP, &trap_state(1, 3));
        assert_eq!(lerp.advance(axis_raised, 5000), (20, 21, 1.0));
        assert_eq!(lerp.advance(axis_raised, 5000 + 210 * 66), (230, 20, 1.0));
        assert_eq!(lerp.advance(axis_raised, 5000 + 211 * 66), (20, 21, 1.0));

        // Team switch Axis -> Allies (state 5): resets to 235 and holds 249.
        let switch_to_allies = FrameAnim::for_entity(ET_TRAP, &trap_state(1, 5));
        assert_eq!(lerp.advance(switch_to_allies, 20_000), (235, 236, 1.0));
        assert_eq!(
            lerp.advance(switch_to_allies, 20_000 + 14 * 66),
            (249, 249, 0.0)
        );

        // Allies raised loop (state 4): resets to 255 and loops 255..466.
        let allies_raised = FrameAnim::for_entity(ET_TRAP, &trap_state(1, 4));
        assert_eq!(lerp.advance(allies_raised, 25_000), (255, 256, 1.0));
        assert_eq!(
            lerp.advance(allies_raised, 25_000 + 210 * 66),
            (465, 255, 1.0)
        );

        // Captured flag entering PVS mid-state starts immediately in its raised loop.
        let mut pvs_axis = ModelFrameLerp::default();
        assert_eq!(pvs_axis.advance(axis_raised, 90_000), (20, 21, 1.0));
        let mut pvs_allies = ModelFrameLerp::default();
        assert_eq!(pvs_allies.advance(allies_raised, 90_000), (255, 256, 1.0));

        // Out-of-bounds frame or non-flag teamNum degrades safely without panicking.
        assert_eq!(
            FrameAnim::for_entity(ET_TRAP, &trap_state(1, -1)),
            FrameAnim::Fixed(0)
        );
        assert_eq!(
            FrameAnim::for_entity(ET_TRAP, &trap_state(1, 99)),
            FrameAnim::Fixed(0)
        );
        assert_eq!(
            FrameAnim::for_entity(ET_TRAP, &trap_state(0, 5)),
            FrameAnim::Fixed(5)
        );
    }

    #[test]
    fn brush_movers_and_breakables_resolve_one_visual_model_while_constructibles_keep_two_stages() {
        let mut session = ClientGameSession::default();
        session.cgame.state.set_model_path(
            7,
            Some("models/mapobjects/tanks_sd/jagdtiger.md3".to_owned()),
        );
        session
            .cgame
            .state
            .set_model_path(8, Some("models/mapobjects/missing_prop.md3".to_owned()));
        session
            .cgame
            .state
            .set_model_path(9, Some("models/mapobjects/tanks_sd/tank.tag".to_owned()));

        let available = |path: &str| path != "models/mapobjects/missing_prop.md3";

        // 1. Mover with inline brush + visible secondary MD3 draws ONLY the MD3.
        let mover_visible_md3 = EntityState {
            e_type: ET_MOVER,
            solid: SOLID_BMODEL,
            modelindex: 3,
            modelindex2: 7,
            density: 0,
            ..EntityState::default()
        };
        assert_eq!(
            resolve_entity_render_model(
                &session,
                ET_MOVER,
                Some(&mover_visible_md3),
                Some(3),
                None,
                available,
            ),
            EntityRenderModel::External("models/mapobjects/tanks_sd/jagdtiger.md3"),
        );

        // 2. Mover with `density & 2` hides secondary MD3 and draws ONLY the inline brush.
        let mover_hidden_secondary = EntityState {
            density: 2,
            ..mover_visible_md3
        };
        assert_eq!(
            resolve_entity_render_model(
                &session,
                ET_MOVER,
                Some(&mover_hidden_secondary),
                Some(3),
                None,
                available,
            ),
            EntityRenderModel::InlineBrush(3),
        );

        // 3. Breakable (`ET_EXPLOSIVE`) with secondary MD3 draws ONLY the MD3 (ignores density&2).
        let explosive_md3 = EntityState {
            e_type: ET_EXPLOSIVE,
            solid: SOLID_BMODEL,
            modelindex: 4,
            modelindex2: 7,
            density: 2,
            ..EntityState::default()
        };
        assert_eq!(
            resolve_entity_render_model(
                &session,
                ET_EXPLOSIVE,
                Some(&explosive_md3),
                Some(4),
                None,
                available,
            ),
            EntityRenderModel::External("models/mapobjects/tanks_sd/jagdtiger.md3"),
        );

        // 4. Missing secondary art (unloaded MD3 or `.tag` or unmapped index) falls back to brush,
        // or to `None` when no inline brush exists.
        let missing_secondary = EntityState {
            modelindex2: 8,
            ..mover_visible_md3
        };
        assert_eq!(
            resolve_entity_render_model(
                &session,
                ET_MOVER,
                Some(&missing_secondary),
                Some(3),
                None,
                available,
            ),
            EntityRenderModel::InlineBrush(3),
        );
        assert_eq!(
            resolve_entity_render_model(
                &session,
                ET_MOVER,
                Some(&missing_secondary),
                None,
                None,
                available,
            ),
            EntityRenderModel::None,
        );
        let tag_secondary = EntityState {
            modelindex2: 9,
            ..mover_visible_md3
        };
        assert_eq!(
            resolve_entity_render_model(
                &session,
                ET_MOVER,
                Some(&tag_secondary),
                Some(3),
                None,
                available,
            ),
            EntityRenderModel::InlineBrush(3),
        );

        // 5. Intentional two-stage constructibles keep both inline stages independently drawn.
        let constructible = EntityState {
            e_type: ET_CONSTRUCTIBLE,
            solid: SOLID_BMODEL,
            modelindex: 5,
            modelindex2: 6,
            powerups: STATE_UNDERCONSTRUCTION,
            ..EntityState::default()
        };
        assert_eq!(
            entity_visual_kind(ET_CONSTRUCTIBLE),
            EntityVisualKind::Constructible
        );
        assert_eq!(
            constructible_stages(&constructible),
            [Some((5, false)), Some((6, true))]
        );
    }

    #[test]
    fn scripted_mover_animation_restarts_stops_cleanly_and_handles_visibility_gaps() {
        // 1. Loop-to-loop frame range change resets immediately to the new clip's first frame.
        let clip_a = FrameAnim::for_entity(
            ET_MOVER,
            &EntityState {
                legs_anim: 0,
                torso_anim: 10,
                weapon: 100,
                frame: 0,
                anim_movetype: 1,
                ..EntityState::default()
            },
        );
        let clip_b = FrameAnim::for_entity(
            ET_MOVER,
            &EntityState {
                legs_anim: 20,
                torso_anim: 6,
                weapon: 100,
                frame: 0,
                anim_movetype: 1,
                ..EntityState::default()
            },
        );
        let mut lerp = ModelFrameLerp::default();
        assert_eq!(lerp.advance(clip_a, 1000), (0, 1, 1.0));
        assert_eq!(lerp.advance(clip_a, 1450), (4, 5, 0.5));
        assert_eq!(
            lerp.advance(clip_b, 1500),
            (20, 21, 1.0),
            "changing frame range resets cleanly to the new range"
        );

        // 2. Unchanged loop stays continuous, while bumping `anim_movetype` restarts same range.
        assert_eq!(lerp.advance(clip_b, 1750), (22, 23, 0.5));
        let clip_b_restarted = FrameAnim::for_entity(
            ET_MOVER,
            &EntityState {
                legs_anim: 20,
                torso_anim: 6,
                weapon: 100,
                frame: 0,
                anim_movetype: 2,
                ..EntityState::default()
            },
        );
        assert_eq!(
            lerp.advance(clip_b_restarted, 1800),
            (20, 21, 1.0),
            "animMovetype change restarts the same range from frame 20"
        );
        assert_eq!(lerp.advance(clip_b_restarted, 1850), (20, 21, 0.5));

        // 3. Zero-offset `stop_at_end` clip (`ET_GAMEMODEL` with `team_num == 1`) reaches and
        // holds its terminal pose without wrapping back to `first`.
        let stop_zero_offset = FrameAnim::for_entity(
            ET_GAMEMODEL,
            &EntityState {
                legs_anim: 10,
                torso_anim: 4,
                weapon: 100,
                frame: 0,
                team_num: 1,
                anim_movetype: 1,
                ..EntityState::default()
            },
        );
        let mut stop_lerp = ModelFrameLerp::default();
        assert_eq!(stop_lerp.advance(stop_zero_offset, 0), (10, 11, 1.0));
        assert_eq!(stop_lerp.advance(stop_zero_offset, 200), (12, 13, 1.0));
        assert_eq!(stop_lerp.advance(stop_zero_offset, 250), (12, 13, 0.5));
        assert_eq!(
            stop_lerp.advance(stop_zero_offset, 300),
            (13, 13, 0.0),
            "hits terminal frame 13"
        );
        assert_eq!(
            stop_lerp.advance(stop_zero_offset, 9000),
            (13, 13, 0.0),
            "holds terminal pose without wrapping"
        );

        // 4. Returning after a long visibility gap: looping clips stay cleanly in-phase,
        // stop-at-end clips snap to terminal pose without spinning.
        let mut gap_loop = ModelFrameLerp::default();
        assert_eq!(gap_loop.advance(clip_b, 0), (20, 21, 1.0));
        let (old, frame, back) = gap_loop.advance(clip_b, 60_250);
        // Period = 600 ms -> 60_250 mod 600 = 250 ms -> halfway between frame 22 and 23.
        assert_eq!((old, frame), (22, 23));
        assert!((back - 0.5).abs() < 1e-4, "got backlerp {back}");

        let mut gap_stop = ModelFrameLerp::default();
        assert_eq!(gap_stop.advance(stop_zero_offset, 0), (10, 11, 1.0));
        assert_eq!(gap_stop.advance(stop_zero_offset, 120_000), (13, 13, 0.0));
    }

    #[test]
    fn airborne_mortar_and_rifle_grenades_align_with_trajectory_while_planted_items_keep_angles() {
        use crate::render::et_to_bevy_normal;

        let airborne_state =
            |weapon: i32, tr_time: i32, tr_base: glam::Vec3, tr_delta: glam::Vec3| {
                let mut s = EntityState {
                    e_type: ET_MISSILE,
                    weapon,
                    ..EntityState::default()
                };
                s.pos.tr_type = TrajectoryType::Gravity;
                s.pos.tr_time = tr_time;
                s.pos.tr_base = tr_base;
                s.pos.tr_delta = tr_delta;
                s
            };

        // 1. Ascending and descending mortar shells align model +X with ET travel direction.
        let mortar_state = airborne_state(
            WP_MORTAR_SET,
            1000,
            glam::Vec3::ZERO,
            glam::Vec3::new(300.0, 0.0, 700.0),
        );
        let asc_vel = glam::Vec3::new(300.0, 0.0, 700.0);
        let asc_rot = missile_model_rotation(
            WP_MORTAR_SET,
            glam::Vec3::ZERO,
            glam::Vec3::new(30.0, 0.0, 70.0),
            asc_vel,
            Some(&mortar_state),
            1100,
            None,
        );
        let asc_fwd = asc_rot * Vec3::X;
        assert!(
            (asc_fwd - et_to_bevy_normal(asc_vel)).length() < 1e-4,
            "ascending mortar forward {asc_fwd:?} != {:?}",
            et_to_bevy_normal(asc_vel)
        );
        assert!(asc_fwd.y > 0.5, "ascending mortar must point upward");

        let desc_vel = glam::Vec3::new(300.0, 0.0, -700.0);
        let desc_rot = missile_model_rotation(
            WP_MAPMORTAR,
            glam::Vec3::ZERO,
            glam::Vec3::new(600.0, 0.0, 100.0),
            desc_vel,
            Some(&mortar_state),
            3000,
            None,
        );
        let desc_fwd = desc_rot * Vec3::X;
        assert!(
            (desc_fwd - et_to_bevy_normal(desc_vel)).length() < 1e-4,
            "descending mortar forward {desc_fwd:?} != {:?}",
            et_to_bevy_normal(desc_vel)
        );
        assert!(desc_fwd.y < -0.5, "descending mortar must point downward");

        // Near-zero velocity & delta fallback on mortar: uses valid angles or +Z up when unset.
        let zero_mortar = airborne_state(WP_MORTAR2_SET, 1000, glam::Vec3::ZERO, glam::Vec3::ZERO);
        let unset_rot = missile_model_rotation(
            WP_MORTAR2_SET,
            glam::Vec3::ZERO,
            glam::Vec3::ZERO,
            glam::Vec3::ZERO,
            Some(&zero_mortar),
            1000,
            None,
        );
        assert!(((unset_rot * Vec3::X) - Vec3::Y).length() < 1e-4);

        // 2. Rifle grenade flight and bounce: aligns on launch, curves with gravity, snaps on
        // bounce.
        let mut rg_state = RifleGrenadeDirState::default();
        let rg_launch = airborne_state(
            WP_M7,
            2000,
            glam::Vec3::ZERO,
            glam::Vec3::new(500.0, 0.0, 250.0),
        );
        let launch_vel = glam::Vec3::new(500.0, 0.0, 250.0);
        let launch_rot = missile_model_rotation(
            WP_M7,
            glam::Vec3::ZERO,
            glam::Vec3::ZERO,
            launch_vel,
            Some(&rg_launch),
            2000,
            Some(&mut rg_state),
        );
        assert!(((launch_rot * Vec3::X) - et_to_bevy_normal(launch_vel)).length() < 1e-4);

        // Mid-flight downward curve smoothly pitches below the launch angle.
        let fall_vel = glam::Vec3::new(500.0, 0.0, -350.0);
        let mid_rot = missile_model_rotation(
            WP_M7,
            glam::Vec3::ZERO,
            glam::Vec3::new(200.0, 0.0, 50.0),
            fall_vel,
            Some(&rg_launch),
            2200,
            Some(&mut rg_state),
        );
        let mid_fwd = mid_rot * Vec3::X;
        assert!(
            mid_fwd.y < (launch_rot * Vec3::X).y,
            "gravity must pitch rifle grenade nose downward"
        );

        // Bounce: new `pos.tr_time` snaps immediately to the reflected velocity direction.
        let bounce_vel = glam::Vec3::new(-200.0, 300.0, 180.0);
        let rg_bounce = airborne_state(WP_M7, 2500, glam::Vec3::new(300.0, 0.0, 10.0), bounce_vel);
        let bounce_rot = missile_model_rotation(
            WP_M7,
            glam::Vec3::ZERO,
            glam::Vec3::new(300.0, 0.0, 10.0),
            bounce_vel,
            Some(&rg_bounce),
            2500,
            Some(&mut rg_state),
        );
        assert!(
            ((bounce_rot * Vec3::X) - et_to_bevy_normal(bounce_vel)).length() < 1e-4,
            "bounce must snap rifle grenade orientation to reflected velocity"
        );

        // 3. Stationary planted dynamite and landmines keep their existing `model_rotation` path.
        let planted_angles = glam::Vec3::new(0.0, 135.0, 0.0);
        let mut dyno_state = EntityState {
            e_type: ET_MISSILE,
            weapon: WP_DYNAMITE,
            ..EntityState::default()
        };
        dyno_state.pos.tr_type = TrajectoryType::Stationary;
        let dyno_rot = missile_model_rotation(
            WP_DYNAMITE,
            planted_angles,
            glam::Vec3::new(10.0, 20.0, 0.0),
            glam::Vec3::ZERO,
            Some(&dyno_state),
            4000,
            None,
        );
        assert!(dyno_rot.angle_between(model_rotation(planted_angles)) < 1e-5);

        let mine_angles = glam::Vec3::new(270.0, 45.0, 0.0);
        let mut mine_state = EntityState {
            e_type: ET_MISSILE,
            weapon: WP_LANDMINE,
            ..EntityState::default()
        };
        mine_state.pos.tr_type = TrajectoryType::Stationary;
        let mine_rot = missile_model_rotation(
            WP_LANDMINE,
            mine_angles,
            glam::Vec3::new(10.0, 20.0, 0.0),
            glam::Vec3::ZERO,
            Some(&mine_state),
            4000,
            None,
        );
        assert!(mine_rot.angle_between(model_rotation(mine_angles)) < 1e-5);

        // 4. Stationary landmines with zero `angles_deg` (the real ET server state for both
        // thrown and `misc_landmine` entities) stand model `+X` straight up (`+Y` in Bevy),
        // matching `CG_Missile`'s `ent.axis[0][2] = 1` + `RotateAroundDirection(axis, s.time)`.
        let mut thrown_mine = EntityState {
            e_type: ET_MISSILE,
            weapon: WP_LANDMINE,
            time: 90,
            ..EntityState::default()
        };
        thrown_mine.pos.tr_type = TrajectoryType::Stationary;
        let thrown_rot = missile_model_rotation(
            WP_LANDMINE,
            glam::Vec3::ZERO,
            glam::Vec3::new(10.0, 20.0, 0.0),
            glam::Vec3::ZERO,
            Some(&thrown_mine),
            4000,
            None,
        );
        assert!(
            ((thrown_rot * Vec3::X) - Vec3::Y).length() < 1e-4,
            "stationary zero-angle landmine must point model +X straight up, got {:?}",
            thrown_rot * Vec3::X
        );

        // Map `misc_landmine` sends `pos.tr_delta = (0, 0, 1)` with zero `angles_deg`.
        let mut map_mine = thrown_mine;
        map_mine.pos.tr_delta = glam::Vec3::Z;
        let map_rot = missile_model_rotation(
            WP_LANDMINE,
            glam::Vec3::ZERO,
            glam::Vec3::ZERO,
            glam::Vec3::ZERO,
            Some(&map_mine),
            4000,
            None,
        );
        assert!(((map_rot * Vec3::X) - Vec3::Y).length() < 1e-4);

        // Airborne rocket with zero `angles_deg` aligns model `+X` along `pos.tr_delta`.
        let rocket_vel = glam::Vec3::new(0.0, 900.0, 0.0);
        let rocket_state = airborne_state(5, 1000, glam::Vec3::ZERO, rocket_vel);
        let rocket_rot = missile_model_rotation(
            5,
            glam::Vec3::ZERO,
            glam::Vec3::ZERO,
            rocket_vel,
            Some(&rocket_state),
            1200,
            None,
        );
        assert!(((rocket_rot * Vec3::X) - et_to_bevy_normal(rocket_vel)).length() < 1e-4);
    }

    #[test]
    fn r_dynamiclight_zero_preserves_dynamite_glow_while_suppressing_normal_dlights() {
        let render = vec![CGameRenderEvent::ScriptedLight {
            entity_num: 12,
            origin: glam::Vec3::new(10.0, 20.0, 30.0),
            color: [1.0, 0.8, 0.4],
            intensity: 0.9,
            radius: 250.0,
        }];
        let dynamite = vec![
            (55, glam::Vec3::new(100.0, 0.0, 0.0), 10_000), // armed -> red
            (56, glam::Vec3::new(200.0, 0.0, 0.0), 0),      // unarmed -> yellow
        ];
        let mut seen = HashMap::new();
        let mut out = Vec::new();

        // `r_dynamiclight 0`: suppresses ordinary scripted dlights, preserves both dynamite glows.
        collect_frame_lights(&render, &dynamite, &mut seen, 11_000, false, &mut out);
        assert_eq!(out.len(), 2);
        assert!(out.iter().all(|l| l.key < 0), "only dynamite lights remain");
        assert_eq!(out[0].color, [1.0, 0.0, 0.0]);
        assert_eq!(out[1].color, [1.0, 1.0, 0.0]);

        // `r_dynamiclight 1`: includes both ordinary scripted dlights and dynamite glows.
        collect_frame_lights(&render, &dynamite, &mut seen, 11_000, true, &mut out);
        assert_eq!(out.len(), 3);
        assert_eq!(out[0].key, 12);
    }

    #[test]
    fn missile_team_skins_and_disguised_satchel_exemption() {
        let satchel = WeaponFile {
            missile_axis_skin: Some("models/multiplayer/satchel/satchel_axis.skin".into()),
            missile_allied_skin: Some("models/multiplayer/satchel/satchel_allied.skin".into()),
            ..WeaponFile::default()
        };

        assert_eq!(
            missile_team_skin(CgTeam::Axis as i32, &satchel),
            Some("models/multiplayer/satchel/satchel_axis.skin")
        );
        assert_eq!(
            missile_team_skin(CgTeam::Allies as i32, &satchel),
            Some("models/multiplayer/satchel/satchel_allied.skin")
        );
        assert_eq!(missile_team_skin(CgTeam::Spectator as i32, &satchel), None);

        // `LiveVisual::matches` distinguishes missiles whose team skins differ.
        let axis_vis = LiveVisual::Missile {
            path: Some("satchel.md3".into()),
            skin: Some("satchel_axis.skin".into()),
            shader: None,
        };
        let allied_ref = LiveVisualRef::Missile {
            path: Some("satchel.md3"),
            skin: Some("satchel_allied.skin"),
            shader: None,
        };
        assert!(!axis_vis.matches(&allied_ref));

        // Disguised Covert Ops holding `WP_SATCHEL` keeps their true team skin in 3P, whereas
        // any other weapon flips to the disguised uniform team.
        let disguised = 1 << PW_OPS_DISGUISED;
        assert_eq!(
            held_weapon_skin_team(CgTeam::Allies, WP_SATCHEL, disguised),
            CgTeam::Allies as i32
        );
        assert_eq!(
            held_weapon_skin_team(CgTeam::Axis, WP_SATCHEL, disguised),
            CgTeam::Axis as i32
        );
        assert_eq!(
            held_weapon_skin_team(CgTeam::Allies, 10, disguised),
            CgTeam::Axis as i32
        );
        assert_eq!(
            held_weapon_skin_team(CgTeam::Axis, 10, disguised),
            CgTeam::Allies as i32
        );
    }

    #[test]
    fn dropped_item_stand_tag_spinning_and_modelindex2_weapon_rules() {
        // `tag_stand{frame}` resolution with fallback to `tag_stand`.
        assert_eq!(stand_tag_name(0), "tag_stand");
        assert_eq!(stand_tag_name(2), "tag_stand2");
        let stand_model = Md3Model {
            name: "stand".to_owned(),
            flags: 0,
            num_tags: 2,
            frames: vec![etgold_models::Md3Frame {
                mins: glam::Vec3::ZERO,
                maxs: glam::Vec3::ONE,
                local_origin: glam::Vec3::ZERO,
                radius: 1.0,
                name: String::new(),
            }],
            tag_names: vec!["tag_stand".to_owned(), "tag_stand2".to_owned()],
            tag_poses: vec![
                TagPose {
                    origin: glam::Vec3::new(1.0, 0.0, 0.0),
                    axis: glam::Mat3::IDENTITY,
                },
                TagPose {
                    origin: glam::Vec3::new(5.0, 0.0, 0.0),
                    axis: glam::Mat3::IDENTITY,
                },
            ],
            surfaces: Vec::new(),
        };
        let t0 = resolve_stand_tag(&stand_model, 0).expect("tag_stand");
        assert!((t0.origin.x - 1.0).abs() < 1e-4);
        let t2 = resolve_stand_tag(&stand_model, 2).expect("tag_stand2");
        assert!((t2.origin.x - 5.0).abs() < 1e-4);
        let fallback = resolve_stand_tag(&stand_model, 9).expect("fallback to tag_stand");
        assert!((fallback.origin.x - 1.0).abs() < 1e-4);

        // `ItemType::Weapon` with `modelindex2 != 0` overrides only the model path while
        // preserving 1.5x scale, stand placement, and `droppedAnglesHack`.
        let with_stand = WeaponFile {
            stand_model: Some("models/weapons2/mp40/mp40_stand.mdc".into()),
            pickup_model: Some("models/weapons2/mp40/ss_mp40.md3".into()),
            ..WeaponFile::default()
        };
        let mut spin_cache = None;
        let pres = resolve_item_presentation(
            ItemType::Weapon,
            Some("default.md3"),
            Some("models/custom/alt_mp40.md3"),
            Some(&with_stand),
            EF_SPINNING,
            ENTITYNUM_NONE,
            2,
            glam::Vec3::ZERO,
            1024,
            Some(&mut spin_cache),
        )
        .expect("weapon item");
        assert_eq!(pres.model, "models/custom/alt_mp40.md3");
        assert_eq!(pres.stand, Some("models/weapons2/mp40/mp40_stand.mdc"));
        assert_eq!(pres.stand_frame, 2);
        assert_eq!(pres.scale, Vec3::splat(1.5));
        assert!((pres.angles_deg.y - auto_angles_slow(1024).y).abs() < 1e-4);

        // Once landed (`ground_entity_num != ENTITYNUM_NONE`), tossed weapon keeps its last yaw.
        let landed = resolve_item_presentation(
            ItemType::Weapon,
            Some("default.md3"),
            Some("models/custom/alt_mp40.md3"),
            Some(&with_stand),
            EF_SPINNING,
            0,
            2,
            glam::Vec3::ZERO,
            2048,
            Some(&mut spin_cache),
        )
        .expect("landed weapon item");
        assert!((landed.angles_deg.y - auto_angles_slow(1024).y).abs() < 1e-4);

        // Standless weapon with `droppedAnglesHack` and `modelindex2 != 0` still gets +90 roll
        // and 1.5x scale.
        let hacked = WeaponFile {
            dropped_angles_hack: true,
            ..WeaponFile::default()
        };
        let flat = resolve_item_presentation(
            ItemType::Weapon,
            None,
            Some("models/custom/kar98.md3"),
            Some(&hacked),
            0,
            0,
            0,
            glam::Vec3::new(0.0, 45.0, 0.0),
            0,
            None,
        )
        .expect("standless weapon");
        assert_eq!(flat.model, "models/custom/kar98.md3");
        assert_eq!(flat.stand, None);
        assert_eq!(flat.scale, Vec3::splat(1.5));
        assert!((flat.angles_deg.z - 90.0).abs() < 1e-4);

        // Non-weapon `EF_SPINNING` item always rotates with `auto_angles_slow` at 1.0x scale.
        let spinning_item = resolve_item_presentation(
            ItemType::Team,
            Some("models/multiplayer/secretdocs/secretdocs.md3"),
            None,
            None,
            EF_SPINNING,
            0,
            0,
            glam::Vec3::ZERO,
            2048,
            None,
        )
        .expect("spinning objective");
        assert_eq!(spinning_item.scale, Vec3::ONE);
        assert!((spinning_item.angles_deg.y - auto_angles_slow(2048).y).abs() < 1e-4);
    }

    #[test]
    fn spectator_barrel_tracking_uses_ps_client_num_and_mounted_flashes_attach() {
        // #399: spectating a mounted MG42 / AA gunner (local_client_num != ps.client_num)
        // tracks `ps.viewangles` whenever `other_entity_num == ps.client_num && viewlocked != 0`.
        let lerp = glam::Vec3::new(0.0, 10.0, 0.0);
        let view = glam::Vec3::new(-5.0, 135.0, 0.0);
        assert_eq!(
            mounted_barrel_render_angles(ET_MG42_BARREL, 7, lerp, 7, 1, view),
            view,
            "spectated MG42 gunner must track ps.viewangles"
        );
        assert_eq!(
            mounted_barrel_render_angles(ET_AAGUN, 7, lerp, 7, 1, view),
            view,
            "spectated AA gunner must track ps.viewangles"
        );
        assert_eq!(
            mounted_barrel_render_angles(ET_MG42_BARREL, 7, lerp, 7, 0, view),
            lerp,
            "un-viewlocked barrel stays on lerpAngles"
        );
        assert_eq!(
            mounted_barrel_render_angles(ET_MG42_BARREL, 8, lerp, 7, 1, view),
            lerp,
            "other gunner's barrel stays on lerpAngles"
        );

        // #399: `ET_MG42_BARREL` attaches `mg42muzzleflash` + `MuzzleAnchor` at +40 forward
        // (scale 0.45 in 1P, 0.9 in 3P) owned by its gunner (or barrel when unmanned).
        let mg_1p = mounted_flash_spec(80, ET_MG42_BARREL, 0, 7, 0, 7, false).expect("1P MG42");
        assert_eq!((mg_1p.anchor_entity, mg_1p.shooter_entity), (7, 7));
        assert_eq!(mg_1p.local_pos_et, glam::Vec3::new(40.0, 0.0, 0.0));
        assert!((mg_1p.scale - 0.45).abs() < 1e-4);

        let mg_3p = mounted_flash_spec(80, ET_MG42_BARREL, 0, 7, 0, 2, false).expect("3P MG42");
        assert_eq!(mg_3p.anchor_entity, 7);
        assert!((mg_3p.scale - 0.9).abs() < 1e-4);

        let mg_unmanned =
            mounted_flash_spec(80, ET_MG42_BARREL, 0, -1, 0, 2, false).expect("unmanned MG42");
        assert_eq!(mg_unmanned.anchor_entity, 80);

        // 3P mounted tank gunner (`EF_MOUNTEDTANK`) attaches 0.85-scale flash + anchor, while
        // local 1P tank gunner uses `viewmodel.rs` instead.
        let tank_3p =
            mounted_flash_spec(4, ET_PLAYER, EF_MOUNTEDTANK, 0, 0, 2, false).expect("3P tank MG");
        assert_eq!(tank_3p.anchor_entity, 4);
        assert!((tank_3p.scale - 0.85).abs() < 1e-4);
        assert!(mounted_flash_spec(2, ET_PLAYER, EF_MOUNTEDTANK, 0, 0, 2, false).is_none());
        assert!(mounted_flash_spec(2, ET_PLAYER, EF_MOUNTEDTANK, 0, 0, 2, true).is_some());
        // AA gun: the flash follows the barrel that just fired (`modelindex2` already advanced).
        let aa = mounted_flash_spec(90, ET_AAGUN, 0, 7, 1, 2, false).expect("AA gun");
        assert_eq!(aa.local_pos_et, glam::Vec3::new(64.0, -20.0, 40.0));
        let aa = mounted_flash_spec(90, ET_AAGUN, 0, 7, 0, 2, false).expect("AA gun");
        assert_eq!(aa.local_pos_et, glam::Vec3::new(64.0, 20.0, 20.0));
    }

    #[test]
    fn mounted_gunners_clamp_behind_their_gun() {
        let gun = |number: i32, e_type: i32, gunner: i32| InterpolatedEntity {
            number,
            e_type,
            e_flags: 0,
            origin: glam::Vec3::new(100.0, 200.0, 64.0),
            angles: glam::Vec3::ZERO,
            velocity: glam::Vec3::ZERO,
            inline_model_index: None,
            model_index: 0,
            weapon: 0,
            client_num: 0,
            team_num: 0,
            teleported: false,
            state: EntityState {
                number,
                other_entity_num: gunner,
                ..EntityState::default()
            },
        };
        let ents = [gun(80, ET_MG42_BARREL, 7), gun(81, ET_AAGUN, 8)];
        let origin = glam::Vec3::new(50.0, 50.0, 24.0);
        let yaw90 = glam::Vec3::new(10.0, 90.0, 0.0);
        // `CG_Player`: 36 units behind the MG42 along the aim, keeping the player's height.
        let mg = mounted_gunner_origin(7, EF_MG42_ACTIVE, origin, yaw90, &ents);
        let fwd = angles_to_axis(yaw90).x_axis;
        let expected = glam::Vec3::new(100.0 - 36.0 * fwd.x, 200.0 - 36.0 * fwd.y, 24.0);
        assert!((mg - expected).length() < 1e-3, "{mg}");
        // 40 units behind the AA gun.
        let a = mounted_gunner_origin(8, EF_AAGUN_ACTIVE, origin, yaw90, &ents);
        let expected = glam::Vec3::new(100.0 - 40.0 * fwd.x, 200.0 - 40.0 * fwd.y, 24.0);
        assert!((a - expected).length() < 1e-3, "{a}");
        // Not mounted, on a tank, or no matching gun: networked origin.
        assert_eq!(mounted_gunner_origin(7, 0, origin, yaw90, &ents), origin);
        let tank = EF_MG42_ACTIVE | EF_MOUNTEDTANK;
        assert_eq!(mounted_gunner_origin(7, tank, origin, yaw90, &ents), origin);
        assert_eq!(mounted_gunner_origin(9, EF_MG42_ACTIVE, origin, yaw90, &ents), origin);
    }

    #[test]
    fn tank_bits_chain_follows_cg_attach_bits_to_tank() {
        let tags = TankBitsTags::fallback(false);
        let tank = (glam::Vec3::new(10.0, 20.0, 30.0), glam::Vec3::new(0.0, 90.0, 0.0));
        let tag_player = (glam::Vec3::new(0.0, 0.0, 50.0), glam::Mat3::IDENTITY);
        // Unmanned: the nest faces the tank's forward (+Y here) with a level gun.
        let aim_down = glam::Vec3::new(-30.0, 0.0, 0.0);
        let idle = tank_bits_poses(tank, tag_player, aim_down, false, &tags);
        let tank_fwd = angles_to_axis(tank.1).x_axis;
        assert!((idle.gun.1.x_axis - tank_fwd).length() < 1e-4);
        assert!((idle.base.0 - glam::Vec3::new(10.0, 20.0, 80.0)).length() < 1e-4);
        // Manned: the nest yaws to the gunner's world yaw and the gun pitches with the aim; the
        // flash sits on the gun's `tag_flash` along the aim.
        let aim = glam::Vec3::new(-20.0, 0.0, 0.0);
        let manned = tank_bits_poses(tank, tag_player, aim, true, &tags);
        let aim_fwd = angles_to_axis(aim).x_axis;
        assert!((manned.gun.1.x_axis - aim_fwd).length() < 1e-4, "{:?}", manned.gun.1);
        let flash = manned.gun.0 + aim_fwd * MOUNTED_MG42_FLASH_TAG_FALLBACK_ORIGIN.x;
        assert!((manned.flash.0 - flash).length() < 1e-3);
        // The gunner stands on `tag_playerpo` of the nest.
        let upper_axis = angles_to_axis(glam::Vec3::new(0.0, 0.0, 0.0));
        let expected_player = manned.upper.0 + upper_axis * MOUNTED_MG42_PLAYERPO_FALLBACK_ORIGIN;
        assert!((manned.player - expected_player).length() < 1e-3);
    }

    #[test]
    fn dropped_ammo_pack_with_density_2_uses_mod_model_0_shader() {
        // #395: `CG_Item` (`cg_ents.c:922-928`) applies `modModels[0]` to dropped `WP_AMMO`
        // pickups with `density == 2` when `modelindex2 == 0`.
        let mut ammo = WeaponFile::default();
        ammo.mod_models[0] = Some("models/multiplayer/ammopack/ammopack_2".to_owned());

        assert_eq!(
            dropped_item_custom_shader(ItemType::Weapon, WeaponId::AmmoPack, 0, 2, Some(&ammo)),
            Some("models/multiplayer/ammopack/ammopack_2")
        );
        assert_eq!(
            dropped_item_custom_shader(ItemType::Weapon, WeaponId::AmmoPack, 0, 1, Some(&ammo)),
            None
        );
        assert_eq!(
            dropped_item_custom_shader(ItemType::Weapon, WeaponId::AmmoPack, 5, 2, Some(&ammo)),
            None
        );
        assert_eq!(
            dropped_item_custom_shader(ItemType::Weapon, WeaponId::Medpack, 0, 2, Some(&ammo)),
            None
        );
    }

    #[test]
    fn beam_helpers_match_cg_beam_2_and_do_rail_core() {
        // `angles2` color tint (`0..=1` RGB), defaulting to white when unset.
        assert_eq!(beam_color_rgb(glam::Vec3::ZERO), [255, 255, 255]);
        assert_eq!(beam_color_rgb(glam::Vec3::ONE), [255, 255, 255]);
        assert_eq!(
            beam_color_rgb(glam::Vec3::new(0.5, 0.25, 1.0)),
            [128, 64, 255]
        );

        // Power-of-two UV tiling buckets for `ET_BEAM_2` (8-unit period) and `ET_BEAM` (256-unit).
        assert_eq!(beam_tile_u_bucket(8.0, 8.0), 1);
        assert_eq!(beam_tile_u_bucket(64.0, 8.0), 8);
        assert_eq!(beam_tile_u_bucket(200.0, 8.0), 32);
        assert_eq!(beam_tile_u_bucket(1024.0, 8.0), 64);
        assert_eq!(beam_tile_u_bucket(200.0, 256.0), 1);
        assert_eq!(beam_tile_u_bucket(512.0, 256.0), 2);

        // Crossed-quad ribbon mesh carries 4 outward-facing quads (16 verts, 24 indices) with
        // `ATTRIBUTE_COLOR` for shared `q3_enhanced.wgsl` pipelines.
        let mesh = beam_ribbon_mesh(16);
        assert_eq!(mesh.count_vertices(), 16);
        assert!(mesh.attribute(Mesh::ATTRIBUTE_COLOR).is_some());
        assert_eq!(mesh.indices().map(|i| i.len()), Some(24));
    }
}
