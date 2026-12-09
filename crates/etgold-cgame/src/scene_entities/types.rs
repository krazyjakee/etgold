use etgold_net::MAX_GENTITIES;
use glam::Vec3;

use crate::classes::{PlayerClass, Team, primary_weapons_for};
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
pub(super) const ENTITYNUM_WORLD: i32 = MAX_GENTITIES as i32 - 2;
/// Default Covert Ops smoke grenade `effect1Time` starting radius (units before `0.60` ratio).
pub(super) const SMOKE_GRENADE_INITIAL_RAW_RADIUS: i32 = 160;
/// Peak Covert Ops smoke grenade `effect1Time` radius (`SMOKEBOMB_FINALRADIUS = 640`).
pub(super) const SMOKE_GRENADE_MAX_RAW_RADIUS: i32 = 640;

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
    /// VFS model path (`.md3`, `.mdc`, `.mds`, etc.). Missing paths render the ERROR marker.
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
    /// Trigger timestamp in milliseconds on the scene presentation clock.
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
    /// Mortar detonation (`VfxKind::MortarBlast`, `scale = 1.9`).
    ExplosionMortar,
    /// Field Ops artillery barrage shell detonation (`VfxKind::Explosion`, `scale = 2.05`).
    ExplosionArtillery,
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
            "explosion_mortar" | "mortar" => Some(Self::ExplosionMortar),
            "explosion_artillery" | "artillery" => Some(Self::ExplosionArtillery),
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
            Self::ExplosionArtillery => "explosion_artillery",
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
    WeaponId::ALL.iter().copied().find(|&id| {
        id.reference_name().eq_ignore_ascii_case(trimmed)
            || id.reference_name().eq_ignore_ascii_case(&normalized)
            || weap_file_name(id).is_some_and(|stem| stem.eq_ignore_ascii_case(&normalized))
    })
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
