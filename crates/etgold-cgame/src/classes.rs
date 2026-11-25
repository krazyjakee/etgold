//! All 5 Wolfenstein: Enemy Territory classes, teams, primary weapon loadouts, skill/rank XP
//! thresholds (`0..11`), class charge bar computation, and class-specific HUD state for Issue #27.

use etgold_net::PlayerState;
use etgold_physics::{EntityFlags, PW_ADRENALINE};
use glam::Vec3;
use serde::{Deserialize, Serialize};

use crate::interp::InterpolatedEntity;
use crate::weapons::WeaponId;

/// Player team affiliation matching W:ET `team_t`.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[repr(u8)]
pub enum Team {
    /// Unassigned / free (`TEAM_FREE = 0`).
    Free = 0,
    /// Axis team (`TEAM_AXIS = 1`).
    Axis = 1,
    /// Allied team (`TEAM_ALLIES = 2`).
    Allies = 2,
    /// Spectator (`TEAM_SPECTATOR = 3`).
    #[default]
    Spectator = 3,
}

impl Team {
    /// Decode a wire team integer (`team_t`).
    #[must_use]
    pub const fn from_i32(v: i32) -> Self {
        match v {
            0 => Self::Free,
            1 => Self::Axis,
            2 => Self::Allies,
            _ => Self::Spectator,
        }
    }

    /// Return the opposing combat team (`Axis` ↔ `Allies`), or `None` for Spectator/Free.
    #[must_use]
    pub const fn enemy(self) -> Option<Self> {
        match self {
            Self::Axis => Some(Self::Allies),
            Self::Allies => Some(Self::Axis),
            Self::Free | Self::Spectator => None,
        }
    }

    /// Display name for UI and scoreboard headers.
    #[must_use]
    pub const fn display_name(self) -> &'static str {
        match self {
            Self::Free => "Free",
            Self::Axis => "Axis",
            Self::Allies => "Allies",
            Self::Spectator => "Spectator",
        }
    }
}

/// All 5 Wolfenstein: Enemy Territory player classes (`PC_*` in `bg_public.h`).
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[repr(u8)]
pub enum PlayerClass {
    /// Heavy weapons specialist (`PC_SOLDIER = 0`).
    #[default]
    Soldier = 0,
    /// Combat medic (`PC_MEDIC = 1`).
    Medic = 1,
    /// Construction & demolitions engineer (`PC_ENGINEER = 2`).
    Engineer = 2,
    /// Ammo & fire-support field ops (`PC_FIELDOPS = 3`).
    FieldOps = 3,
    /// Recon & sabotage covert ops (`PC_COVERTOPS = 4`).
    CovertOps = 4,
}

impl PlayerClass {
    /// All 5 playable classes in canonical W:ET order.
    pub const ALL: [Self; 5] = [
        Self::Soldier,
        Self::Medic,
        Self::Engineer,
        Self::FieldOps,
        Self::CovertOps,
    ];

    /// Decode a Protocol 84 class integer (`0..=4`).
    #[must_use]
    pub const fn from_i32(v: i32) -> Option<Self> {
        match v {
            0 => Some(Self::Soldier),
            1 => Some(Self::Medic),
            2 => Some(Self::Engineer),
            3 => Some(Self::FieldOps),
            4 => Some(Self::CovertOps),
            _ => None,
        }
    }

    /// Primary skill category governing this class's perks & charge bar reduction.
    #[must_use]
    pub const fn primary_skill(self) -> SkillCategory {
        match self {
            Self::Soldier => SkillCategory::HeavyWeapons,
            Self::Medic => SkillCategory::FirstAid,
            Self::Engineer => SkillCategory::ExplosivesAndConstruction,
            Self::FieldOps => SkillCategory::Signals,
            Self::CovertOps => SkillCategory::MilitaryIntelligence,
        }
    }

    /// Human-readable class name.
    #[must_use]
    pub const fn display_name(self) -> &'static str {
        match self {
            Self::Soldier => "Soldier",
            Self::Medic => "Medic",
            Self::Engineer => "Engineer",
            Self::FieldOps => "Field Ops",
            Self::CovertOps => "Covert Ops",
        }
    }
}

/// All 7 Wolfenstein: Enemy Territory skill tracks (`skillType_t`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[repr(usize)]
pub enum SkillCategory {
    /// Battle Sense (`SK_BATTLE_SENSE = 0`).
    BattleSense = 0,
    /// Engineering (`SK_EXPLOSIVES_AND_CONSTRUCTION = 1`).
    ExplosivesAndConstruction = 1,
    /// First Aid (`SK_FIRST_AID = 2`).
    FirstAid = 2,
    /// Signals (`SK_SIGNALS = 3`).
    Signals = 3,
    /// Light Weapons (`SK_LIGHT_WEAPONS = 4`).
    LightWeapons = 4,
    /// Heavy Weapons (`SK_HEAVY_WEAPONS = 5`).
    HeavyWeapons = 5,
    /// Covert Ops (`SK_MILITARY_INTELLIGENCE_AND_SCOPED_WEAPONS = 6`).
    MilitaryIntelligence = 6,
}

/// Total number of W:ET skill categories (`SK_NUM_SKILLS`).
pub const SK_NUM_SKILLS: usize = 7;

