//! Bevy-free synthetic scene entities, configstring synthesis, animation resolution, and
//! built-in VFX/decal event generation for offline `--scene` captures (#43).
//!
//! All coordinates and angles remain strictly in **id Tech 3 Z-up** space (`+X` East, `+Y` North,
//! `+Z` Up). This module produces the exact `EntityState`, `InterpolatedEntity`, configstring
//! (`CS_PLAYERS`, `CS_MODELS`, `CS_SKINS`, `CS_CHARACTERS`), `CGameRenderEvent`, `CGameShotEvent`,
//! `CGameVfxEvent`, `CGameDecalEvent`, and `CGameLightEvent` records consumed by the live
//! client bridge, so offline prototypes render through the exact same pipeline as live play.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use etgold_models::LoadedCharacter;
use etgold_models::animscript::{
    ANIMFL_FIRINGANIM, AnimConditions, AnimScript, BodyPart, CharacterAnimations, EVENT_NAMES,
    MOVETYPE_NAMES, ScriptCommand, cond, event, movetype,
};
use etgold_net::{EntityState, MAX_GENTITIES, Trajectory, TrajectoryType};
use glam::Vec3;

use crate::bg_public::{
    EF_CROUCHING, EF_DEAD, EF_FIRING, EF_PRONE, EF_ZOOMING, ET_GAMEMODEL, ET_MISSILE, ET_PLAYER,
};
use crate::classes::{PlayerClass, Team, primary_weapons_for};
use crate::engine_api::{
    CGameDecalEvent, CGameLightEvent, CGameOutput, CGameRenderEvent, CGameShotEvent, CGameVfxEvent,
    DecalKind, ShotHand, VfxKind,
};
use crate::interp::InterpolatedEntity;
use crate::objectives::{
    CS_CHARACTERS, CS_MODELS, CS_PLAYERS, CS_SKINS, MAX_CHARACTERS, MAX_CS_SKINS, MAX_MODELS,
};
use crate::weapons::{WeaponId, weap_file_name};

/// Maximum synthetic `[[entity]]` entries allowed in one active shot (top-level + per-shot).
pub const MAX_SCENE_ENTITIES: usize = 128;
/// Maximum synthetic `kind = "player"` entries in one shot (slots `1..=63`; slot `0` is local).
pub const MAX_SCENE_PLAYERS: usize = 63;
/// Maximum synthetic `kind = "model"` entries in one shot.
pub const MAX_SCENE_MODELS: usize = 64;
/// Maximum synthetic `kind = "effect"` entries in one shot.
pub const MAX_SCENE_EFFECTS: usize = 64;
/// Maximum synthetic `kind = "effect"` triggers allowed within any 1-second (`1000 ms`) window.
pub const MAX_SCENE_EFFECTS_PER_SEC: usize = 32;
/// Maximum synthetic `kind = "dlight"` entries in one shot (matches `MAX_SCRIPTED_DLIGHTS`).
pub const MAX_SCENE_DLIGHTS: usize = 16;
/// Maximum byte length of a model, skin, character, player name, or effect identifier.
pub const MAX_ENTITY_PATH_LEN: usize = 256;
/// Minimum allowed uniform scale on `kind = "model"`.
pub const MIN_MODEL_SCALE: f32 = 0.01;
/// Maximum allowed uniform scale on `kind = "model"`.
pub const MAX_MODEL_SCALE: f32 = 100.0;
/// Minimum allowed radius on `kind = "dlight"`.
pub const MIN_DLIGHT_RADIUS: f32 = 1.0;
/// Maximum allowed radius on `kind = "dlight"`.
pub const MAX_DLIGHT_RADIUS: f32 = 4096.0;
/// Minimum allowed intensity multiplier on `kind = "dlight"`.
pub const MIN_DLIGHT_INTENSITY: f32 = 0.01;
/// Maximum allowed intensity multiplier on `kind = "dlight"`.
pub const MAX_DLIGHT_INTENSITY: f32 = 20.0;
/// Minimum allowed scale multiplier on `kind = "effect"`.
pub const MIN_EFFECT_SCALE: f32 = 0.05;
/// Maximum allowed scale multiplier on `kind = "effect"`.
pub const MAX_EFFECT_SCALE: f32 = 10.0;
/// Minimum allowed explicit radius on `kind = "effect"`.
pub const MIN_EFFECT_RADIUS: f32 = 1.0;
/// Maximum allowed explicit radius on `kind = "effect"`.
pub const MAX_EFFECT_RADIUS: f32 = 512.0;
/// Maximum allowed intensity multiplier on `[weather]`.
pub const MAX_WEATHER_INTENSITY: f32 = 2.0;

/// First client/entity slot assigned to synthetic players (`1..=63`; slot `0` stays local viewer).
pub const SYNTHETIC_PLAYER_BASE_ENTITY: i32 = 1;
/// First entity slot assigned to synthetic `kind = "model"` props.
pub const SYNTHETIC_MODEL_BASE_ENTITY: i32 = 64;
/// First entity slot assigned to synthetic continuous effect entities (smoke canisters, etc.).
pub const SYNTHETIC_EFFECT_BASE_ENTITY: i32 = 256;
/// First entity slot assigned to synthetic `kind = "dlight"` scripted lights.
pub const SYNTHETIC_DLIGHT_BASE_ENTITY: i32 = 512;
/// `ENTITYNUM_WORLD` (`MAX_GENTITIES - 2 = 1022`), used as `ground_entity_num` for grounded rigs.
const ENTITYNUM_WORLD: i32 = MAX_GENTITIES as i32 - 2;
/// Default Covert Ops smoke grenade `effect1Time` starting radius (units before `0.75` ratio).
const SMOKE_GRENADE_INITIAL_RAW_RADIUS: i32 = 160;
/// Peak Covert Ops smoke grenade `effect1Time` radius (`SMOKEBOMB_FINALRADIUS` scale).
const SMOKE_GRENADE_MAX_RAW_RADIUS: i32 = 320;

/// Scene-level precipitation override (`[weather] kind = "rain" | "snow" | "none"`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SceneWeatherKind {
    /// Disable map/atmosphere precipitation.
    None,
    /// Force ceiling-clipped rain streaks.
    Rain,
    /// Force ceiling-clipped snowfall.
    Snow,
}

impl SceneWeatherKind {
    /// Parses a `[weather] kind` string (case-insensitive).
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "none" | "off" | "clear" => Some(Self::None),
            "rain" => Some(Self::Rain),
            "snow" => Some(Self::Snow),
            _ => None,
        }
    }

    /// Canonical lowercase name for docs and serialization.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Rain => "rain",
            Self::Snow => "snow",
        }
    }
}

/// Validated `[weather]` scene override.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SceneWeather {
    /// Precipitation kind (`rain`, `snow`, or `none`).
    pub kind: SceneWeatherKind,
    /// Intensity multiplier (`0.0..=2.0`, default `1.0`; forced to `0.0` for `none`).
    pub intensity: f32,
}

/// Animation selector for a synthetic player's `legs` or `torso`: either a script/clip name or a
/// numeric animation index (`0..512`).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum SceneAnimRef {
    /// Animation clip name, movetype name (`idle`, `run`, `idlecr`, ...), or event alias
    /// (`firing`, `reload`, `death`, ...).
    Name(String),
    /// Explicit numeric animation index into the character's `CharacterAnimations` table.
    Index(u16),
}

/// Validated `[[entity]]` with `kind = "player"`.
#[derive(Debug, Clone, PartialEq)]
pub struct ScenePlayerEntity {
    /// Player team (`Axis`, `Allies`, or `Spectator`).
    pub team: Team,
    /// Player class (`Soldier`, `Medic`, `Engineer`, `FieldOps`, `CovertOps`).
    pub class: PlayerClass,
    /// Held weapon (`WeaponId`).
    pub weapon: WeaponId,
    /// World origin in ET Z-up coordinates.
    pub pos: Vec3,
    /// View/facing angles `[pitch, yaw, roll]` in degrees.
    pub angles: Vec3,
    /// Optional legs animation name or index.
    pub legs: Option<SceneAnimRef>,
    /// Optional torso animation name or index.
    pub torso: Option<SceneAnimRef>,
    /// Whether the player is firing (`EF_FIRING`, muzzle flash / flamethrower stream + light).
    pub firing: bool,
    /// Military rank (`0..=10`, controls 3D rank badge accessory).
    pub rank: u8,
    /// Crouching stance (`EF_CROUCHING`).
    pub crouch: bool,
    /// Prone stance (`EF_PRONE`).
    pub prone: bool,
    /// Dead state (`EF_DEAD`).
    pub dead: bool,
    /// Optional display name for `CS_PLAYERS`.
    pub name: Option<String>,
    /// Optional custom `.char` VFS path (installed into `CS_CHARACTERS`).
    pub character: Option<String>,
}

