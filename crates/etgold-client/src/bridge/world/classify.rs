//! Entity classification, character/item/landmine/cabinet/beam/airstrike resolution, and
//! configstring asset lookups.

use std::borrow::Cow;

use bevy::asset::RenderAssetUsages;
use bevy::mesh::{Indices, PrimitiveTopology};
use bevy::prelude::*;
use etgold_bsp::BspMap;
use etgold_cgame::entity_const::{
    EF_SPINNING, ET_AAGUN, ET_AIRSTRIKE_PLANE, ET_ALARMBOX, ET_BEAM, ET_BEAM_2, ET_CABINET_A,
    ET_CABINET_H, ET_CONSTRUCTIBLE, ET_CONSTRUCTIBLE_MARKER, ET_CORONA, ET_CORPSE, ET_EF_SPOTLIGHT,
    ET_EXPLOSIVE, ET_FIRE_COLUMN_SMOKE, ET_FLAMEBARREL, ET_FLAMETHROWER_CHUNK, ET_GAMEMODEL,
    ET_GENERAL, ET_ITEM, ET_MG42_BARREL, ET_MISSILE, ET_MOVER, ET_PLAYER, ET_PROP, ET_SMOKER,
    ET_TRAP, PW_OPS_CLASS_1, PW_OPS_DISGUISED, SOLID_BMODEL, STATE_UNDERCONSTRUCTION,
};
use etgold_cgame::objectives::{
    CS_CHARACTERS, CS_SHADERS, CS_SKINS, MAX_CHARACTERS, MAX_CS_SHADERS, MAX_CS_SKINS,
};
use etgold_cgame::{CGameRenderEvent, ItemType, Team as CgTeam, WeaponId};
use etgold_models::{Md3Model, TagTransform, WeaponFile};
use etgold_net::{ENTITYNUM_NONE, EntityState};

use super::spawn::LiveAssets;
use crate::bridge::ClientGameSession;
use crate::render::lighting::multiply_srgb_colors;
use crate::render::models::{ModelMaterial, Q3ModelAssetCtx, et_scale_to_bevy};
use crate::render::weapons::WeaponAssetCache;

/// Minimum Battle Sense skill level (`SK_BATTLE_SENSE`) required for trap-awareness enemy
/// landmine detection in W:ET (`CG_Missile`).
pub const BATTLE_SENSE_MINE_REVEAL_LEVEL: u8 = 4;
/// Proximity radius (Quake units) within which Battle Sense Level 4 reveals enemy landmines
/// (`distSquared > Square(256)` hides them).
pub const BATTLE_SENSE_MINE_REVEAL_DIST: f32 = 256.0;
/// `cgs.media.genericConstructionShader`: blueprint stage of brushes / models under
/// construction, the owner's view of their buried mine and trap-awareness mines.
pub const CONSTRUCTION_SHADER: &str = "textures/sfx/construction";
/// ET:Legacy default `airstrikePlane_axis` / `airstrikePlane_allies` worldspawn models.
const AIRSTRIKE_PLANE_MODELS: [&str; 2] = [
    "models/mapobjects/etl_plane/junker88.md3",
    "models/mapobjects/etl_plane/b-25.md3",
];
/// `NUM_FRAME_PROPELLER` / `TIME_FRAME_PROPELLER` of the airstrike plane.
pub(super) const PROPELLER_FRAMES: i32 = 10;
pub(super) const PROPELLER_FRAME_MS: i32 = 1000 / PROPELLER_FRAMES;
/// `CG_DrawMineMarkerFlag`: 20 frame flag loop at 20 fps.
pub(super) const MINE_FLAG_FRAMES: i32 = 20;
pub(super) const MINE_FLAG_FRAME_MS: i32 = 50;
/// `cgs.media.ropeShader`: `ET_BEAM` shader when `legsAnim == 1` (`CG_Beam`).
const BEAM_ROPE_SHADER: &str = "textures/props/cable_m01";
/// `cgs.media.railCoreShader`: default `ET_BEAM` shader (`CG_Beam`).
const BEAM_RAIL_CORE_SHADER: &str = "railCore";
/// `cgs.media.flamebarrel`.
pub(super) const FLAMEBARREL_MODEL: &str = "models/furniture/barrel/barrel_a.md3";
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

pub(super) const WP_DYNAMITE: i32 = WeaponId::Dynamite.as_i32();
pub(super) const WP_MAPMORTAR: i32 = WeaponId::MapMortar.as_i32();
pub(super) const WP_LANDMINE: i32 = WeaponId::Landmine.as_i32();
pub(super) const WP_SATCHEL: i32 = WeaponId::Satchel.as_i32();
pub(super) const WP_MORTAR: i32 = WeaponId::Mortar.as_i32();
pub(super) const WP_GPG40: i32 = WeaponId::Gpg40.as_i32();
pub(super) const WP_M7: i32 = WeaponId::M7.as_i32();
pub(super) const WP_MORTAR_SET: i32 = WeaponId::MortarSet.as_i32();
pub(super) const WP_MORTAR2: i32 = WeaponId::Mortar2.as_i32();
pub(super) const WP_MORTAR2_SET: i32 = WeaponId::Mortar2Set.as_i32();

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
/// allocate.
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
pub(super) fn character_file(axis: bool, class: usize) -> Option<&'static str> {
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
/// which keeps the player's true team skin in third person as in first person.
#[must_use]
pub fn held_weapon_skin_team(team: CgTeam, weapon: i32, powerups: i32) -> i32 {
    if weapon == WP_SATCHEL {
        return team as i32;
    }
    uniform_team(team, powerups)
}