/// XP thresholds for skill levels 1..=4 in standard `etmain` (`skillLevels[NUM_SKILL_LEVELS]`).
pub const SKILL_XP_THRESHOLDS: [i32; 4] = [20, 50, 90, 140];

/// Compute skill level (`0..=4`) for a given skill XP total.
#[must_use]
pub const fn skill_level_for_xp(xp: i32) -> u8 {
    if xp >= SKILL_XP_THRESHOLDS[3] {
        4
    } else if xp >= SKILL_XP_THRESHOLDS[2] {
        3
    } else if xp >= SKILL_XP_THRESHOLDS[1] {
        2
    } else if xp >= SKILL_XP_THRESHOLDS[0] {
        1
    } else {
        0
    }
}

/// Number of military ranks in W:ET (`0..11`, i.e. ranks `0..=10`).
pub const NUM_RANKS: usize = 11;

/// Minimum total XP thresholds corresponding to W:ET ranks `0..11`.
///
/// Ranks 0..=10: Private -> Corporal -> Sergeant -> Lieutenant -> Captain -> Major ->
/// Colonel -> Brigadier General -> Major General -> Lieutenant General -> General.
pub const RANK_XP_THRESHOLDS: [i32; NUM_RANKS] = [0, 20, 50, 90, 140, 200, 270, 350, 440, 540, 650];

/// Compute military rank (`0..=10`) from total XP and earned skill stars.
#[must_use]
pub fn rank_for_xp(total_xp: i32) -> u8 {
    let mut rank = 0u8;
    for (idx, &threshold) in RANK_XP_THRESHOLDS.iter().enumerate() {
        if total_xp >= threshold {
            rank = idx as u8;
        }
    }
    rank
}

/// Localized military rank title for a `(team, rank)` pair (`0..=10`).
#[must_use]
pub const fn rank_title(team: Team, rank: u8) -> &'static str {
    const ALLIES_RANKS: [&str; NUM_RANKS] = [
        "Private",
        "Private First Class",
        "Corporal",
        "Sergeant",
        "Lieutenant",
        "Captain",
        "Major",
        "Colonel",
        "Brigadier General",
        "Major General",
        "General",
    ];
    const AXIS_RANKS: [&str; NUM_RANKS] = [
        "Schutze",
        "Oberschutze",
        "Gefreiter",
        "Feldwebel",
        "Leutnant",
        "Hauptmann",
        "Major",
        "Oberst",
        "Generalmajor",
        "Generalleutnant",
        "Generalfeldmarschall",
    ];
    let idx = if (rank as usize) < NUM_RANKS {
        rank as usize
    } else {
        NUM_RANKS - 1
    };
    match team {
        Team::Axis => AXIS_RANKS[idx],
        Team::Allies | Team::Free | Team::Spectator => ALLIES_RANKS[idx],
    }
}

/// Available primary weapons for a `(team, class)` pair in Limbo menu selection (`etmain`).
#[must_use]
pub const fn primary_weapons_for(team: Team, class: PlayerClass) -> &'static [WeaponId] {
    match (team, class) {
        (Team::Axis, PlayerClass::Soldier) => &[
            WeaponId::Mp40,
            WeaponId::MobileMg42,
            WeaponId::Flamethrower,
            WeaponId::Panzerfaust,
            WeaponId::Mortar,
        ],
        (Team::Allies, PlayerClass::Soldier) => &[
            WeaponId::Thompson,
            WeaponId::MobileMg42,
            WeaponId::Flamethrower,
            WeaponId::Panzerfaust,
            WeaponId::Mortar,
        ],
        (Team::Axis, PlayerClass::Medic) | (Team::Axis, PlayerClass::FieldOps) => &[WeaponId::Mp40],
        (Team::Allies, PlayerClass::Medic) | (Team::Allies, PlayerClass::FieldOps) => {
            &[WeaponId::Thompson]
        }
        (Team::Axis, PlayerClass::Engineer) => &[WeaponId::Mp40, WeaponId::Kar98],
        (Team::Allies, PlayerClass::Engineer) => &[WeaponId::Thompson, WeaponId::Carbine],
        (Team::Axis, PlayerClass::CovertOps) => &[WeaponId::Sten, WeaponId::Fg42, WeaponId::K43],
        (Team::Allies, PlayerClass::CovertOps) => {
            &[WeaponId::Sten, WeaponId::Fg42, WeaponId::Garand]
        }
        _ => &[],
    }
}

/// Default sidearm weapon for a `(team, class)` pair (accounting for Covert Ops silencer and
/// Light Weapons Lv4 Akimbo pistols).
#[must_use]
pub const fn sidearm_for(team: Team, class: PlayerClass, akimbo: bool) -> WeaponId {
    let silenced = matches!(class, PlayerClass::CovertOps);
    match (team, silenced, akimbo) {
        (Team::Axis, false, false) => WeaponId::Luger,
        (Team::Axis, false, true) => WeaponId::AkimboLuger,
        (Team::Axis, true, false) => WeaponId::SilencedLuger,
        (Team::Axis, true, true) => WeaponId::AkimboSilencedLuger,
        (_, false, false) => WeaponId::Colt,
        (_, false, true) => WeaponId::AkimboColt,
        (_, true, false) => WeaponId::SilencedColt,
        (_, true, true) => WeaponId::AkimboSilencedColt,
    }
}