/// Validated `[[entity]]` with `kind = "model"`.
#[derive(Debug, Clone, PartialEq)]
pub struct SceneModelEntity {
    /// VFS model path (`.md3`, `.mdc`, `.mds`, etc.). Missing paths render the ERROR marker (#27).
    pub model: String,
    /// World origin in ET Z-up coordinates.
    pub pos: Vec3,
    /// Orientation `[pitch, yaw, roll]` in degrees.
    pub angles: Vec3,
    /// Uniform model scale (`0.01..=100.0`, default `1.0`).
    pub scale: f32,
    /// Optional custom `.skin` VFS path (installed into `CS_SKINS`).
    pub skin: Option<String>,
}

/// Validated `[[entity]]` with `kind = "effect"`.
#[derive(Debug, Clone, PartialEq)]
pub struct SceneEffectEntity {
    /// Loaded `.etgfx` effect name or built-in effect/event name.
    pub etgfx: String,
    /// World origin in ET Z-up coordinates.
    pub pos: Vec3,
    /// Trigger timestamp in milliseconds on the scene presentation clock (#42).
    pub at_ms: u64,
    /// Normalized ET Z-up normal / emission direction (default `+Z`).
    pub dir: Vec3,
    /// Effect scale / power multiplier (`0.05..=10.0`, default `1.0`).
    pub scale: f32,
    /// Optional explicit radius in world units (used by smoke/explosions when set).
    pub radius: Option<f32>,
}

/// Validated `[[entity]]` with `kind = "dlight"`.
#[derive(Debug, Clone, PartialEq)]
pub struct SceneDlightEntity {
    /// World origin in ET Z-up coordinates.
    pub pos: Vec3,
    /// Linear RGB color (`0.0..=1.0`).
    pub color: [f32; 3],
    /// Light cutoff radius in Quake units (`1.0..=4096.0`).
    pub radius: f32,
    /// Brightness multiplier (`0.01..=20.0`, default `1.0`).
    pub intensity: f32,
}

/// One validated synthetic scene entity (`[[entity]]`).
#[derive(Debug, Clone, PartialEq)]
pub enum SceneEntity {
    /// Synthetic third-person player (`ET_PLAYER` + `CS_PLAYERS`).
    Player(ScenePlayerEntity),
    /// Static/prop model (`ET_GAMEMODEL` + `CS_MODELS` + optional `CS_SKINS`).
    Model(SceneModelEntity),
    /// Timed `.etgfx` or built-in combat VFX/decal/smoke effect.
    Effect(SceneEffectEntity),
    /// Persistent dynamic point light (`CGameRenderEvent::ScriptedLight`).
    Dlight(SceneDlightEntity),
}

/// Built-in effect / event names accepted by `[[entity]] kind = "effect"` when no loaded `.etgfx`
/// effect has the same name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BuiltinSceneEffect {
    /// Hand grenade detonation (`scale = 1.0`, fireball + embers + scorch decal + combat light).
    ExplosionGrenade,
    /// Landmine detonation (`scale = 1.1`).
    ExplosionLandmine,
    /// Panzerfaust / Bazooka rocket detonation (`scale = 1.25`).
    ExplosionRocket,
    /// Satchel charge detonation (`scale = 1.5`).
    ExplosionSatchel,
    /// Dynamite detonation (`scale = 1.75`).
    ExplosionDynamite,
    /// Mortar / artillery detonation (`VfxKind::MortarBlast`, `scale = 2.0`).
    ExplosionMortar,
    /// Airstrike bomb detonation (`scale = 2.25`).
    ExplosionAirstrike,
    /// Covert Ops tactical smoke grenade (`ET_MISSILE` `WP_SMOKE_BOMB` + `ActiveSmokePlume`).
    SmokeGrenade,
    /// Axis red airstrike smoke marker canister (`ET_MISSILE` `WP_SMOKE_MARKER`, `TEAM_AXIS`).
    SmokeMarkerAxis,
    /// Allies blue airstrike smoke marker canister (`ET_MISSILE` `WP_SMOKE_MARKER`, `TEAM_ALLIES`).
    SmokeMarkerAllies,
    /// Non-occluding grey smoke puff (`EV_SMOKE` -> `VfxKind::SmokePlume`).
    SmokePuff,
    /// Firearm bullet impact (`VfxKind::ImpactSparks` + `DecalKind::BulletHole`, BSP surface-traced).
    BulletImpact,
    /// Pure metallic / electric spark shower (`EV_SPARKS`).
    Sparks,
    /// Stone/rubble debris burst (`EV_RUBBLE`).
    Debris,
    /// Flamethrower jet burst (`VfxKind::FlameStream` + dynamic light).
    Flame,
    /// Flesh blood puff + ground/surface blood splatter decal.
    Blood,
    /// Gibs burst (`VfxKind::Gibs`).
    Gibs,
    /// Water splash ring (`VfxKind::WaterSplash`).
    WaterSplash,
    /// Ejected brass shell casing (`VfxKind::BrassEject`).
    Brass,
    /// Health pickup presentation hook (`VfxKind::HealthPickup`, for `.etgfx` bindings).
    HealthPickup,
    /// Ammo pickup presentation hook (`VfxKind::AmmoPickup`, for `.etgfx` bindings).
    AmmoPickup,
}

impl BuiltinSceneEffect {
    /// Parses a built-in scene effect name (case-insensitive, `-` treated like `_`).
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        let normalized = raw.trim().to_ascii_lowercase().replace('-', "_");
        match normalized.as_str() {
            "explosion_grenade" | "grenade" | "explosion" => Some(Self::ExplosionGrenade),
            "explosion_landmine" | "landmine" => Some(Self::ExplosionLandmine),
            "explosion_rocket" | "explosion_panzerfaust" | "panzerfaust" | "rocket" => {
                Some(Self::ExplosionRocket)
            }
            "explosion_satchel" | "satchel" => Some(Self::ExplosionSatchel),
            "explosion_dynamite" | "dynamite" => Some(Self::ExplosionDynamite),
            "explosion_mortar" | "explosion_artillery" | "mortar" | "artillery" => {
                Some(Self::ExplosionMortar)
            }
            "explosion_airstrike" | "airstrike" => Some(Self::ExplosionAirstrike),
            "smoke_grenade" | "smoke_bomb" | "covert_smoke" => Some(Self::SmokeGrenade),
            "smoke_marker_axis" | "smoke_marker" => Some(Self::SmokeMarkerAxis),
            "smoke_marker_allies" => Some(Self::SmokeMarkerAllies),
            "smoke_puff" | "smoke" => Some(Self::SmokePuff),
            "bullet_impact" | "bullet" | "impact" => Some(Self::BulletImpact),
            "sparks" | "electric_sparks" => Some(Self::Sparks),
            "debris" | "rubble" => Some(Self::Debris),
            "flame" | "flame_stream" | "fire" => Some(Self::Flame),
            "blood" | "blood_impact" => Some(Self::Blood),
            "gibs" | "gib" => Some(Self::Gibs),
            "water_splash" | "splash" => Some(Self::WaterSplash),
            "brass" | "shell_casing" => Some(Self::Brass),
            "health_pickup" => Some(Self::HealthPickup),
            "ammo_pickup" => Some(Self::AmmoPickup),
            _ => None,
        }
    }

    /// Canonical snake_case effect name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ExplosionGrenade => "explosion_grenade",
            Self::ExplosionLandmine => "explosion_landmine",
            Self::ExplosionRocket => "explosion_rocket",
            Self::ExplosionSatchel => "explosion_satchel",
            Self::ExplosionDynamite => "explosion_dynamite",
            Self::ExplosionMortar => "explosion_mortar",
            Self::ExplosionAirstrike => "explosion_airstrike",
            Self::SmokeGrenade => "smoke_grenade",
            Self::SmokeMarkerAxis => "smoke_marker_axis",
            Self::SmokeMarkerAllies => "smoke_marker_allies",
            Self::SmokePuff => "smoke_puff",
            Self::BulletImpact => "bullet_impact",
            Self::Sparks => "sparks",
            Self::Debris => "debris",
            Self::Flame => "flame",
            Self::Blood => "blood",
            Self::Gibs => "gibs",
            Self::WaterSplash => "water_splash",
            Self::Brass => "brass",
            Self::HealthPickup => "health_pickup",
            Self::AmmoPickup => "ammo_pickup",
        }
    }

    /// Returns `true` when this built-in effect is represented as a continuous live `ET_MISSILE`
    /// entity (Covert Ops smoke grenade or airstrike smoke marker canister).
    #[must_use]
    pub const fn is_continuous_entity(self) -> bool {
        matches!(
            self,
            Self::SmokeGrenade | Self::SmokeMarkerAxis | Self::SmokeMarkerAllies
        )
    }
}