/// Custom shader override for a dropped `ET_ITEM` (`CG_Item`, `cg_ents.c:912-929`):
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
/// `missileAxisSkin` for Axis and `missileAlliedSkin` for Allies.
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
/// `"tag_stand{frame}"` when `frame != 0`, otherwise `"tag_stand"`.
#[must_use]
pub fn stand_tag_name(frame: i32) -> Cow<'static, str> {
    if frame != 0 {
        Cow::Owned(format!("tag_stand{frame}"))
    } else {
        Cow::Borrowed("tag_stand")
    }
}

/// Resolves `"tag_stand{stand_frame}"` on `model`, falling back to `"tag_stand"` when
/// `stand_frame != 0` and the numbered tag is absent.
#[must_use]
pub fn resolve_stand_tag(model: &Md3Model, stand_frame: i32) -> Option<TagTransform> {
    let primary = stand_tag_name(stand_frame);
    model.interpolate_tag(&primary, 0, 0, 0.0).or_else(|| {
        (stand_frame != 0)
            .then(|| model.interpolate_tag("tag_stand", 0, 0, 0.0))
            .flatten()
    })
}

/// Resolved presentation of a dropped / spinning `ET_ITEM` (`CG_Item`, `cg_ents.c:823-934`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ItemPresentation<'a> {
    pub model: &'a str,
    pub stand: Option<&'a str>,
    pub stand_frame: i32,
    pub angles_deg: glam::Vec3,
    pub scale: Vec3,
}

/// Resolves model path, stand placement, `EF_SPINNING` yaw, `droppedAnglesHack` roll, and `1.5x`
/// weapon item scale for an `ET_ITEM` (`CG_Item`, `cg_ents.c:823-934`).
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

/// `cgs.gameCharacters[index]`: the `.char` of `CS_CHARACTERS + index`.
pub(super) fn game_character(session: &ClientGameSession, index: i32) -> Option<&str> {
    let index = u16::try_from(index).ok().filter(|i| *i < MAX_CHARACTERS)?;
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
pub(super) fn custom_player_character(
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
pub(super) fn game_model_skin(session: &ClientGameSession, index: i32) -> Option<&str> {
    let index = u16::try_from(index)
        .ok()
        .filter(|i| *i > 0 && *i < MAX_CS_SKINS)?;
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
        .filter(|&i| i > 0 && i < usize::from(MAX_CS_SHADERS))?;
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
pub(super) fn beam_shader_name<'a>(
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
pub(super) fn beam_color_rgb(angles2: glam::Vec3) -> [u8; 3] {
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
pub(super) fn beam_tile_u_bucket(len: f32, tile_period: f32) -> u16 {
    let raw = (len / tile_period.max(1.0)).clamp(1.0, 64.0);
    let pow2 = 1_u16 << (raw.log2().round() as u32).min(6);
    pow2.clamp(1, 64)
}

/// Crossed-quad unit beam mesh spanning `[-1, +1]` in width (`X` and `Z`) and `[-0.5, +0.5]` along
/// `Y`, emitting both front and back faces (`+Z`, `-Z`, `+X`, `-X`) with outward normals so Q3
/// shaders with default backface culling stay visible from every angle. UV matches
/// `RB_SurfaceRailCore` (`DoRailCore`): `u` runs `0..tile_u` along the beam length (`Y`) and `v`
/// runs `0..1` across the ribbon width.
pub(super) fn beam_ribbon_mesh(tile_u: u16) -> Mesh {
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
pub(super) fn tint_beam_material(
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
pub(super) fn airstrike_plane(bsp: Option<&BspMap>, axis: bool) -> (&str, glam::Vec3) {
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
/// (`CG_Cabinet`).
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
/// (`CG_Cabinet`): reads `onFireStart` / `onFireEnd` and handles the `-9999` infinite-stock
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

/// `player_capsule_material` cache key of `team`.
pub(super) const fn team_key(team: CgTeam) -> &'static str {
    match team {
        CgTeam::Axis => "axis",
        CgTeam::Allies => "allies",
        CgTeam::Spectator => "spectator",
        CgTeam::Free => "free",
    }
}

pub(super) fn team_color(team: CgTeam) -> Color {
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
pub(super) fn unpack_packed_rgb(packed: i32, default: [u8; 3]) -> [u8; 3] {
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
pub(super) fn character_fallback_team(char_path: &str) -> CgTeam {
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
pub(super) fn cs_model_ref(session: &ClientGameSession, index: i32) -> Option<&str> {
    (index > 0)
        .then(|| session.cgame.state.model_path(index as usize))
        .flatten()
        .filter(|p| is_renderable_model_path(p))
}

/// Single resolved visual representation for a non-constructible model or brush entity
/// (`CG_Mover` / `CG_Explosive` / `CG_General`).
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
/// drawable surface, cached per VFS in [`LiveAssets::model_available`].
pub(super) fn external_model_available(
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
/// `CG_Explosive` / `CG_General`).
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