/// Server-configurable base class recharge durations in milliseconds (`g_*ChargeTime` cvars).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClassChargeConfig {
    /// `g_soldierChargeTime` (default `20_000` ms).
    pub soldier_ms: i32,
    /// `g_medicChargeTime` (default `45_000` ms).
    pub medic_ms: i32,
    /// `g_engineerChargeTime` (default `30_000` ms).
    pub engineer_ms: i32,
    /// `g_LTChargeTime` (Field Ops, default `40_000` ms).
    pub fieldops_ms: i32,
    /// `g_covertopschargeTime` (default `30_000` ms).
    pub covertops_ms: i32,
}

impl Default for ClassChargeConfig {
    fn default() -> Self {
        Self {
            soldier_ms: 20_000,
            medic_ms: 45_000,
            engineer_ms: 30_000,
            fieldops_ms: 40_000,
            covertops_ms: 30_000,
        }
    }
}

/// Effective recharge time in milliseconds for `(class, primary_skill_level)` matching W:ET
/// skill bonuses (Heavy Weapons Lv1, Engineering Lv3, Signals Lv2, Covert Ops Lv2, First Aid Lv3).
#[must_use]
pub fn class_recharge_time_ms(
    class: PlayerClass,
    primary_skill_level: u8,
    config: &ClassChargeConfig,
) -> i32 {
    let base = match class {
        PlayerClass::Soldier => config.soldier_ms,
        PlayerClass::Medic => config.medic_ms,
        PlayerClass::Engineer => config.engineer_ms,
        PlayerClass::FieldOps => config.fieldops_ms,
        PlayerClass::CovertOps => config.covertops_ms,
    }
    .max(1000);

    let mult = match class {
        // Heavy Weapons Lv1+: 33% less charge time for Panzerfaust/Mortar/Flamer.
        PlayerClass::Soldier if primary_skill_level >= 1 => 0.67_f32,
        // First Aid Lv3+: 25% faster medpack/adrenaline recharge.
        PlayerClass::Medic if primary_skill_level >= 3 => 0.75_f32,
        // Engineering Lv3+: 33% less charge time for dynamite/mines/pliers.
        PlayerClass::Engineer if primary_skill_level >= 3 => 0.67_f32,
        // Signals Lv2+: 33% less charge time for airstrike/artillery.
        PlayerClass::FieldOps if primary_skill_level >= 2 => 0.67_f32,
        // Covert Ops Lv2+: 33% less charge time for satchel/smoke.
        PlayerClass::CovertOps if primary_skill_level >= 2 => 0.67_f32,
        _ => 1.0_f32,
    };

    ((base as f32) * mult).round() as i32
}

/// Compute normalized class power/charge bar fraction in `0.0..=1.0` from
/// `playerState_t.classWeaponTime`, `server_time_ms`, and `recharge_time_ms`.
#[must_use]
pub fn calculate_charge_fraction(
    class_weapon_time_ms: i32,
    server_time_ms: i32,
    recharge_time_ms: i32,
) -> f32 {
    if recharge_time_ms <= 0 {
        return 1.0;
    }
    let elapsed = server_time_ms - class_weapon_time_ms;
    (elapsed as f32 / recharge_time_ms as f32).clamp(0.0, 1.0)
}

// ---------------------------------------------------------------------------
// Class-Specific Client HUD State & UI Indicators
// ---------------------------------------------------------------------------

/// World-space indicator for a wounded teammate awaiting Medic revive.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DownedTeammateIcon {
    /// Downed teammate client slot.
    pub client_num: i32,
    /// World origin (Z-up) for floating syringe icon.
    pub origin: Vec3,
    /// Distance in Quake units from the local Medic.
    pub distance: f32,
}

/// Medic-specific HUD state (revive icons, adrenaline timer & FOV boost, medpack cooldown).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct MedicClassState {
    /// Downed teammates needing a syringe revive.
    pub downed_teammates: Vec<DownedTeammateIcon>,
    /// Remaining adrenaline duration in milliseconds (`0` if inactive).
    pub adrenaline_remaining_ms: i32,
    /// Dynamic FOV boost applied while adrenaline is active (degrees, `0.0..=10.0`).
    pub adrenaline_fov_boost_deg: f32,
    /// Estimated medpack cooldown in milliseconds until next medpack throw is ready.
    pub medpack_cooldown_ms: i32,
    /// Current class charge bar (`0.0..=1.0`).
    pub charge_fraction: f32,
}

/// Type of active Engineer pliers interaction (`serverCursorHint`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum EngineerActionKind {
    /// No active pliers objective interaction.
    #[default]
    None,
    /// Building a constructible objective (`HINT_CONSTRUCTIBLE`).
    Construct,
    /// Repairing a damaged vehicle / MG42 (`HINT_BUILD`).
    Repair,
    /// Arming friendly dynamite (`HINT_DYNAMITE`).
    ArmDynamite,
    /// Disarming enemy dynamite or landmine (`HINT_DISARM`).
    Disarm,
}