/// Parses a `team` string (`axis`, `allies`, or `spectator`, case-insensitive).
#[must_use]
pub fn parse_scene_team(raw: &str) -> Option<Team> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "axis" | "red" => Some(Team::Axis),
        "allies" | "allied" | "blue" => Some(Team::Allies),
        "spectator" | "spec" => Some(Team::Spectator),
        _ => None,
    }
}

/// Parses a `class` string (`soldier`, `medic`, `engineer`, `fieldops`, `covertops`,
/// case-insensitive).
#[must_use]
pub fn parse_scene_class(raw: &str) -> Option<PlayerClass> {
    match raw.trim().to_ascii_lowercase().replace('-', "_").as_str() {
        "soldier" => Some(PlayerClass::Soldier),
        "medic" => Some(PlayerClass::Medic),
        "engineer" | "eng" => Some(PlayerClass::Engineer),
        "fieldops" | "field_ops" | "fops" | "lt" | "lieutenant" => Some(PlayerClass::FieldOps),
        "covertops" | "covert_ops" | "cvops" | "covops" => Some(PlayerClass::CovertOps),
        _ => None,
    }
}

/// Default primary weapon for a `(team, class)` pair when `weapon` is omitted.
#[must_use]
pub fn default_weapon_for(team: Team, class: PlayerClass) -> WeaponId {
    if team == Team::Spectator || team == Team::Free {
        return WeaponId::None;
    }
    primary_weapons_for(team, class)
        .first()
        .copied()
        .unwrap_or(if team == Team::Axis {
            WeaponId::Mp40
        } else {
            WeaponId::Thompson
        })
}

/// Parses a `weapon` string (canonical lowercase names, common aliases, `WP_*` reference names,
/// or `.weap` file stems, case-insensitive).
#[must_use]
pub fn parse_scene_weapon(raw: &str) -> Option<WeaponId> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let normalized = trimmed.to_ascii_lowercase().replace(['-', ' '], "_");
    let alias = match normalized.as_str() {
        "none" => Some(WeaponId::None),
        "knife" => Some(WeaponId::Knife),
        "knife_kabar" | "kabar" => Some(WeaponId::KnifeKabar),
        "luger" => Some(WeaponId::Luger),
        "mp40" => Some(WeaponId::Mp40),
        "grenade" | "grenade_axis" | "grenade_launcher" => Some(WeaponId::GrenadeLauncher),
        "panzerfaust" | "panzer" => Some(WeaponId::Panzerfaust),
        "flamethrower" | "flame" => Some(WeaponId::Flamethrower),
        "colt" => Some(WeaponId::Colt),
        "thompson" => Some(WeaponId::Thompson),
        "grenade_allies" | "grenade_pineapple" | "pineapple" => Some(WeaponId::GrenadePineapple),
        "sten" => Some(WeaponId::Sten),
        "syringe" | "medic_syringe" | "medsyring" => Some(WeaponId::MedicSyringe),
        "ammo" | "ammo_pack" | "ammopack" => Some(WeaponId::AmmoPack),
        "artillery" | "arty" => Some(WeaponId::Artillery),
        "silencer" | "silenced_luger" => Some(WeaponId::SilencedLuger),
        "dynamite" => Some(WeaponId::Dynamite),
        "medkit" | "medpack" => Some(WeaponId::Medpack),
        "binoculars" | "binocs" => Some(WeaponId::Binoculars),
        "pliers" => Some(WeaponId::Pliers),
        "smoke_marker" | "smokemarker" => Some(WeaponId::SmokeMarker),
        "kar98" => Some(WeaponId::Kar98),
        "carbine" => Some(WeaponId::Carbine),
        "garand" => Some(WeaponId::Garand),
        "landmine" | "mine" => Some(WeaponId::Landmine),
        "satchel" => Some(WeaponId::Satchel),
        "satchel_det" | "satchel_detonator" => Some(WeaponId::SatchelDet),
        "smoke_bomb" | "smoke_grenade" | "smokebomb" | "smokegrenade" => {
            Some(WeaponId::SmokeGrenade)
        }
        "mg42" | "mobile_mg42" => Some(WeaponId::MobileMg42),
        "mg42_set" | "mobile_mg42_set" => Some(WeaponId::MobileMg42Set),
        "k43" => Some(WeaponId::K43),
        "fg42" => Some(WeaponId::Fg42),
        "mortar" => Some(WeaponId::Mortar),
        "mortar_set" => Some(WeaponId::MortarSet),
        "mortar2" => Some(WeaponId::Mortar2),
        "mortar2_set" => Some(WeaponId::Mortar2Set),
        "akimbo_colt" => Some(WeaponId::AkimboColt),
        "akimbo_luger" => Some(WeaponId::AkimboLuger),
        "akimbo_silenced_colt" | "akimbo_silencedcolt" => Some(WeaponId::AkimboSilencedColt),
        "akimbo_silenced_luger" | "akimbo_silencedluger" => Some(WeaponId::AkimboSilencedLuger),
        "gpg40" => Some(WeaponId::Gpg40),
        "m7" => Some(WeaponId::M7),
        "silenced_colt" => Some(WeaponId::SilencedColt),
        "garand_scope" | "garand_scoped" => Some(WeaponId::GarandScope),
        "k43_scope" | "k43_scoped" => Some(WeaponId::K43Scope),
        "fg42_scope" | "fg42_scoped" => Some(WeaponId::Fg42Scope),
        "adrenaline" | "medic_adrenaline" => Some(WeaponId::Adrenaline),
        "browning" | "mobile_browning" => Some(WeaponId::MobileBrowning),
        "browning_set" | "mobile_browning_set" => Some(WeaponId::MobileBrowningSet),
        "bazooka" => Some(WeaponId::Bazooka),
        "mp34" => Some(WeaponId::Mp34),
        _ => None,
    };
    if alias.is_some() {
        return alias;
    }
    for &id in WeaponId::ALL {
        if id.reference_name().eq_ignore_ascii_case(trimmed)
            || id.reference_name().eq_ignore_ascii_case(&normalized)
            || weap_file_name(id).is_some_and(|stem| stem.eq_ignore_ascii_case(&normalized))
        {
            return Some(id);
        }
    }
    None
}

/// Stock `.char` path for a `(team, class)` pair (`None` for spectators).
#[must_use]
pub const fn stock_character_path(team: Team, class: PlayerClass) -> Option<&'static str> {
    const ALLIES: [&str; 5] = [
        "characters/temperate/allied/soldier.char",
        "characters/temperate/allied/medic.char",
        "characters/temperate/allied/engineer.char",
        "characters/temperate/allied/fieldops.char",
        "characters/temperate/allied/cvops.char",
    ];
    const AXIS: [&str; 5] = [
        "characters/temperate/axis/soldier.char",
        "characters/temperate/axis/medic.char",
        "characters/temperate/axis/engineer.char",
        "characters/temperate/axis/fieldops.char",
        "characters/temperate/axis/cvops.char",
    ];
    match team {
        Team::Axis => Some(AXIS[class as usize]),
        Team::Allies => Some(ALLIES[class as usize]),
        Team::Spectator | Team::Free => None,
    }
}

fn command_anim_for_part(cmd: &ScriptCommand, part: BodyPart) -> Option<usize> {
    cmd.parts
        .iter()
        .flatten()
        .find(|p| p.body_part == part || p.body_part == BodyPart::Both)
        .map(|p| p.anim_index)
}

fn script_movetype_anim(
    script: &AnimScript,
    conds: &AnimConditions,
    mt: usize,
    part: BodyPart,
    client_num: i32,
) -> Option<usize> {
    // Prefer ALERT (2) combat stance (matching live play), then fall back to RELAXED (0).
    for ai_state in [2usize, 0usize] {
        if let Some(cmd) = script.script_animation(conds, ai_state, mt, client_num)
            && let Some(idx) = command_anim_for_part(cmd, part)
        {
            return Some(idx);
        }
    }
    None
}

fn script_event_anim(
    script: &AnimScript,
    conds: &AnimConditions,
    ev: usize,
    part: BodyPart,
) -> Option<usize> {
    let cmd = script.script_event(conds, ev, 0)?;
    command_anim_for_part(cmd, part)
}