/// Active planted dynamite alert shown to Engineers & team HUD.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PlantedDynamiteAlert {
    /// Networked dynamite entity number.
    pub entity_num: i32,
    /// World origin (Z-up).
    pub origin: Vec3,
    /// Team that planted the dynamite.
    pub team: Team,
    /// Remaining fuse time in milliseconds (`0..=30_000`).
    pub remaining_ms: i32,
    /// `true` once armed with pliers.
    pub armed: bool,
}

/// Spotted landmine marker rendered on HUD / command map.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SpottedLandmineMarker {
    /// Networked landmine entity number.
    pub entity_num: i32,
    /// World origin (Z-up).
    pub origin: Vec3,
    /// Owning team.
    pub team: Team,
    /// `true` if armed.
    pub armed: bool,
}

/// Engineer-specific HUD state (construct/repair/disarm progress `0..=100`, dynamite & landmines).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct EngineerClassState {
    /// Active construct/repair/disarm progress percentage (`0..=100`).
    pub action_progress_pct: u8,
    /// Active pliers task type.
    pub action_kind: EngineerActionKind,
    /// Active planted dynamite countdown alerts.
    pub planted_dynamites: Vec<PlantedDynamiteAlert>,
    /// Spotted friendly or enemy landmine markers.
    pub spotted_landmines: Vec<SpottedLandmineMarker>,
    /// Current class charge bar (`0.0..=1.0`).
    pub charge_fraction: f32,
}

/// Type of Field Ops fire-support barrage.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum BarrageKind {
    /// Airstrike bombing run (triggered by smoke marker).
    Airstrike,
    /// Artillery shell barrage (triggered via binoculars).
    Artillery,
}

/// Active airstrike or artillery warning zone.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ActiveBarrageWarning {
    /// Source marker entity index.
    pub entity_num: i32,
    /// Target impact world origin (Z-up).
    pub origin: Vec3,
    /// Airstrike vs artillery.
    pub kind: BarrageKind,
    /// Estimated remaining duration in milliseconds.
    pub remaining_ms: i32,
}

/// Field Ops-specific HUD state (ammo pack charge, targeting mode, active barrage warnings).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct FieldOpsClassState {
    /// Normalized ammo pack / support charge bar (`0.0..=1.0`).
    pub ammo_pack_charge: f32,
    /// `true` when holding binoculars or smoke marker aiming a strike.
    pub targeting_active: bool,
    /// Optional last targeted world coordinate.
    pub targeting_origin: Option<Vec3>,
    /// Active airstrike and artillery barrage warnings.
    pub active_barrages: Vec<ActiveBarrageWarning>,
}

/// Covert Ops-specific HUD state (disguise status, active satchel, smoke grenade timer).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct CovertOpsClassState {
    /// `true` when wearing a stolen enemy uniform (`PW_OPS_DISGUISED`).
    pub disguised: bool,
    /// Enemy team being impersonated when disguised.
    pub disguised_team: Option<Team>,
    /// Spoofed enemy player name shown to enemies.
    pub spoofed_name: Option<String>,
    /// Spoofed rank (`0..=10`).
    pub disguised_rank: u8,
    /// Entity index of currently planted satchel charge, if any.
    pub active_satchel_entity: Option<i32>,
    /// World origin of planted satchel charge, if any.
    pub active_satchel_origin: Option<Vec3>,
    /// Remaining duration (ms) of active smoke grenade cloud.
    pub smoke_grenade_remaining_ms: i32,
    /// Current class charge bar (`0.0..=1.0`).
    pub charge_fraction: f32,
}

/// Soldier-specific HUD state (Mobile MG42 deploy/heat, Panzerfaust charge, Mortar angles).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SoldierClassState {
    /// `true` when Mobile MG42 bipod is deployed (`WP_MOBILE_MG42_SET`) or mounted.
    pub mg42_deployed: bool,
    /// Normalized MG42 barrel heat (`0.0..=1.0`).
    pub mg42_heat: f32,
    /// Normalized Panzerfaust / heavy weapon charge bar (`0.0..=1.0`).
    pub panzerfaust_charge: f32,
    /// `true` when 81mm Mortar is deployed (`WP_MORTAR_SET`).
    pub mortar_deployed: bool,
    /// Mortar barrel elevation angle in degrees (derived from view pitch).
    pub mortar_pitch_deg: f32,
    /// Mortar azimuth compass angle in degrees (`0.0..360.0`).
    pub mortar_yaw_deg: f32,
}

/// Tagged union of active class-specific HUD state for the local player.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum ClassSpecificState {
    /// Soldier HUD state.
    Soldier(SoldierClassState),
    /// Medic HUD state.
    Medic(MedicClassState),
    /// Engineer HUD state.
    Engineer(EngineerClassState),
    /// Field Ops HUD state.
    FieldOps(FieldOpsClassState),
    /// Covert Ops HUD state.
    CovertOps(CovertOpsClassState),
}

impl Default for ClassSpecificState {
    fn default() -> Self {
        Self::Soldier(SoldierClassState::default())
    }
}