fn resolve_movetype_alias(name: &str) -> Option<usize> {
    let upper = name.trim().to_ascii_uppercase();
    if let Some(idx) = MOVETYPE_NAMES
        .iter()
        .enumerate()
        .skip(1)
        .find_map(|(i, &n)| (n == upper).then_some(i))
    {
        return Some(idx);
    }
    match upper.as_str() {
        "STAND" | "STANDING" => Some(movetype::IDLE),
        "CROUCH" | "CROUCHING" | "CROUCH_IDLE" => Some(movetype::IDLECR),
        "PRONE_IDLE" => Some(movetype::IDLEPRONE),
        "SPRINT" | "RUNNING" => Some(movetype::RUN),
        "WALKING" => Some(movetype::WALK),
        "CROUCH_WALK" => Some(movetype::WALKCR),
        "SWIMMING" => Some(movetype::SWIM),
        _ => None,
    }
}

fn resolve_event_alias(name: &str, prone: bool) -> Option<usize> {
    let upper = name.trim().to_ascii_uppercase();
    if let Some(idx) = EVENT_NAMES.iter().position(|&n| n == upper) {
        return Some(idx);
    }
    match upper.as_str() {
        "FIRING" | "FIRE" | "ATTACK" | "SHOOT" => Some(if prone {
            event::FIREWEAPONPRONE
        } else {
            event::FIREWEAPON
        }),
        "RELOADING" => Some(if prone {
            event::RELOADPRONE
        } else {
            event::RELOAD
        }),
        "DIE" | "DYING" => Some(event::DEATH),
        "RAISE" => Some(if prone {
            // `EVENT_NAMES[19] == "RAISEWEAPONPRONE"`
            19
        } else {
            event::RAISEWEAPON
        }),
        _ => None,
    }
}

/// Resolves a player's `legs` or `torso` animation selector against a character's `.anim` table
/// and `.script` (`BG_AnimScriptAnimation` / `BG_AnimScriptEvent` / `BG_AnimationIndexForString`).
///
/// Returns `(animation_index, Option<warning>)`. Unknown names or out-of-range numeric indices
/// fall back cleanly to the character's stance-appropriate idle animation and return a diagnostic
/// warning for logging and `manifest.json`.
#[must_use]
pub fn resolve_character_anim_tables(
    animations: &CharacterAnimations,
    script: Option<&AnimScript>,
    part: BodyPart,
    selector: Option<&SceneAnimRef>,
    weapon: i32,
    e_flags: i32,
    client_num: i32,
) -> (i32, Option<String>) {
    let part_label = match part {
        BodyPart::Legs => "legs",
        BodyPart::Torso => "torso",
        BodyPart::Both => "both",
    };
    let prone = e_flags & EF_PRONE != 0;
    let mut conds = AnimConditions::default();
    conds.set(cond::WEAPON, weapon);
    if e_flags & EF_CROUCHING != 0 {
        conds.set(cond::CROUCHING, 1);
    }
    if e_flags & EF_FIRING != 0 {
        conds.set(cond::FIRING, 1);
    }
    if e_flags & EF_ZOOMING != 0 {
        conds.set_bit(cond::GEN_BITFLAG, 0);
    }

    let idle_mt = if e_flags & EF_DEAD != 0 {
        movetype::DEAD
    } else if prone {
        movetype::IDLEPRONE
    } else if e_flags & EF_CROUCHING != 0 {
        movetype::IDLECR
    } else {
        movetype::IDLE
    };
    let idle_idx = script
        .and_then(|s| script_movetype_anim(s, &conds, idle_mt, part, client_num))
        .unwrap_or(0) as i32;

    match selector {
        None => {
            if part == BodyPart::Torso
                && e_flags & EF_FIRING != 0
                && let Some(idx) = script
                    .and_then(|s| {
                        let ev = if prone {
                            event::FIREWEAPONPRONE
                        } else {
                            event::FIREWEAPON
                        };
                        script_event_anim(s, &conds, ev, BodyPart::Torso)
                    })
                    .or_else(|| {
                        animations
                            .animations
                            .iter()
                            .position(|a| a.flags & ANIMFL_FIRINGANIM != 0)
                    })
            {
                return (idx as i32, None);
            }
            (idle_idx, None)
        }
        Some(SceneAnimRef::Index(idx)) => {
            if usize::from(*idx) < animations.len() {
                (i32::from(*idx), None)
            } else {
                (
                    idle_idx,
                    Some(format!(
                        "synthetic player #{client_num}: unknown {part_label} animation index \
                         {idx} (character has {} animations); falling back to idle",
                        animations.len()
                    )),
                )
            }
        }
        Some(SceneAnimRef::Name(raw_name)) => {
            let name = raw_name.trim();
            // 1. Direct clip name in `.anim` (`BG_AnimationIndexForString`).
            if let Some(idx) = animations.index_of(name) {
                return (idx as i32, None);
            }
            // 2. Script movetype (`IDLE`, `IDLECR`, `RUN`, `PRONE`, `DEAD`, ...).
            if let Some(mt) = resolve_movetype_alias(name) {
                if let Some(idx) =
                    script.and_then(|s| script_movetype_anim(s, &conds, mt, part, client_num))
                {
                    return (idx as i32, None);
                }
                if let Some(idx) = animations
                    .animations
                    .iter()
                    .position(|a| (a.movetype & (1u32 << mt)) != 0)
                {
                    return (idx as i32, None);
                }
            }
            // 3. Script event (`FIREWEAPON`, `RELOAD`, `DEATH`, aliases `firing`/`fire`/`reload`).
            if let Some(ev) = resolve_event_alias(name, prone) {
                if let Some(idx) = script.and_then(|s| script_event_anim(s, &conds, ev, part)) {
                    return (idx as i32, None);
                }
                if matches!(ev, event::FIREWEAPON | event::FIREWEAPONPRONE)
                    && let Some(idx) = animations
                        .animations
                        .iter()
                        .position(|a| a.flags & ANIMFL_FIRINGANIM != 0)
                {
                    return (idx as i32, None);
                }
            }
            (
                idle_idx,
                Some(format!(
                    "synthetic player #{client_num}: unknown {part_label} animation '{name}'; \
                     falling back to idle"
                )),
            )
        }
    }
}

/// Convenience wrapper around [`resolve_character_anim_tables`] for a [`LoadedCharacter`].
#[must_use]
pub fn resolve_character_anim(
    character: &LoadedCharacter,
    part: BodyPart,
    selector: Option<&SceneAnimRef>,
    weapon: i32,
    e_flags: i32,
    client_num: i32,
) -> (i32, Option<String>) {
    resolve_character_anim_tables(
        &character.animations,
        character.script.as_ref(),
        part,
        selector,
        weapon,
        e_flags,
        client_num,
    )
}

/// Synthesized `ET_PLAYER` record ready for injection into `CGameRuntime` / `LiveFrame`.
#[derive(Debug, Clone, PartialEq)]
pub struct SyntheticPlayerRecord {
    /// Assigned client slot (`1..=63`).
    pub client_num: i32,
    /// Player team.
    pub team: Team,
    /// Player class.
    pub class: PlayerClass,
    /// Held weapon.
    pub weapon: WeaponId,
    /// Whether the player is firing.
    pub firing: bool,
    /// Optional custom `.char` override path.
    pub character_path: Option<String>,
    /// Requested legs animation selector (resolved against loaded `.char` at runtime).
    pub legs_ref: Option<SceneAnimRef>,
    /// Requested torso animation selector (resolved against loaded `.char` at runtime).
    pub torso_ref: Option<SceneAnimRef>,
    /// Interpolated entity state (`ET_PLAYER`).
    pub entity: InterpolatedEntity,
    /// Matching `CGameRenderEvent::EntitySync`.
    pub render_event: CGameRenderEvent,
}

/// Synthesized `ET_GAMEMODEL` prop record ready for injection into `CGameRuntime` / `LiveFrame`.
#[derive(Debug, Clone, PartialEq)]
pub struct SyntheticModelRecord {
    /// Assigned entity slot (`64..`).
    pub entity_num: i32,
    /// Requested VFS model path.
    pub model_path: String,
    /// Optional VFS `.skin` path.
    pub skin_path: Option<String>,
    /// Interpolated entity state (`ET_GAMEMODEL`).
    pub entity: InterpolatedEntity,
    /// Matching `CGameRenderEvent::EntitySync`.
    pub render_event: CGameRenderEvent,
}

/// Synthesized timed effect record (`kind = "effect"`).
#[derive(Debug, Clone, PartialEq)]
pub struct SyntheticTimedEffect {
    /// Assigned entity slot (`256..`) for continuous missile effects (smoke grenade / marker).
    pub entity_num: i32,
    /// Validated scene effect specification.
    pub spec: SceneEffectEntity,
    /// Matching built-in effect kind, if `spec.etgfx` names one.
    pub builtin: Option<BuiltinSceneEffect>,
}

/// Complete Bevy-free bundle of synthetic configstrings, entities, timed effects, and dynamic
/// lights built from a shot's `[[entity]]` list.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SyntheticSceneBundle {
    /// Synthesized Protocol 84 configstrings (`CS_PLAYERS`, `CS_MODELS`, `CS_SKINS`,
    /// `CS_CHARACTERS`).
    pub configstrings: BTreeMap<u16, String>,
    /// Synthetic player records (`ET_PLAYER`).
    pub players: Vec<SyntheticPlayerRecord>,
    /// Synthetic prop model records (`ET_GAMEMODEL`).
    pub models: Vec<SyntheticModelRecord>,
    /// Timed effects (`.etgfx` or built-in).
    pub effects: Vec<SyntheticTimedEffect>,
    /// Persistent dynamic light render events (`CGameRenderEvent::ScriptedLight`).
    pub dlights: Vec<CGameRenderEvent>,
}

fn sanitize_userinfo_value(raw: &str) -> String {
    raw.chars()
        .filter(|&c| c != '\\' && c != '"' && c != ';' && !c.is_control())
        .collect()
}

/// Builds the complete Bevy-free [`SyntheticSceneBundle`] (configstrings, `EntityState` /
/// `InterpolatedEntity`, `CGameRenderEvent::EntitySync`, `CGameRenderEvent::ScriptedLight`, and
/// timed effect descriptors) for `entities`.
#[must_use]
pub fn build_synthetic_scene(entities: &[SceneEntity]) -> SyntheticSceneBundle {
    let mut bundle = SyntheticSceneBundle::default();
    let mut next_player_slot = SYNTHETIC_PLAYER_BASE_ENTITY;
    let mut next_model_entity = SYNTHETIC_MODEL_BASE_ENTITY;
    let mut next_effect_entity = SYNTHETIC_EFFECT_BASE_ENTITY;
    let mut next_dlight_entity = SYNTHETIC_DLIGHT_BASE_ENTITY;

    let mut model_slots: BTreeMap<String, u16> = BTreeMap::new();
    let mut skin_slots: BTreeMap<String, u16> = BTreeMap::new();
    let mut char_slots: BTreeMap<String, u16> = BTreeMap::new();

    for entity in entities {
        match entity {
            SceneEntity::Player(p) => {
                if next_player_slot > MAX_SCENE_PLAYERS as i32 {
                    continue;
                }
                let client_num = next_player_slot;
                next_player_slot += 1;

                let char_slot = p.character.as_ref().and_then(|path| {
                    let key = path.to_ascii_lowercase();
                    if let Some(&slot) = char_slots.get(&key) {
                        return Some(slot);
                    }
                    let next = u16::try_from(char_slots.len()).ok()?;
                    if next >= MAX_CHARACTERS {
                        return None;
                    }
                    char_slots.insert(key, next);
                    bundle
                        .configstrings
                        .insert(CS_CHARACTERS + next, path.clone());
                    Some(next)
                });

                let display_name = p
                    .name
                    .as_deref()
                    .map(sanitize_userinfo_value)
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| format!("Synthetic{client_num}"));
                let mut player_cs = format!(
                    r"\n\{}\t\{}\c\{}\r\{}\w\{}",
                    display_name,
                    p.team as i32,
                    p.class as i32,
                    p.rank.min(10),
                    p.weapon.as_i32(),
                );
                if let Some(ch) = char_slot {
                    let _ = write!(player_cs, r"\ch\{ch}");
                }
                bundle
                    .configstrings
                    .insert(CS_PLAYERS + client_num as u16, player_cs);

                let mut e_flags = 0i32;
                if p.firing {
                    e_flags |= EF_FIRING;
                }
                if p.crouch {
                    e_flags |= EF_CROUCHING;
                }
                if p.prone {
                    e_flags |= EF_PRONE;
                }
                if p.dead {
                    e_flags |= EF_DEAD;
                }
                let legs_anim = match &p.legs {
                    Some(SceneAnimRef::Index(idx)) => i32::from(*idx),
                    _ => 0,
                };
                let torso_anim = match &p.torso {
                    Some(SceneAnimRef::Index(idx)) => i32::from(*idx),
                    _ => 0,
                };
                let state = EntityState {
                    number: client_num,
                    e_type: ET_PLAYER,
                    e_flags,
                    pos: Trajectory {
                        tr_type: TrajectoryType::Stationary,
                        tr_base: p.pos,
                        ..Trajectory::default()
                    },
                    apos: Trajectory {
                        tr_type: TrajectoryType::Stationary,
                        tr_base: p.angles,
                        ..Trajectory::default()
                    },
                    origin: p.pos,
                    angles: p.angles,
                    ground_entity_num: ENTITYNUM_WORLD,
                    client_num,
                    weapon: p.weapon.as_i32(),
                    legs_anim,
                    torso_anim,
                    team_num: p.team as i32,
                    ..EntityState::default()
                };
                let interp = InterpolatedEntity {
                    number: client_num,
                    e_type: ET_PLAYER,
                    e_flags,
                    origin: p.pos,
                    angles: p.angles,
                    velocity: Vec3::ZERO,
                    inline_model_index: None,
                    model_index: 0,
                    weapon: p.weapon.as_i32(),
                    client_num,
                    team_num: p.team as i32,
                    teleported: false,
                    state,
                };
                let render_event = CGameRenderEvent::EntitySync {
                    entity_num: client_num,
                    origin: p.pos,
                    angles_deg: p.angles,
                    inline_model: None,
                    model_path: None,
                    weapon: Some(p.weapon),
                    e_type: ET_PLAYER,
                };
                bundle.players.push(SyntheticPlayerRecord {
                    client_num,
                    team: p.team,
                    class: p.class,
                    weapon: p.weapon,
                    firing: p.firing,
                    character_path: p.character.clone(),
                    legs_ref: p.legs.clone(),
                    torso_ref: p.torso.clone(),
                    entity: interp,
                    render_event,
                });
            }
            SceneEntity::Model(m) => {
                let entity_num = next_model_entity;
                next_model_entity += 1;

                let model_index = {
                    let key = m.model.to_ascii_lowercase();
                    if let Some(&slot) = model_slots.get(&key) {
                        i32::from(slot)
                    } else {
                        let next = (model_slots.len() + 1) as u16;
                        if next < MAX_MODELS {
                            model_slots.insert(key, next);
                            bundle
                                .configstrings
                                .insert(CS_MODELS + next, m.model.clone());
                            i32::from(next)
                        } else {
                            0
                        }
                    }
                };
                let skin_index = m
                    .skin
                    .as_ref()
                    .and_then(|skin_path| {
                        let key = skin_path.to_ascii_lowercase();
                        if let Some(&slot) = skin_slots.get(&key) {
                            return Some(i32::from(slot));
                        }
                        let next = (skin_slots.len() + 1) as u16;
                        if next < MAX_CS_SKINS {
                            skin_slots.insert(key, next);
                            bundle
                                .configstrings
                                .insert(CS_SKINS + next, skin_path.clone());
                            Some(i32::from(next))
                        } else {
                            None
                        }
                    })
                    .unwrap_or(0);

                let scale_vec = Vec3::splat(m.scale);
                let state = EntityState {
                    number: entity_num,
                    e_type: ET_GAMEMODEL,
                    pos: Trajectory {
                        tr_type: TrajectoryType::Stationary,
                        tr_base: m.pos,
                        ..Trajectory::default()
                    },
                    apos: Trajectory {
                        tr_type: TrajectoryType::Stationary,
                        tr_base: m.angles,
                        ..Trajectory::default()
                    },
                    origin: m.pos,
                    angles: m.angles,
                    angles2: scale_vec,
                    modelindex: model_index,
                    modelindex2: skin_index,
                    ..EntityState::default()
                };
                let interp = InterpolatedEntity {
                    number: entity_num,
                    e_type: ET_GAMEMODEL,
                    e_flags: 0,
                    origin: m.pos,
                    angles: m.angles,
                    velocity: Vec3::ZERO,
                    inline_model_index: None,
                    model_index,
                    weapon: 0,
                    client_num: 0,
                    team_num: 0,
                    teleported: false,
                    state,
                };
                let render_event = CGameRenderEvent::EntitySync {
                    entity_num,
                    origin: m.pos,
                    angles_deg: m.angles,
                    inline_model: None,
                    model_path: Some(m.model.clone()),
                    weapon: None,
                    e_type: ET_GAMEMODEL,
                };
                bundle.models.push(SyntheticModelRecord {
                    entity_num,
                    model_path: m.model.clone(),
                    skin_path: m.skin.clone(),
                    entity: interp,
                    render_event,
                });
            }
            SceneEntity::Effect(eff) => {
                let entity_num = next_effect_entity;
                next_effect_entity += 1;
                bundle.effects.push(SyntheticTimedEffect {
                    entity_num,
                    builtin: BuiltinSceneEffect::parse(&eff.etgfx),
                    spec: eff.clone(),
                });
            }
            SceneEntity::Dlight(light) => {
                let entity_num = next_dlight_entity;
                next_dlight_entity += 1;
                bundle.dlights.push(CGameRenderEvent::ScriptedLight {
                    entity_num,
                    origin: light.pos,
                    color: light.color,
                    intensity: light.intensity,
                    radius: light.radius,
                });
            }
        }
    }

    bundle
}