/// W:ET `entityType_t` constants referenced by class HUD scanners.
pub mod entity_types {
    /// Living or downed player entity (`ET_PLAYER = 1`).
    pub const ET_PLAYER: i32 = 1;
    /// Missile / projectile / planted explosive (`ET_MISSILE = 3`).
    pub const ET_MISSILE: i32 = 3;
    /// Smoke / airstrike canister marker (`ET_SMOKER = 42`; `18` is `ET_TRAP`).
    pub const ET_SMOKER: i32 = 42;
    /// Entity flag: player downed waiting for Medic (`EF_DEAD = 0x1`).
    pub const EF_DEAD: i32 = 0x0000_0001;
    /// Powerup slot: Covert Ops disguised uniform (`PW_OPS_DISGUISED = 7`).
    pub const PW_OPS_DISGUISED: usize = 7;
    /// Cursor hint: pliers disarm (`HINT_DISARM = 39`).
    pub const HINT_DISARM: i32 = 39;
    /// Cursor hint: build/repair (`HINT_BUILD = 38`).
    pub const HINT_BUILD: i32 = 38;
    /// Cursor hint: constructible (`HINT_CONSTRUCTIBLE = 42`).
    pub const HINT_CONSTRUCTIBLE: i32 = 42;
    /// Cursor hint: dynamite (`HINT_DYNAMITE = 41`).
    pub const HINT_DYNAMITE: i32 = 41;
}

/// Parameters for refreshing [`ClassSpecificState`] from the current frame's snapshot.
pub struct ClassStateUpdate<'a> {
    /// Local player's active class.
    pub class: PlayerClass,
    /// Local player's team.
    pub team: Team,
    /// Local player's skill level (`0..=4`) in their primary class skill.
    pub primary_skill_level: u8,
    /// Optional spoofed enemy name (Covert Ops disguise from `CS_PLAYERS`).
    pub disguised_name: Option<&'a str>,
    /// Spoofed enemy rank.
    pub disguised_rank: u8,
    /// Predicted or authoritative local [`PlayerState`].
    pub ps: &'a PlayerState,
    /// Interpolated visible entities in the snapshot.
    pub entities: &'a [InterpolatedEntity],
    /// Current server timestamp in milliseconds.
    pub server_time_ms: i32,
    /// Server class charge duration config.
    pub charge_config: &'a ClassChargeConfig,
}

impl ClassSpecificState {
    /// Recompute class-specific client HUD state from the latest snapshot & predicted player state.
    #[must_use]
    pub fn build_from_frame(ctx: &ClassStateUpdate<'_>) -> Self {
        let mut state = Self::default();
        state.update_from_frame(ctx);
        state
    }