/// Builds a [`CGameShotEvent`] matching live `EventDispatcher::fire_weapon` for a `firing = true`
/// synthetic player.
#[must_use]
pub fn build_synthetic_fire_shot(player: &SyntheticPlayerRecord) -> CGameShotEvent {
    CGameShotEvent {
        shooter_entity_num: player.client_num,
        weapon: player.weapon,
        hand: ShotHand::Main,
        e_flags: player.entity.e_flags,
        origin: player.entity.origin,
        last_shot: false,
        mounted: false,
    }
}

/// Builds the live-equivalent `ET_MISSILE` entity and `EntitySync` render event for a continuous
/// built-in effect (`smoke_grenade`, `smoke_marker_axis`, `smoke_marker_allies`) once
/// `clock_ms >= effect.spec.at_ms`.
#[must_use]
pub fn build_continuous_effect_entity(
    effect: &SyntheticTimedEffect,
    elapsed_since_fire_ms: u64,
) -> Option<(InterpolatedEntity, CGameRenderEvent)> {
    let builtin = effect.builtin?;
    let (weapon, team_num, effect1_time) = match builtin {
        BuiltinSceneEffect::SmokeGrenade => {
            let raw_radius = match effect.spec.radius {
                Some(r) => ((r / 0.75).round() as i32).clamp(24, 640),
                None => {
                    let growth = (elapsed_since_fire_ms / 16).min(
                        (SMOKE_GRENADE_MAX_RAW_RADIUS - SMOKE_GRENADE_INITIAL_RAW_RADIUS) as u64,
                    ) as i32;
                    let scaled = ((SMOKE_GRENADE_INITIAL_RAW_RADIUS + growth) as f32
                        * effect.spec.scale)
                        .round() as i32;
                    scaled.clamp(24, 640)
                }
            };
            (WeaponId::SmokeGrenade, Team::Allies as i32, raw_radius)
        }
        BuiltinSceneEffect::SmokeMarkerAxis => (WeaponId::SmokeMarker, Team::Axis as i32, 0),
        BuiltinSceneEffect::SmokeMarkerAllies => (WeaponId::SmokeMarker, Team::Allies as i32, 0),
        _ => return None,
    };

    let pos = effect.spec.pos;
    let state = EntityState {
        number: effect.entity_num,
        e_type: ET_MISSILE,
        pos: Trajectory {
            tr_type: TrajectoryType::Stationary,
            tr_base: pos,
            ..Trajectory::default()
        },
        origin: pos,
        weapon: weapon.as_i32(),
        team_num,
        effect1_time,
        ..EntityState::default()
    };
    let interp = InterpolatedEntity {
        number: effect.entity_num,
        e_type: ET_MISSILE,
        e_flags: 0,
        origin: pos,
        angles: Vec3::ZERO,
        velocity: Vec3::ZERO,
        inline_model_index: None,
        model_index: 0,
        weapon: weapon.as_i32(),
        client_num: 0,
        team_num,
        teleported: false,
        state,
    };
    let render_event = CGameRenderEvent::EntitySync {
        entity_num: effect.entity_num,
        origin: pos,
        angles_deg: Vec3::ZERO,
        inline_model: None,
        model_path: None,
        weapon: Some(weapon),
        e_type: ET_MISSILE,
    };
    Some((interp, render_event))
}

/// Emits the live-equivalent [`CGameVfxEvent`], [`CGameDecalEvent`], and [`CGameLightEvent`]
/// batch into `out` for a one-shot built-in scene effect, matching `EventDispatcher`.
pub fn emit_builtin_scene_effect(
    effect: BuiltinSceneEffect,
    spec: &SceneEffectEntity,
    out: &mut CGameOutput,
) {
    let origin = spec.pos;
    let normal = spec.dir.try_normalize().unwrap_or(Vec3::Z);
    let user_scale = spec.scale;

    let push_explosion =
        |out: &mut CGameOutput, kind: VfxKind, base_scale: f32, scorch_radius: f32| {
            let scale = match spec.radius {
                Some(r) => (r / 128.0).clamp(0.25, 4.0) * base_scale,
                None => base_scale * user_scale,
            };
            out.vfx.push(CGameVfxEvent {
                kind,
                origin,
                direction_or_end: normal,
                scale,
                color: [1.0, 0.65, 0.2, 1.0],
                duration_ms: 650,
            });
            out.decals.push(CGameDecalEvent {
                kind: DecalKind::BlastScorch,
                origin,
                normal,
                radius: spec
                    .radius
                    .map_or(scorch_radius * user_scale, |r| (r * 0.3).clamp(12.0, 96.0)),
            });
            out.lights.push(CGameLightEvent {
                origin,
                color: [1.0, 0.55, 0.18],
                radius: 380.0 * base_scale.min(1.5),
                duration_ms: 300,
            });
        };

    match effect {
        BuiltinSceneEffect::ExplosionGrenade => {
            push_explosion(out, VfxKind::Explosion, 1.0, 36.0);
        }
        BuiltinSceneEffect::ExplosionLandmine => {
            push_explosion(out, VfxKind::Explosion, 1.1, 36.0);
        }
        BuiltinSceneEffect::ExplosionRocket => {
            push_explosion(out, VfxKind::Explosion, 1.25, 36.0);
        }
        BuiltinSceneEffect::ExplosionSatchel => {
            push_explosion(out, VfxKind::Explosion, 1.5, 44.0);
        }
        BuiltinSceneEffect::ExplosionDynamite => {
            push_explosion(out, VfxKind::Explosion, 1.75, 48.0);
        }
        BuiltinSceneEffect::ExplosionMortar => {
            push_explosion(out, VfxKind::MortarBlast, 2.0, 48.0);
        }
        BuiltinSceneEffect::ExplosionAirstrike => {
            push_explosion(out, VfxKind::Explosion, 2.25, 56.0);
        }
        BuiltinSceneEffect::SmokeGrenade
        | BuiltinSceneEffect::SmokeMarkerAxis
        | BuiltinSceneEffect::SmokeMarkerAllies => {
            // Handled via `build_continuous_effect_entity` (`ET_MISSILE`).
        }
        BuiltinSceneEffect::SmokePuff => {
            out.vfx.push(CGameVfxEvent {
                kind: VfxKind::SmokePlume,
                origin,
                direction_or_end: normal,
                scale: spec
                    .radius
                    .map_or(2.0 * user_scale, |r| (r / 32.0).clamp(0.1, 16.0)),
                color: [0.75, 0.75, 0.75, 0.85],
                duration_ms: 3000,
            });
        }
        BuiltinSceneEffect::BulletImpact => {
            out.decals.push(CGameDecalEvent {
                kind: DecalKind::BulletHole,
                origin,
                normal,
                radius: 3.0 * user_scale,
            });
            out.vfx.push(CGameVfxEvent {
                kind: VfxKind::ImpactSparks,
                origin,
                direction_or_end: normal,
                scale: 0.8 * user_scale,
                color: [1.0, 0.85, 0.4, 1.0],
                duration_ms: 200,
            });
        }
        BuiltinSceneEffect::Sparks => {
            out.vfx.push(CGameVfxEvent {
                kind: VfxKind::ImpactSparks,
                origin,
                direction_or_end: normal,
                scale: user_scale,
                color: [1.0, 0.92, 0.65, 1.0],
                duration_ms: 250,
            });
        }
        BuiltinSceneEffect::Debris => {
            out.vfx.push(CGameVfxEvent {
                kind: VfxKind::ImpactSparks,
                origin,
                direction_or_end: normal,
                scale: user_scale,
                color: [0.55, 0.50, 0.45, 1.0],
                duration_ms: 400,
            });
        }
        BuiltinSceneEffect::Flame => {
            out.vfx.push(CGameVfxEvent {
                kind: VfxKind::FlameStream,
                origin,
                direction_or_end: normal,
                scale: 1.2 * user_scale,
                color: [1.0, 0.55, 0.15, 0.95],
                duration_ms: 350,
            });
            out.lights.push(CGameLightEvent {
                origin,
                color: [1.0, 0.55, 0.15],
                radius: 320.0,
                duration_ms: 350,
            });
        }
        BuiltinSceneEffect::Blood => {
            out.vfx.push(CGameVfxEvent {
                kind: VfxKind::BloodImpact,
                origin,
                direction_or_end: normal,
                scale: user_scale,
                color: [0.7, 0.05, 0.05, 0.95],
                duration_ms: 250,
            });
            out.decals.push(CGameDecalEvent {
                kind: DecalKind::BloodSplatter,
                origin,
                normal,
                radius: 8.0 * user_scale,
            });
        }
        BuiltinSceneEffect::Gibs => {
            out.vfx.push(CGameVfxEvent {
                kind: VfxKind::Gibs,
                origin,
                direction_or_end: normal,
                scale: user_scale,
                color: [0.65, 0.08, 0.08, 1.0],
                duration_ms: 500,
            });
        }
        BuiltinSceneEffect::WaterSplash => {
            out.vfx.push(CGameVfxEvent {
                kind: VfxKind::WaterSplash,
                origin,
                direction_or_end: normal,
                scale: user_scale,
                color: [0.85, 0.92, 1.0, 0.8],
                duration_ms: 400,
            });
        }
        BuiltinSceneEffect::Brass => {
            out.vfx.push(CGameVfxEvent {
                kind: VfxKind::BrassEject,
                origin,
                direction_or_end: normal,
                scale: user_scale,
                color: [0.95, 0.78, 0.35, 1.0],
                duration_ms: 450,
            });
        }
        BuiltinSceneEffect::HealthPickup => {
            out.vfx.push(CGameVfxEvent {
                kind: VfxKind::HealthPickup,
                origin,
                direction_or_end: Vec3::Z,
                scale: user_scale,
                color: [1.0, 1.0, 1.0, 1.0],
                duration_ms: 0,
            });
        }
        BuiltinSceneEffect::AmmoPickup => {
            out.vfx.push(CGameVfxEvent {
                kind: VfxKind::AmmoPickup,
                origin,
                direction_or_end: Vec3::Z,
                scale: user_scale,
                color: [1.0, 1.0, 1.0, 1.0],
                duration_ms: 0,
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::objectives::PlayerInfo;
    use etgold_models::animscript::{CharacterAnimation, ScriptAnimPart, ScriptItem};

    fn sample_animations_and_script() -> (CharacterAnimations, AnimScript) {
        let make_anim = |name: &str, flags: u32, mt_bit: u32| CharacterAnimation {
            name: name.to_owned(),
            mdx_index: 0,
            first_frame: 0,
            num_frames: 10,
            loop_frames: -1,
            frame_lerp: 50,
            initial_lerp: 50,
            move_speed: 0,
            anim_blend: 0,
            priority: 0,
            flags,
            movetype: mt_bit,
            duration: 550,
        };
        let anims = CharacterAnimations {
            mdx_paths: vec!["animations/human/base/body.mdx".to_owned()],
            animations: vec![
                make_anim("alert_idle_2h", 0, 1 << movetype::IDLE),
                make_anim("crouch_idle_2h", 0, 1 << movetype::IDLECR),
                make_anim("firing_2h", ANIMFL_FIRINGANIM, 0),
                make_anim("run_2h", 0, 1 << movetype::RUN),
                make_anim("both_death1", 0, 1 << movetype::DEAD),
            ],
        };
        let mut script_anims = vec![vec![Vec::new(); 29]; 4];
        script_anims[2][movetype::IDLE].push(ScriptItem {
            conditions: Vec::new(),
            commands: vec![ScriptCommand {
                parts: [
                    Some(ScriptAnimPart {
                        body_part: BodyPart::Both,
                        anim_index: 0,
                        duration: 500,
                    }),
                    None,
                ],
                sound: None,
            }],
        });
        script_anims[2][movetype::IDLECR].push(ScriptItem {
            conditions: Vec::new(),
            commands: vec![ScriptCommand {
                parts: [
                    Some(ScriptAnimPart {
                        body_part: BodyPart::Both,
                        anim_index: 1,
                        duration: 500,
                    }),
                    None,
                ],
                sound: None,
            }],
        });
        script_anims[2][movetype::RUN].push(ScriptItem {
            conditions: Vec::new(),
            commands: vec![ScriptCommand {
                parts: [
                    Some(ScriptAnimPart {
                        body_part: BodyPart::Legs,
                        anim_index: 3,
                        duration: 500,
                    }),
                    None,
                ],
                sound: None,
            }],
        });
        let mut events = vec![Vec::new(); 23];
        events[event::FIREWEAPON].push(ScriptItem {
            conditions: Vec::new(),
            commands: vec![ScriptCommand {
                parts: [
                    Some(ScriptAnimPart {
                        body_part: BodyPart::Torso,
                        anim_index: 2,
                        duration: 200,
                    }),
                    None,
                ],
                sound: None,
            }],
        });
        let script = AnimScript {
            anims: script_anims,
            canned: vec![Vec::new(); 29],
            events,
            defines: vec![Vec::new(); 24],
            warnings: Vec::new(),
        };
        (anims, script)
    }

    #[test]
    fn builds_exact_player_entity_state_configstrings_and_render_event() {
        let entities = vec![SceneEntity::Player(ScenePlayerEntity {
            team: Team::Allies,
            class: PlayerClass::Soldier,
            weapon: WeaponId::Flamethrower,
            pos: Vec3::new(1200.0, -540.0, 380.0),
            angles: Vec3::new(0.0, 135.0, 0.0),
            legs: Some(SceneAnimRef::Name("idle".to_owned())),
            torso: Some(SceneAnimRef::Name("firing".to_owned())),
            firing: true,
            rank: 4,
            crouch: false,
            prone: false,
            dead: false,
            name: Some("Hans".to_owned()),
            character: None,
        })];

        let bundle = build_synthetic_scene(&entities);
        assert_eq!(bundle.players.len(), 1);
        let p = &bundle.players[0];
        assert_eq!(p.client_num, 1);
        assert_eq!(p.entity.number, 1);
        assert_eq!(p.entity.e_type, ET_PLAYER);
        assert_eq!(p.entity.e_flags, EF_FIRING);
        assert_eq!(p.entity.origin, Vec3::new(1200.0, -540.0, 380.0));
        assert_eq!(p.entity.angles, Vec3::new(0.0, 135.0, 0.0));
        assert_eq!(p.entity.weapon, WeaponId::Flamethrower.as_i32());
        assert_eq!(p.entity.state.ground_entity_num, ENTITYNUM_WORLD);
        assert_eq!(
            p.render_event,
            CGameRenderEvent::EntitySync {
                entity_num: 1,
                origin: Vec3::new(1200.0, -540.0, 380.0),
                angles_deg: Vec3::new(0.0, 135.0, 0.0),
                inline_model: None,
                model_path: None,
                weapon: Some(WeaponId::Flamethrower),
                e_type: ET_PLAYER,
            }
        );

        let cs = bundle
            .configstrings
            .get(&(CS_PLAYERS + 1))
            .expect("CS_PLAYERS + 1 must be synthesized");
        let parsed = PlayerInfo::parse_configstring(1, cs).expect("valid player configstring");
        assert_eq!(parsed.clean_name, "Hans");
        assert_eq!(parsed.team, Team::Allies);
        assert_eq!(parsed.class, PlayerClass::Soldier);
        assert_eq!(parsed.weapon, WeaponId::Flamethrower);
        assert_eq!(parsed.rank, 4);

        let shot = build_synthetic_fire_shot(p);
        assert_eq!(shot.shooter_entity_num, 1);
        assert_eq!(shot.weapon, WeaponId::Flamethrower);
        assert_eq!(shot.hand, ShotHand::Main);
        assert_eq!(shot.e_flags, EF_FIRING);
    }

    #[test]
    fn builds_exact_model_dlight_and_effect_records() {
        let entities = vec![
            SceneEntity::Model(SceneModelEntity {
                model: "models/mapobjects/crate.md3".to_owned(),
                pos: Vec3::new(10.0, 20.0, 30.0),
                angles: Vec3::new(0.0, 90.0, 0.0),
                scale: 1.5,
                skin: Some("models/mapobjects/crate_snow.skin".to_owned()),
            }),
            SceneEntity::Dlight(SceneDlightEntity {
                pos: Vec3::new(50.0, 60.0, 70.0),
                color: [1.0, 0.6, 0.3],
                radius: 300.0,
                intensity: 1.25,
            }),
            SceneEntity::Effect(SceneEffectEntity {
                etgfx: "explosion_grenade".to_owned(),
                pos: Vec3::new(100.0, 200.0, 10.0),
                at_ms: 200,
                dir: Vec3::Z,
                scale: 1.0,
                radius: None,
            }),
            SceneEntity::Effect(SceneEffectEntity {
                etgfx: "smoke_grenade".to_owned(),
                pos: Vec3::new(120.0, 210.0, 10.0),
                at_ms: 300,
                dir: Vec3::Z,
                scale: 1.0,
                radius: None,
            }),
        ];

        let bundle = build_synthetic_scene(&entities);
        assert_eq!(bundle.models.len(), 1);
        let m = &bundle.models[0];
        assert_eq!(m.entity_num, SYNTHETIC_MODEL_BASE_ENTITY);
        assert_eq!(m.entity.e_type, ET_GAMEMODEL);
        assert_eq!(m.entity.state.modelindex, 1);
        assert_eq!(m.entity.state.modelindex2, 1);
        assert_eq!(m.entity.state.angles2, Vec3::splat(1.5));
        assert_eq!(
            bundle
                .configstrings
                .get(&(CS_MODELS + 1))
                .map(String::as_str),
            Some("models/mapobjects/crate.md3")
        );
        assert_eq!(
            bundle
                .configstrings
                .get(&(CS_SKINS + 1))
                .map(String::as_str),
            Some("models/mapobjects/crate_snow.skin")
        );
        assert_eq!(
            m.render_event,
            CGameRenderEvent::EntitySync {
                entity_num: SYNTHETIC_MODEL_BASE_ENTITY,
                origin: Vec3::new(10.0, 20.0, 30.0),
                angles_deg: Vec3::new(0.0, 90.0, 0.0),
                inline_model: None,
                model_path: Some("models/mapobjects/crate.md3".to_owned()),
                weapon: None,
                e_type: ET_GAMEMODEL,
            }
        );

        assert_eq!(bundle.dlights.len(), 1);
        assert_eq!(
            bundle.dlights[0],
            CGameRenderEvent::ScriptedLight {
                entity_num: SYNTHETIC_DLIGHT_BASE_ENTITY,
                origin: Vec3::new(50.0, 60.0, 70.0),
                color: [1.0, 0.6, 0.3],
                intensity: 1.25,
                radius: 300.0,
            }
        );

        assert_eq!(bundle.effects.len(), 2);
        let mut out = CGameOutput::new();
        emit_builtin_scene_effect(
            bundle.effects[0].builtin.expect("grenade builtin"),
            &bundle.effects[0].spec,
            &mut out,
        );
        assert_eq!(out.vfx.len(), 1);
        assert_eq!(out.vfx[0].kind, VfxKind::Explosion);
        assert_eq!(out.vfx[0].scale, 1.0);
        assert_eq!(out.decals.len(), 1);
        assert_eq!(out.decals[0].kind, DecalKind::BlastScorch);
        assert_eq!(out.lights.len(), 1);

        let (smoke_ent, smoke_sync) =
            build_continuous_effect_entity(&bundle.effects[1], 0).expect("smoke canister");
        assert_eq!(smoke_ent.e_type, ET_MISSILE);
        assert_eq!(smoke_ent.weapon, WeaponId::SmokeGrenade.as_i32());
        assert_eq!(
            smoke_ent.state.effect1_time,
            SMOKE_GRENADE_INITIAL_RAW_RADIUS
        );
        assert!(matches!(
            smoke_sync,
            CGameRenderEvent::EntitySync {
                e_type: ET_MISSILE,
                weapon: Some(WeaponId::SmokeGrenade),
                ..
            }
        ));
    }

    #[test]
    fn resolves_animation_names_indices_and_warns_on_unknown() {
        let (anims, script) = sample_animations_and_script();

        // Script movetype name (`idle`, `run`, `crouch`)
        assert_eq!(
            resolve_character_anim_tables(
                &anims,
                Some(&script),
                BodyPart::Legs,
                Some(&SceneAnimRef::Name("idle".to_owned())),
                WeaponId::Mp40.as_i32(),
                0,
                1,
            ),
            (0, None)
        );
        assert_eq!(
            resolve_character_anim_tables(
                &anims,
                Some(&script),
                BodyPart::Legs,
                Some(&SceneAnimRef::Name("run".to_owned())),
                WeaponId::Mp40.as_i32(),
                0,
                1,
            ),
            (3, None)
        );
        // Script event alias (`firing`)
        assert_eq!(
            resolve_character_anim_tables(
                &anims,
                Some(&script),
                BodyPart::Torso,
                Some(&SceneAnimRef::Name("firing".to_owned())),
                WeaponId::Flamethrower.as_i32(),
                EF_FIRING,
                1,
            ),
            (2, None)
        );
        // Direct `.anim` clip name
        assert_eq!(
            resolve_character_anim_tables(
                &anims,
                Some(&script),
                BodyPart::Legs,
                Some(&SceneAnimRef::Name("both_death1".to_owned())),
                WeaponId::Mp40.as_i32(),
                0,
                1,
            ),
            (4, None)
        );
        // Numeric index valid and out-of-range
        assert_eq!(
            resolve_character_anim_tables(
                &anims,
                Some(&script),
                BodyPart::Torso,
                Some(&SceneAnimRef::Index(2)),
                WeaponId::Mp40.as_i32(),
                0,
                1,
            ),
            (2, None)
        );
        let (fallback, warn_idx) = resolve_character_anim_tables(
            &anims,
            Some(&script),
            BodyPart::Torso,
            Some(&SceneAnimRef::Index(99)),
            WeaponId::Mp40.as_i32(),
            0,
            1,
        );
        assert_eq!(fallback, 0);
        assert!(warn_idx.expect("warning").contains("99"));

        // Unknown name falls back cleanly to crouch idle when crouched
        let (fallback_crouch, warn_name) = resolve_character_anim_tables(
            &anims,
            Some(&script),
            BodyPart::Legs,
            Some(&SceneAnimRef::Name("does_not_exist".to_owned())),
            WeaponId::Mp40.as_i32(),
            EF_CROUCHING,
            1,
        );
        assert_eq!(fallback_crouch, 1);
        assert!(warn_name.expect("warning").contains("does_not_exist"));
    }

    #[test]
    fn parses_all_teams_classes_and_weapons() {
        assert_eq!(parse_scene_team("axis"), Some(Team::Axis));
        assert_eq!(parse_scene_team("ALLIES"), Some(Team::Allies));
        assert_eq!(parse_scene_team("spectator"), Some(Team::Spectator));
        assert_eq!(parse_scene_team("bogus"), None);

        assert_eq!(parse_scene_class("soldier"), Some(PlayerClass::Soldier));
        assert_eq!(parse_scene_class("medic"), Some(PlayerClass::Medic));
        assert_eq!(parse_scene_class("engineer"), Some(PlayerClass::Engineer));
        assert_eq!(parse_scene_class("fieldops"), Some(PlayerClass::FieldOps));
        assert_eq!(parse_scene_class("covertops"), Some(PlayerClass::CovertOps));
        assert_eq!(parse_scene_class("sniper"), None);

        assert_eq!(
            parse_scene_weapon("flamethrower"),
            Some(WeaponId::Flamethrower)
        );
        assert_eq!(parse_scene_weapon("WP_MP40"), Some(WeaponId::Mp40));
        assert_eq!(parse_scene_weapon("thompson"), Some(WeaponId::Thompson));
        assert_eq!(
            parse_scene_weapon("panzerfaust"),
            Some(WeaponId::Panzerfaust)
        );
        assert_eq!(
            parse_scene_weapon("mobile_mg42"),
            Some(WeaponId::MobileMg42)
        );
        assert_eq!(parse_scene_weapon("laser_cannon"), None);

        for team in [Team::Axis, Team::Allies] {
            for class in PlayerClass::ALL {
                assert!(stock_character_path(team, class).is_some());
                assert_ne!(default_weapon_for(team, class), WeaponId::None);
            }
        }
        assert_eq!(
            stock_character_path(Team::Spectator, PlayerClass::Soldier),
            None
        );
    }
}