    /// Update class-specific client HUD state in place, clearing and reusing existing `Vec`
    /// capacities (`downed_teammates`, `planted_dynamites`, `spotted_landmines`,
    /// `active_barrages`) when the active class has not changed.
    pub fn update_from_frame(&mut self, ctx: &ClassStateUpdate<'_>) {
        let recharge_ms =
            class_recharge_time_ms(ctx.class, ctx.primary_skill_level, ctx.charge_config);
        let charge_fraction =
            calculate_charge_fraction(ctx.ps.class_weapon_time, ctx.server_time_ms, recharge_ms);

        match ctx.class {
            PlayerClass::Soldier => {
                let active_weapon = WeaponId::from_i32(ctx.ps.weapon).unwrap_or(WeaponId::None);
                let mg42_deployed = active_weapon == WeaponId::MobileMg42Set
                    || (ctx.ps.e_flags as u32 & EntityFlags::MG42_ACTIVE.bits()) != 0;
                let mortar_deployed = active_weapon == WeaponId::MortarSet;
                let mortar_pitch_deg = (-ctx.ps.viewangles.x).clamp(0.0, 90.0);
                let mortar_yaw_deg = ctx.ps.viewangles.y.rem_euclid(360.0);
                *self = Self::Soldier(SoldierClassState {
                    mg42_deployed,
                    mg42_heat: (ctx.ps.cur_weap_heat.clamp(0, 255) as f32) / 255.0,
                    panzerfaust_charge: charge_fraction,
                    mortar_deployed,
                    mortar_pitch_deg,
                    mortar_yaw_deg,
                });
            }
            PlayerClass::Medic => {
                if !matches!(self, Self::Medic(_)) {
                    *self = Self::Medic(MedicClassState::default());
                }
                let Self::Medic(state) = self else {
                    unreachable!();
                };
                state.downed_teammates.clear();
                for ent in ctx.entities {
                    if ent.e_type == entity_types::ET_PLAYER
                        && ent.client_num != ctx.ps.client_num
                        && (ent.e_flags & entity_types::EF_DEAD) != 0
                        && Team::from_i32(ent.team_num) == ctx.team
                    {
                        state.downed_teammates.push(DownedTeammateIcon {
                            client_num: ent.client_num,
                            origin: ent.origin,
                            distance: ent.origin.distance(ctx.ps.origin),
                        });
                    }
                }
                let adren_end = ctx.ps.powerups[PW_ADRENALINE];
                let adrenaline_remaining_ms = (adren_end - ctx.server_time_ms).max(0);
                let adrenaline_fov_boost_deg = if adrenaline_remaining_ms > 0 {
                    6.0
                } else {
                    0.0
                };
                // Medpack costs 25% of Medic charge bar.
                let needed = (0.25_f32 - charge_fraction).max(0.0);
                let medpack_cooldown_ms = (needed * recharge_ms as f32).round() as i32;

                state.adrenaline_remaining_ms = adrenaline_remaining_ms;
                state.adrenaline_fov_boost_deg = adrenaline_fov_boost_deg;
                state.medpack_cooldown_ms = medpack_cooldown_ms;
                state.charge_fraction = charge_fraction;
            }
            PlayerClass::Engineer => {
                let action_kind = match ctx.ps.server_cursor_hint {
                    entity_types::HINT_CONSTRUCTIBLE => EngineerActionKind::Construct,
                    entity_types::HINT_BUILD => EngineerActionKind::Repair,
                    entity_types::HINT_DYNAMITE => EngineerActionKind::ArmDynamite,
                    entity_types::HINT_DISARM => EngineerActionKind::Disarm,
                    _ => EngineerActionKind::None,
                };
                let action_progress_pct = if action_kind == EngineerActionKind::None {
                    0
                } else {
                    (((ctx.ps.server_cursor_hint_val.clamp(0, 255) as f32) / 255.0) * 100.0).round()
                        as u8
                };

                if !matches!(self, Self::Engineer(_)) {
                    *self = Self::Engineer(EngineerClassState::default());
                }
                let Self::Engineer(state) = self else {
                    unreachable!();
                };
                state.planted_dynamites.clear();
                state.spotted_landmines.clear();
                for ent in ctx.entities {
                    if ent.e_type != entity_types::ET_MISSILE {
                        continue;
                    }
                    if ent.weapon == WeaponId::Dynamite.as_i32() {
                        let armed = ent.state.team_num > 0 && ent.state.effect1_time > 0;
                        let remaining_ms = if armed {
                            (ent.state.effect1_time + 30_000 - ctx.server_time_ms).clamp(0, 30_000)
                        } else {
                            30_000
                        };
                        state.planted_dynamites.push(PlantedDynamiteAlert {
                            entity_num: ent.number,
                            origin: ent.origin,
                            team: Team::from_i32(ent.team_num),
                            remaining_ms,
                            armed,
                        });
                    } else if ent.weapon == WeaponId::Landmine.as_i32() {
                        state.spotted_landmines.push(SpottedLandmineMarker {
                            entity_num: ent.number,
                            origin: ent.origin,
                            team: Team::from_i32(ent.team_num),
                            armed: ent.state.effect1_time > 0,
                        });
                    }
                }

                state.action_progress_pct = action_progress_pct;
                state.action_kind = action_kind;
                state.charge_fraction = charge_fraction;
            }
            PlayerClass::FieldOps => {
                let active_weapon = WeaponId::from_i32(ctx.ps.weapon).unwrap_or(WeaponId::None);
                let targeting_active =
                    matches!(active_weapon, WeaponId::Binoculars | WeaponId::SmokeMarker);

                if !matches!(self, Self::FieldOps(_)) {
                    *self = Self::FieldOps(FieldOpsClassState::default());
                }
                let Self::FieldOps(state) = self else {
                    unreachable!();
                };
                state.active_barrages.clear();
                for ent in ctx.entities {
                    if ent.weapon == WeaponId::SmokeMarker.as_i32()
                        || ent.e_type == entity_types::ET_SMOKER
                    {
                        let remaining_ms =
                            (ent.state.time + 6_000 - ctx.server_time_ms).clamp(0, 6_000);
                        state.active_barrages.push(ActiveBarrageWarning {
                            entity_num: ent.number,
                            origin: ent.origin,
                            kind: BarrageKind::Airstrike,
                            remaining_ms,
                        });
                    } else if ent.weapon == WeaponId::Artillery.as_i32() {
                        let remaining_ms =
                            (ent.state.time + 8_000 - ctx.server_time_ms).clamp(0, 8_000);
                        state.active_barrages.push(ActiveBarrageWarning {
                            entity_num: ent.number,
                            origin: ent.origin,
                            kind: BarrageKind::Artillery,
                            remaining_ms,
                        });
                    }
                }
                state.ammo_pack_charge = charge_fraction;
                state.targeting_active = targeting_active;
                state.targeting_origin = targeting_active.then_some(ctx.ps.origin);
            }
            PlayerClass::CovertOps => {
                let disguised = ctx.ps.powerups[entity_types::PW_OPS_DISGUISED] != 0;
                let mut active_satchel_entity = None;
                let mut active_satchel_origin = None;
                let mut smoke_grenade_remaining_ms = 0;

                for ent in ctx.entities {
                    if ent.e_type == entity_types::ET_MISSILE
                        && ent.weapon == WeaponId::Satchel.as_i32()
                        && ent.state.other_entity_num == ctx.ps.client_num
                    {
                        active_satchel_entity = Some(ent.number);
                        active_satchel_origin = Some(ent.origin);
                    } else if ent.weapon == WeaponId::SmokeGrenade.as_i32() {
                        let rem = (ent.state.time + 15_000 - ctx.server_time_ms).clamp(0, 15_000);
                        smoke_grenade_remaining_ms = smoke_grenade_remaining_ms.max(rem);
                    }
                }

                if !matches!(self, Self::CovertOps(_)) {
                    *self = Self::CovertOps(CovertOpsClassState::default());
                }
                let Self::CovertOps(state) = self else {
                    unreachable!();
                };
                state.disguised = disguised;
                state.disguised_team = if disguised { ctx.team.enemy() } else { None };
                if disguised {
                    match (&mut state.spoofed_name, ctx.disguised_name) {
                        (Some(existing), Some(name)) => {
                            existing.clear();
                            existing.push_str(name);
                        }
                        (slot, name) => *slot = name.map(ToOwned::to_owned),
                    }
                } else {
                    state.spoofed_name = None;
                }
                state.disguised_rank = if disguised { ctx.disguised_rank } else { 0 };
                state.active_satchel_entity = active_satchel_entity;
                state.active_satchel_origin = active_satchel_origin;
                state.smoke_grenade_remaining_ms = smoke_grenade_remaining_ms;
                state.charge_fraction = charge_fraction;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use etgold_net::EntityState;

    use super::*;

    #[test]
    fn class_weapon_availability_ranks_and_charge_rates_match_wet_rules() {
        // Primary weapons per team & class.
        assert!(
            primary_weapons_for(Team::Axis, PlayerClass::Soldier).contains(&WeaponId::Panzerfaust)
        );
        assert!(primary_weapons_for(Team::Axis, PlayerClass::Soldier).contains(&WeaponId::Mortar));
        assert!(
            primary_weapons_for(Team::Allies, PlayerClass::Medic).contains(&WeaponId::Thompson)
        );
        assert!(primary_weapons_for(Team::Axis, PlayerClass::Engineer).contains(&WeaponId::Kar98));
        assert!(
            primary_weapons_for(Team::Allies, PlayerClass::CovertOps).contains(&WeaponId::Garand)
        );
        assert!(primary_weapons_for(Team::Axis, PlayerClass::CovertOps).contains(&WeaponId::K43));
        assert_eq!(
            sidearm_for(Team::Axis, PlayerClass::CovertOps, false),
            WeaponId::SilencedLuger
        );
        assert_eq!(
            sidearm_for(Team::Allies, PlayerClass::Soldier, true),
            WeaponId::AkimboColt
        );

        // XP & Ranks 0..11.
        assert_eq!(rank_for_xp(0), 0);
        assert_eq!(rank_for_xp(90), 3);
        assert_eq!(rank_for_xp(650), 10);
        assert_eq!(rank_title(Team::Allies, 10), "General");
        assert_eq!(rank_title(Team::Axis, 10), "Generalfeldmarschall");
        assert_eq!(skill_level_for_xp(140), 4);

        // Class recharge times & skill reduction.
        let cfg = ClassChargeConfig::default();
        assert_eq!(
            class_recharge_time_ms(PlayerClass::Engineer, 0, &cfg),
            30_000
        );
        assert_eq!(
            class_recharge_time_ms(PlayerClass::Engineer, 3, &cfg),
            20_100
        );
        assert!((calculate_charge_fraction(10_000, 25_000, 30_000) - 0.5).abs() < 1e-5);
    }

    #[test]
    fn all_five_class_specific_hud_states_populate_correctly() {
        let cfg = ClassChargeConfig::default();

        // 1. Medic: downed teammate + adrenaline active
        let mut medic_ps = PlayerState {
            client_num: 0,
            class_weapon_time: 0,
            ..PlayerState::default()
        };
        medic_ps.powerups[PW_ADRENALINE] = 15_000;
        let downed = InterpolatedEntity {
            number: 2,
            e_type: entity_types::ET_PLAYER,
            e_flags: entity_types::EF_DEAD,
            origin: Vec3::new(100.0, 0.0, 0.0),
            angles: Vec3::ZERO,
            velocity: Vec3::ZERO,
            inline_model_index: None,
            model_index: 0,
            weapon: 0,
            client_num: 2,
            team_num: Team::Allies as i32,
            teleported: false,
            state: EntityState::default(),
        };
        let medic_state = ClassSpecificState::build_from_frame(&ClassStateUpdate {
            class: PlayerClass::Medic,
            team: Team::Allies,
            primary_skill_level: 4,
            disguised_name: None,
            disguised_rank: 0,
            ps: &medic_ps,
            entities: &[downed],
            server_time_ms: 10_000,
            charge_config: &cfg,
        });
        let ClassSpecificState::Medic(m) = medic_state else {
            panic!("expected Medic state");
        };
        assert_eq!(m.downed_teammates.len(), 1);
        assert_eq!(m.adrenaline_remaining_ms, 5_000);
        assert!(m.adrenaline_fov_boost_deg > 0.0);

        // 2. Engineer: construct progress + armed dynamite + landmine
        let eng_ps = PlayerState {
            server_cursor_hint: entity_types::HINT_CONSTRUCTIBLE,
            server_cursor_hint_val: 128,
            ..PlayerState::default()
        };
        let mut dyna_es = EntityState {
            number: 80,
            e_type: entity_types::ET_MISSILE,
            weapon: WeaponId::Dynamite.as_i32(),
            team_num: Team::Allies as i32,
            effect1_time: 10_000,
            ..EntityState::default()
        };
        let dyna = InterpolatedEntity {
            number: 80,
            e_type: entity_types::ET_MISSILE,
            e_flags: 0,
            origin: Vec3::new(20.0, 30.0, 0.0),
            angles: Vec3::ZERO,
            velocity: Vec3::ZERO,
            inline_model_index: None,
            model_index: 0,
            weapon: WeaponId::Dynamite.as_i32(),
            client_num: 0,
            team_num: Team::Allies as i32,
            teleported: false,
            state: dyna_es,
        };
        dyna_es.weapon = WeaponId::Landmine.as_i32();
        let mine = InterpolatedEntity {
            number: 81,
            weapon: WeaponId::Landmine.as_i32(),
            state: dyna_es,
            ..dyna.clone()
        };
        let eng_state = ClassSpecificState::build_from_frame(&ClassStateUpdate {
            class: PlayerClass::Engineer,
            team: Team::Allies,
            primary_skill_level: 3,
            disguised_name: None,
            disguised_rank: 0,
            ps: &eng_ps,
            entities: &[dyna, mine],
            server_time_ms: 20_000,
            charge_config: &cfg,
        });
        let ClassSpecificState::Engineer(e) = eng_state else {
            panic!("expected Engineer state");
        };
        assert_eq!(e.action_kind, EngineerActionKind::Construct);
        assert_eq!(e.action_progress_pct, 50);
        assert_eq!(e.planted_dynamites.len(), 1);
        assert_eq!(e.planted_dynamites[0].remaining_ms, 20_000);
        assert_eq!(e.spotted_landmines.len(), 1);

        // 3. Field Ops: targeting + active airstrike
        let fops_ps = PlayerState {
            weapon: WeaponId::Binoculars.as_i32(),
            ..PlayerState::default()
        };
        let smoker = InterpolatedEntity {
            number: 90,
            e_type: entity_types::ET_SMOKER,
            e_flags: 0,
            origin: Vec3::new(50.0, 50.0, 0.0),
            angles: Vec3::ZERO,
            velocity: Vec3::ZERO,
            inline_model_index: None,
            model_index: 0,
            weapon: WeaponId::SmokeMarker.as_i32(),
            client_num: 0,
            team_num: Team::Allies as i32,
            teleported: false,
            state: EntityState {
                time: 9_000,
                ..EntityState::default()
            },
        };
        let fops_state = ClassSpecificState::build_from_frame(&ClassStateUpdate {
            class: PlayerClass::FieldOps,
            team: Team::Allies,
            primary_skill_level: 2,
            disguised_name: None,
            disguised_rank: 0,
            ps: &fops_ps,
            entities: &[smoker],
            server_time_ms: 10_000,
            charge_config: &cfg,
        });
        let ClassSpecificState::FieldOps(f) = fops_state else {
            panic!("expected FieldOps state");
        };
        assert!(f.targeting_active);
        assert_eq!(f.active_barrages.len(), 1);
        assert_eq!(f.active_barrages[0].remaining_ms, 5_000);

        // 4. Covert Ops: disguise + satchel
        let mut cov_ps = PlayerState {
            client_num: 3,
            ..PlayerState::default()
        };
        cov_ps.powerups[entity_types::PW_OPS_DISGUISED] = 1;
        let satchel = InterpolatedEntity {
            number: 95,
            e_type: entity_types::ET_MISSILE,
            e_flags: 0,
            origin: Vec3::new(10.0, 20.0, 5.0),
            angles: Vec3::ZERO,
            velocity: Vec3::ZERO,
            inline_model_index: None,
            model_index: 0,
            weapon: WeaponId::Satchel.as_i32(),
            client_num: 3,
            team_num: Team::Allies as i32,
            teleported: false,
            state: EntityState {
                other_entity_num: 3,
                ..EntityState::default()
            },
        };
        let cov_state = ClassSpecificState::build_from_frame(&ClassStateUpdate {
            class: PlayerClass::CovertOps,
            team: Team::Allies,
            primary_skill_level: 2,
            disguised_name: Some("Otto"),
            disguised_rank: 4,
            ps: &cov_ps,
            entities: &[satchel],
            server_time_ms: 10_000,
            charge_config: &cfg,
        });
        let ClassSpecificState::CovertOps(c) = cov_state else {
            panic!("expected CovertOps state");
        };
        assert!(c.disguised);
        assert_eq!(c.disguised_team, Some(Team::Axis));
        assert_eq!(c.spoofed_name.as_deref(), Some("Otto"));
        assert_eq!(c.active_satchel_entity, Some(95));

        // 5. Soldier: Mortar deployed pitch/yaw & MG42 heat
        let sol_ps = PlayerState {
            weapon: WeaponId::MortarSet.as_i32(),
            viewangles: Vec3::new(-62.5, 135.0, 0.0),
            cur_weap_heat: 128,
            ..PlayerState::default()
        };
        let sol_state = ClassSpecificState::build_from_frame(&ClassStateUpdate {
            class: PlayerClass::Soldier,
            team: Team::Axis,
            primary_skill_level: 1,
            disguised_name: None,
            disguised_rank: 0,
            ps: &sol_ps,
            entities: &[],
            server_time_ms: 10_000,
            charge_config: &cfg,
        });
        let ClassSpecificState::Soldier(s) = sol_state else {
            panic!("expected Soldier state");
        };
        assert!(s.mortar_deployed);
        assert!((s.mortar_pitch_deg - 62.5).abs() < 1e-4);
        assert!((s.mortar_yaw_deg - 135.0).abs() < 1e-4);
    }
}
