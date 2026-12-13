use etgold_models::animscript::PlayerAnimator;
use etgold_net::{
    MAX_PS_EVENTS, MAX_WEAPONS, PlayerState, PlayerVehicleSeat, angle2short,
    encode_player_vehicle_seat, player_configstring_index, short2angle,
};
use etgold_physics::bg_classes::{
    self, PC_COVERTOPS, PC_FIELDOPS, PC_MEDIC, TEAM_ALLIES, TEAM_AXIS, WP_AKIMBO_COLT,
    WP_AKIMBO_LUGER, WP_AKIMBO_SILENCEDCOLT, WP_AKIMBO_SILENCEDLUGER, WP_CARBINE, WP_COLT, WP_FG42,
    WP_FG42_SCOPE, WP_GARAND, WP_GARAND_SCOPE, WP_K43, WP_K43_SCOPE, WP_KAR98, WP_KNIFE,
    WP_KNIFE_KABAR, WP_LUGER, WP_MOBILE_BROWNING, WP_MOBILE_BROWNING_SET, WP_MOBILE_MG42,
    WP_MOBILE_MG42_SET, WP_MP34, WP_MP40, WP_SILENCED_COLT, WP_SILENCER, WP_STEN, WP_THOMPSON,
};
use etgold_physics::{
    EV_FIRE_WEAPON, EV_FIRE_WEAPON_LASTSHOT, EV_FIRE_WEAPONB, EntityFlags, HOLDBREATHTIME,
    MAX_SPRINT_TIME, PERS_TEAM, PmFlags, PmType, PmovePlayerState, STAND_MAXS, STAT_AIRLEFT,
    STAT_HEALTH, STAT_SPRINTTIME, TEAM_SPECTATOR, WP_NUM_WEAPONS,
};
use glam::Vec3;

use super::combat::{DamageCause, bullet_means_of_death};
use super::host::xp_stats::{PlayerXpStats, sync_player_xp_to_ps};
use crate::game_abi::{GameEngineBridge, sanitized_player_name};
use crate::interest::EntityTeam;

/// `WP_PLIERS` (`21` in both W:ET 2.60b and ET:Legacy) used for engineer wrench repair.
///
/// The Native host speaks the internal ET:Legacy `weapon_t` numbering on the wire, matching
/// `etgold-physics` weapon/class tables.
pub const WP_PLIERS: i32 = bg_classes::WP_PLIERS;

pub(in crate::vehicles) const WP_BINOCULARS: i32 = bg_classes::WP_BINOCULARS;

/// `persistant[PERS_SPAWN_COUNT]`: bumped on every spawn so cgame runs `CG_Respawn`.
pub(in crate::vehicles) const PERS_SPAWN_COUNT: usize = 4;

pub(in crate::vehicles) const BULLET_RANGE: f32 = 8192.0;
const KNIFE_RANGE: f32 = 48.0;

const PC_SOLDIER: i32 = 0;

/// W:ET `PC_ENGINEER` player class ID (`2`), required for pliers/wrench vehicle repair.
pub const PC_ENGINEER: i32 = 2;

pub(in crate::vehicles) const HINT_NONE: i32 = 0;
pub(in crate::vehicles) const HINT_ACTIVATE: i32 = 3;
pub(in crate::vehicles) const HINT_BUILD: i32 = 38;

/// Floor (ms) on a seated truck-bed passenger's fire interval.
pub(in crate::vehicles) const PASSENGER_WEAPON_INTERVAL_MS: i32 = 50;

/// g_combat.c:player_die `respawnTime = level.timeCurrent + 800`: no tap out to limbo until the
/// death animation is done. There is no respawn timer: a wounded player waits for a medic until
/// tapping out (or `g_forcerespawn`), and limbo players respawn with their team's reinforcement
/// wave (`host/reinforce.rs`).
pub(in crate::vehicles) const DEATH_RESPAWN_LOCK_MS: i32 = 800;

/// Horizontal distance (units) a freshly spawned player may drift from the spawn point (landing,
/// spawn nudges) before they count as having moved off it, closing the provisional re-equip
/// window ([`NativePlayer::can_reequip_in_place`]).
pub(in crate::vehicles) const REEQUIP_SPAWN_RADIUS: f32 = 16.0;

/// `g_voiceChatsAllowed` default: voice chats allowed per 30 s (`G_Voice` squelch).
pub(in crate::vehicles) const DEFAULT_VOICE_CHATS_ALLOWED: i32 = 4;
/// `G_Voice` squelch ceiling (ms): at or above it further voice chats are ignored.
pub(in crate::vehicles) const VOICE_CHAT_SQUELCH_MS: i32 = 30_000;

pub(in crate::vehicles) fn parse_player_class(raw: &str) -> Option<i32> {
    let c = raw.trim();
    if c.eq_ignore_ascii_case("soldier") || c.eq_ignore_ascii_case("s") || c == "0" {
        Some(PC_SOLDIER)
    } else if c.eq_ignore_ascii_case("medic") || c.eq_ignore_ascii_case("m") || c == "1" {
        Some(PC_MEDIC)
    } else if c.eq_ignore_ascii_case("engineer")
        || c.eq_ignore_ascii_case("eng")
        || c.eq_ignore_ascii_case("e")
        || c == "2"
    {
        Some(PC_ENGINEER)
    } else if c.eq_ignore_ascii_case("fieldops")
        || c.eq_ignore_ascii_case("fops")
        || c.eq_ignore_ascii_case("f")
        || c == "3"
    {
        Some(PC_FIELDOPS)
    } else if c.eq_ignore_ascii_case("covertops")
        || c.eq_ignore_ascii_case("cov")
        || c.eq_ignore_ascii_case("c")
        || c == "4"
    {
        Some(PC_COVERTOPS)
    } else {
        None
    }
}

/// Team requested by a `team` client command (`G_TeamDataForString`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::vehicles) enum TeamChoice {
    Team(EntityTeam),
    Spectator,
    Auto,
}

pub(in crate::vehicles) fn parse_team_command(raw: &str) -> Option<TeamChoice> {
    let t = raw.trim();
    let is = |names: &[&str]| names.iter().any(|n| t.eq_ignore_ascii_case(n));
    if is(&["r", "red", "axis", "1"]) {
        Some(TeamChoice::Team(EntityTeam::Axis))
    } else if is(&["b", "blue", "allies", "2"]) {
        Some(TeamChoice::Team(EntityTeam::Allies))
    } else if is(&["s", "spec", "spectator", "3"]) {
        Some(TeamChoice::Spectator)
    } else if is(&["a", "auto"]) {
        Some(TeamChoice::Auto)
    } else {
        None
    }
}

pub(in crate::vehicles) fn parse_weapon_arg(raw: &str) -> i32 {
    raw.trim().parse::<i32>().map_or(0, sanitize_weapon)
}

pub(in crate::vehicles) const fn sanitize_weapon(weapon: i32) -> i32 {
    if weapon > 0 && weapon < WP_NUM_WEAPONS as i32 {
        weapon
    } else {
        0
    }
}

/// Publish `client_num`'s player-info configstring using [`player_configstring_index`] so slots
/// `0..64` write to `CS_PLAYERS` and Native slots `64..128` write to `CS_PLAYERS_EXT`.
///
/// Like ET:Legacy `ClientUserinfoChanged` it carries the live class (`c`) and the latched class
/// / primary weapon (`lc` / `lw`) the player respawns with, so cgame's limbo menu and fireteam
/// overlay show a pending class change.
pub(in crate::vehicles) fn publish_player_info(
    engine: &mut dyn GameEngineBridge,
    client_num: i32,
    player: &NativePlayer,
) {
    let Some(cs_idx) = usize::try_from(client_num)
        .ok()
        .and_then(player_configstring_index)
    else {
        return;
    };
    let name = sanitized_player_name(engine, client_num);
    let mut weapon = player.wire_ps.weapon;
    if engine.egw_max_clients() == Some(crate::config::NATIVE_MAX_CLIENTS)
        && let Some(primary) = super::host::restricted_primary(player.pm_ps.weapons)
    {
        weapon = primary;
    }
    let value = player_info_string(&name, player, weapon);
    engine.set_configstring(cs_idx, &value);
}

/// `CS_PLAYERS` infostring body for `player` (`n\..\t\..\c\..\lc\..[\lw\..]\r\..\m\..\s\..\w\..`).
fn player_info_string(name: &str, player: &NativePlayer, cur_weapon: i32) -> String {
    let (team, class, latched) = (
        player.wire_team(),
        player.player_class,
        player.latched_class,
    );
    let latched_weapon = match player.primary_weapon {
        0 => String::new(),
        w => format!("\\lw\\{w}"),
    };
    let rank = player.stats.rank;
    let medals = player.stats.medals_configstring();
    let skills = player.stats.skills_configstring();
    format!(
        "n\\{name}\\t\\{team}\\c\\{class}\\lc\\{latched}{latched_weapon}\\r\\{rank}\\m\\{medals}\\s\\{skills}\\w\\{cur_weapon}"
    )
}

#[inline]
pub(in crate::vehicles) fn clamp_i16(v: i32) -> i16 {
    v.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16
}

#[inline]
pub(in crate::vehicles) fn weapon_slot(index: i32) -> usize {
    usize::try_from(index)
        .ok()
        .filter(|&i| i < MAX_WEAPONS)
        .unwrap_or(0)
}

/// Copy pmove-owned weapon, event and stat state into the networked playerstate while keeping
/// `stats[STAT_HEALTH]` host-authoritative.
pub(in crate::vehicles) fn sync_pmove_weapon_state(
    pm: &PmovePlayerState,
    wire: &mut PlayerState,
    health: i32,
) {
    wire.weapon = pm.weapon;
    wire.weaponstate = pm.weaponstate;
    wire.next_weapon = pm.next_weapon;
    wire.weapon_time = pm.weapon_time;
    wire.weapon_delay = pm.weapon_delay;
    wire.grenade_time_left = pm.grenade_time_left;
    wire.weap_anim = pm.weap_anim;
    wire.weapons = pm.weapons;
    for (dst, &src) in wire.ammo.iter_mut().zip(pm.ammo.iter()) {
        *dst = clamp_i16(src);
    }
    for (dst, &src) in wire.ammoclip.iter_mut().zip(pm.ammoclip.iter()) {
        *dst = clamp_i16(src);
    }
    wire.aim_spread_scale = pm.aim_spread_scale;
    wire.cur_weap_heat = pm.cur_weap_heat;
    wire.class_weapon_time = pm.class_weapon_time;
    wire.event_sequence = pm.event_sequence;
    wire.events[..MAX_PS_EVENTS].copy_from_slice(&pm.events);
    wire.event_parms[..MAX_PS_EVENTS].copy_from_slice(&pm.event_parms);
    for (dst, &src) in wire.stats.iter_mut().zip(pm.stats.iter()) {
        *dst = clamp_i16(src);
    }
    wire.stats[STAT_HEALTH] = clamp_i16(health);
}

pub(in crate::vehicles) const fn is_fire_event(event: i32) -> bool {
    matches!(
        event,
        EV_FIRE_WEAPON | EV_FIRE_WEAPONB | EV_FIRE_WEAPON_LASTSHOT
    )
}

/// Hitscan parameters of an infantry bullet weapon from ET:Legacy's weapon table.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(in crate::vehicles) struct BulletWeapon {
    pub damage: i32,
    pub spread: f32,
    pub falloff: bool,
    pub scoped: bool,
    /// `WEAPON_TYPE_RIFLE`: `Bullet_Fire` forces `aimSpreadScale = 1` (fixed spread).
    pub rifle: bool,
    pub range: f32,
}

const fn bullet(damage: i32, spread: f32, falloff: bool) -> BulletWeapon {
    BulletWeapon {
        damage,
        spread,
        falloff,
        scoped: false,
        rifle: false,
        range: BULLET_RANGE,
    }
}

pub(in crate::vehicles) const fn bullet_weapon_params(weapon: i32) -> Option<BulletWeapon> {
    Some(match weapon {
        WP_KNIFE | WP_KNIFE_KABAR => BulletWeapon {
            range: KNIFE_RANGE,
            ..bullet(10, 0.0, false)
        },
        WP_LUGER
        | WP_COLT
        | WP_SILENCER
        | WP_SILENCED_COLT
        | WP_AKIMBO_COLT
        | WP_AKIMBO_LUGER
        | WP_AKIMBO_SILENCEDCOLT
        | WP_AKIMBO_SILENCEDLUGER => bullet(18, 600.0, true),
        WP_MP40 | WP_THOMPSON => bullet(18, 400.0, true),
        WP_STEN | WP_MP34 => bullet(14, 200.0, true),
        WP_FG42 => bullet(16, 500.0, true),
        WP_KAR98 | WP_CARBINE | WP_GARAND | WP_K43 => BulletWeapon {
            rifle: true,
            ..bullet(34, 250.0, false)
        },
        WP_MOBILE_MG42 | WP_MOBILE_BROWNING => bullet(18, 2500.0, false),
        WP_MOBILE_MG42_SET | WP_MOBILE_BROWNING_SET => bullet(18, 125.0, false),
        WP_GARAND_SCOPE | WP_K43_SCOPE => BulletWeapon {
            scoped: true,
            rifle: true,
            range: BULLET_RANGE * 2.0,
            ..bullet(50, 700.0, false)
        },
        WP_FG42_SCOPE => BulletWeapon {
            scoped: true,
            range: BULLET_RANGE * 2.0,
            ..bullet(30, 200.0, false)
        },
        _ => return None,
    })
}

/// Hitscan shot resolved against players and soft-skinned vehicles.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(in crate::vehicles) struct HitscanShot {
    pub damage: i32,
    pub range: f32,
    pub falloff: bool,
    /// Hits can be head shots (`modTable[mod].isHeadshot`).
    pub headshot_bonus: bool,
    /// Rewind foot players to the shooter's view (`G_HistoricalTraceBegin`); the emplaced MG42
    /// (`Fire_Lead_Ext`) fires without it.
    pub antilag: bool,
    pub cause: DamageCause,
}

impl HitscanShot {
    pub(in crate::vehicles) const fn for_bullet_weapon(weapon: i32, bw: BulletWeapon) -> Self {
        let mod_id = bullet_means_of_death(weapon);
        Self {
            damage: bw.damage,
            range: bw.range,
            falloff: bw.falloff,
            headshot_bonus: super::hitbox::mod_is_headshot(mod_id),
            antilag: true,
            cause: DamageCause::new(mod_id, weapon),
        }
    }
}

/// `G_DamageFalloff`: full damage to 1500 u, linear down to `1 - coeff` at 2500 u.
pub(in crate::vehicles) fn damage_falloff(distance: f32, coeff: f32) -> f32 {
    let scale = 1.0 - (distance - 1500.0) / (2500.0 - 1500.0) * coeff;
    scale.clamp(1.0 - coeff, 1.0)
}

/// `G_DamageExt` hitscan damage to a client: `DAMAGE_DISTANCEFALLOFF` (0.5), then for a head shot
/// `max(50, 2 * take)`, the head falloff (0.8) and, on the first head shot (`!EF_HEADSHOT`), the
/// helmet's x0.8 unless it is a scoped K43 / Garand round. `distance` is muzzle to impact point.
pub(in crate::vehicles) fn hitscan_player_damage(
    shot: HitscanShot,
    distance: f32,
    headshot: bool,
    first_headshot: bool,
) -> i32 {
    use super::ordnance::means_of_death::{MOD_GARAND_SCOPE, MOD_K43_SCOPE};
    let mut take = shot.damage.max(0);
    if shot.falloff {
        take = (take as f32 * damage_falloff(distance, 0.5)) as i32;
    }
    if headshot && shot.headshot_bonus {
        take = (take * 2).max(50);
        if shot.falloff {
            take = (take as f32 * damage_falloff(distance, 0.8)) as i32;
        }
        if first_headshot
            && shot.cause.mod_id != MOD_K43_SCOPE
            && shot.cause.mod_id != MOD_GARAND_SCOPE
        {
            take = (take as f32 * 0.8) as i32;
        }
    }
    take
}

/// Flamethrower bookkeeping on a client: the `gentity_t` / `gclient_t` flame fields used by
/// g_weapon.c:`G_BurnMeGood`, g_missile.c:`G_BurnTarget` / `fire_flamechunk` and the
/// g_active.c:`P_WorldEffects` afterburn.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(in crate::vehicles) struct PlayerBurn {
    /// `s.onFireStart` / `s.onFireEnd`: the entity burns (cgame `CG_EntOnFire`) in between.
    pub on_fire_start: i32,
    pub on_fire_end: i32,
    /// `flameQuota` / `flameQuotaTime`.
    pub quota: i32,
    pub quota_time: i32,
    /// `lastBurnedFrameTime`: flames hurt this body at most every 50 ms (direct) / 100 ms.
    pub last_burned_ms: i32,
    /// `client->lastBurnTime`: the last afterburn tick (`MIN_BURN_INTERVAL`).
    pub last_burn_tick_ms: i32,
    /// `flameBurnEnt`: who is credited with afterburn damage.
    pub attacker: i32,
    /// The shooter's `count2`: `fire_flamechunk` spawns a chunk on every other fire event.
    pub skip_next_chunk: bool,
    /// `client->flametime`: the flamer stays `SVF_BROADCAST` until this level time.
    pub broadcast_until: i32,
}

/// Per-player server state tracked by [`super::host::NativeVehicleGameHost`].
#[derive(Debug, Clone)]
pub(in crate::vehicles) struct NativePlayer {
    pub pm_ps: PmovePlayerState,
    pub wire_ps: PlayerState,
    pub team: EntityTeam,
    pub player_class: i32,
    pub health: i32,
    pub ping_ms: i32,
    pub seat: Option<PlayerVehicleSeat>,
    pub prev_activate_down: bool,
    pub next_personal_fire_ms: i32,
    pub last_aim_angles: Vec3,
    pub last_raw_cmd_angles: [i32; 3],
    pub last_cmd_time: i32,
    /// `client->respawnTime`: level time after which a dead player may tap out to limbo
    /// (death + [`DEATH_RESPAWN_LOCK_MS`]); `0` while alive or spectating, so `> 0` also marks a
    /// downed body. It never respawns anyone: limbo players wait for their team's wave.
    pub respawn_at_ms: i32,
    /// `pers.lastReinforceTime`: the team wave phase seen on the previous limbo frame
    /// (`SpectatorClientEndFrame` respawns when it wraps); reset to `0` on a team change.
    pub last_reinforce_ms: i32,
    pub spectator: bool,
    /// Provisional auto-balanced loadout can re-equip immediately until the client picks a team/class.
    pub has_chosen_team: bool,
    pub latched_class: i32,
    pub primary_weapon: i32,
    pub secondary_weapon: i32,
    pub fired_since_spawn: bool,
    /// Where the current life spawned (`ClientSpawn` origin).
    pub spawn_origin: Vec3,
    /// The player walked more than [`REEQUIP_SPAWN_RADIUS`] off [`Self::spawn_origin`] this life.
    pub moved_since_spawn: bool,
    /// `ent->voiceChatSquelch` / `voiceChatPreviousTime` (`G_Voice` spam protection).
    pub voice_squelch_ms: i32,
    pub voice_prev_ms: i32,
    /// `client->dropWeaponTime`: level time of the last weapon swap (1 s pickup cooldown).
    pub drop_weapon_ms: i32,
    /// This life's limbo already tossed the primary weapon (`limbo` -> `TossWeapons`).
    pub limbo_weapon_tossed: bool,
    pub es_event_sequence: i32,
    pub es_events: [i32; MAX_PS_EVENTS],
    pub es_event_parms: [i32; MAX_PS_EVENTS],
    /// `CG_GetPlayerMaxHealth`: `100 + 10` per team medic (capped at `125`), medics `x1.12`.
    pub max_health: i32,
    /// Level time of the last death (`0` while alive).
    pub died_at_ms: i32,
    /// Server-side `legsAnim` / `torsoAnim` state (`bg_animation.c`), see `host/anim.rs`.
    pub anim: PlayerAnimator,
    /// `pain_debounce_time`: no `EV_PAIN` before this level time.
    pub pain_debounce_ms: i32,
    /// `pmext.shoveTime`: last time this player shoved someone (500 ms cooldown).
    pub shove_time_ms: i32,
    /// `clientMarkers` for hitscan antilag (`G_StoreClientPosition`).
    pub antilag: super::hitbox::PlayerAntilag,
    /// `airOutTime`: level time the breath runs out while under water (`P_WorldEffects`).
    pub air_out_ms: i32,
    /// `ent->damage`: the current drowning damage step (`UNDERWATER_DAMAGE` up to 15).
    pub drown_damage: i32,
    /// Flamethrower burning state (`host/flamethrower.rs`).
    pub burn: PlayerBurn,
    /// Match XP, skills, rank, medals, and combat statistics (`host/xp_stats.rs`).
    pub stats: PlayerXpStats,
    /// Server frame time at which HUD cursor hints were last evaluated for this player.
    pub last_cursor_hint_frame_ms: i32,
}

impl NativePlayer {
    pub(in crate::vehicles) fn new(
        pm_ps: PmovePlayerState,
        wire_ps: PlayerState,
        team: EntityTeam,
        now: i32,
        aim: Vec3,
    ) -> Self {
        let spawn_origin = pm_ps.origin;
        Self {
            pm_ps,
            wire_ps,
            team,
            player_class: PC_SOLDIER,
            health: 100,
            ping_ms: 0,
            seat: None,
            prev_activate_down: false,
            next_personal_fire_ms: now,
            last_aim_angles: aim,
            last_raw_cmd_angles: [0; 3],
            last_cmd_time: now,
            respawn_at_ms: 0,
            last_reinforce_ms: 0,
            spectator: false,
            has_chosen_team: false,
            latched_class: PC_SOLDIER,
            primary_weapon: 0,
            secondary_weapon: 0,
            fired_since_spawn: false,
            spawn_origin,
            moved_since_spawn: false,
            voice_squelch_ms: 0,
            voice_prev_ms: now,
            drop_weapon_ms: i32::MIN / 2,
            limbo_weapon_tossed: false,
            es_event_sequence: 0,
            es_events: [0; MAX_PS_EVENTS],
            es_event_parms: [0; MAX_PS_EVENTS],
            max_health: 100,
            died_at_ms: 0,
            anim: PlayerAnimator::default(),
            pain_debounce_ms: 0,
            shove_time_ms: i32::MIN / 2,
            antilag: super::hitbox::PlayerAntilag::default(),
            air_out_ms: now.saturating_add(HOLDBREATHTIME),
            drown_damage: super::host::UNDERWATER_DAMAGE,
            burn: PlayerBurn::default(),
            stats: PlayerXpStats::default(),
            last_cursor_hint_frame_ms: i32::MIN,
        }
    }

    pub(in crate::vehicles) const fn wire_team(&self) -> i32 {
        if self.spectator {
            TEAM_SPECTATOR
        } else {
            self.team.wire_id() as i32
        }
    }

    /// ET:Legacy `Cmd_Team_f` never re-equips a living player: the class and weapons only latch
    /// (`sess.latchPlayerType`) and take effect at the next spawn. The one ETGold exception is the
    /// provisional auto-assigned loadout `client_begin` gives clients that skip the spectator
    /// start (bots, map changes): its first pick may swap in place, but only while the player is
    /// still standing on the spawn point having neither moved off it nor fired.
    pub(in crate::vehicles) const fn can_reequip_in_place(&self) -> bool {
        !self.spectator
            && self.health > 0
            && self.seat.is_none()
            && !self.has_chosen_team
            && !self.fired_since_spawn
            && !self.moved_since_spawn
    }

    /// Close the re-equip window once the player has walked off the spawn point (horizontal
    /// distance, so landing on the floor after the spawn drop does not count).
    pub(in crate::vehicles) fn note_spawn_movement(&mut self) {
        let drift = (self.pm_ps.origin - self.spawn_origin).truncate().length();
        if drift > REEQUIP_SPAWN_RADIUS {
            self.moved_since_spawn = true;
        }
    }

    pub(in crate::vehicles) fn push_entity_event(&mut self, event: i32, parm: i32) {
        let slot = (self.es_event_sequence as usize) & (MAX_PS_EVENTS - 1);
        self.es_events[slot] = event;
        self.es_event_parms[slot] = parm;
        self.es_event_sequence = (self.es_event_sequence + 1) & 0xff;
    }

    /// `G_AddEvent` on a client: append to the predictable `ps.events` ring (the client's own
    /// cgame only sees its playerstate; its entity is never in its snapshot) and mirror it on the
    /// player entity for everyone else.
    pub(in crate::vehicles) fn add_client_event(&mut self, event: i32, parm: i32) {
        let slot = (self.pm_ps.event_sequence as u32 as usize) & (MAX_PS_EVENTS - 1);
        self.pm_ps.events[slot] = event;
        self.pm_ps.event_parms[slot] = parm;
        self.pm_ps.event_sequence = self.pm_ps.event_sequence.wrapping_add(1);
        self.wire_ps.event_sequence = self.pm_ps.event_sequence;
        self.wire_ps.events[slot] = event;
        self.wire_ps.event_parms[slot] = parm;
        self.push_entity_event(event, parm);
    }

    /// `SetWolfSpawnWeapons` with the latched class/weapons and bump `PERS_SPAWN_COUNT`.
    pub(in crate::vehicles) fn apply_spawn_loadout(&mut self) {
        let team = if self.team == EntityTeam::Allies {
            TEAM_ALLIES
        } else {
            TEAM_AXIS
        };
        let loadout = bg_classes::set_wolf_spawn_weapons(
            &mut self.pm_ps,
            team,
            self.latched_class,
            self.primary_weapon,
            self.secondary_weapon,
            &self.stats.skill_levels,
        );
        self.player_class = loadout.class;
        self.latched_class = loadout.class;
        self.primary_weapon = loadout.primary;
        self.secondary_weapon = loadout.secondary;
        self.fired_since_spawn = false;
        self.pm_ps.persistant[PERS_TEAM] = self.wire_team();
        self.pm_ps.stats[STAT_HEALTH] = self.health;
        self.pm_ps.persistant[PERS_SPAWN_COUNT] =
            self.pm_ps.persistant[PERS_SPAWN_COUNT].wrapping_add(1) & 0x7fff;
        self.wire_ps.persistant[PERS_SPAWN_COUNT] =
            clamp_i16(self.pm_ps.persistant[PERS_SPAWN_COUNT]);
        sync_player_xp_to_ps(self);
        sync_pmove_weapon_state(&self.pm_ps, &mut self.wire_ps, self.health);
    }

    /// Reset movement/body state for a fresh spawn at `origin` facing `angles`. Caller must have
    /// already vacated any vehicle seat.
    pub(in crate::vehicles) fn spawn_at(
        &mut self,
        origin: Vec3,
        angles: Vec3,
        delta_wire: [i32; 3],
        delta_deg: Vec3,
    ) {
        self.spectator = false;
        self.health = 100;
        self.respawn_at_ms = 0;
        self.seat = None;
        self.spawn_origin = origin;
        self.moved_since_spawn = false;
        self.limbo_weapon_tossed = false;
        // ClientSpawn starts a new movement and animation history even if the
        // loadout selects the same model. Keep command time and event sequences.
        self.pm_ps.ext = Default::default();
        self.pm_ps.weap_anim = etgold_physics::weapon::WEAP_IDLE1;
        self.pm_ps.bob_cycle = 0;
        self.wire_ps.bob_cycle = 0;
        self.pm_ps.leanf = 0.;
        self.wire_ps.leanf = 0.;
        self.pm_ps.pm_type = PmType::Normal;
        self.pm_ps.pm_flags = PmFlags::empty();
        self.pm_ps.pm_time = 0;
        self.pm_ps.speed = 320;
        // `ClientSpawn`: only `EF_TELEPORT_BIT` survives the eFlags reset (toggled below).
        self.pm_ps.eflags &= EntityFlags::TELEPORT_BIT;
        self.pm_ps.origin = origin;
        self.pm_ps.velocity = Vec3::ZERO;
        self.pm_ps.view_angles = angles;
        self.pm_ps.delta_angles = delta_deg;
        self.wire_ps.pm_type = PmType::Normal as i32;
        self.wire_ps.pm_flags = 0;
        self.wire_ps.pm_time = 0;
        self.wire_ps.speed = 320;
        self.wire_ps.e_flags = self.pm_ps.eflags.bits() as i32;
        self.wire_ps.origin = origin;
        self.wire_ps.velocity = Vec3::ZERO;
        self.wire_ps.viewangles = angles;
        self.wire_ps.delta_angles = delta_wire;
        self.wire_ps.team_num = i32::from(self.team.wire_id());
        self.wire_ps.persistant[PERS_TEAM] = i16::from(self.team.wire_id());
        self.last_aim_angles = angles;
        self.pm_ps.viewlocked = 0;
        self.wire_ps.viewlocked = 0;
        self.wire_ps.viewlocked_ent_num = 0;
        encode_player_vehicle_seat(&mut self.wire_ps, None);
        self.reset_spawn_vitals();
        self.apply_spawn_loadout();
    }

    /// Per-life resets g_client.c:ClientSpawn applies on every respawn **and** revive: toggle
    /// `EF_TELEPORT_BIT` so clients snap instead of lerping from the death spot, set
    /// `PMF_RESPAWNED` (no firing / jumping until attack and jump come up), refill stamina
    /// (`STAT_SPRINTTIME = SPRINTTIME`, `sprintExertTime = 0`) and breath
    /// (`STAT_AIRLEFT = HOLDBREATHTIME`).
    pub(in crate::vehicles) fn reset_spawn_vitals(&mut self) {
        self.pm_ps.eflags ^= EntityFlags::TELEPORT_BIT;
        self.wire_ps.e_flags ^= EntityFlags::TELEPORT_BIT.bits() as i32;
        self.pm_ps.pm_flags.insert(PmFlags::RESPAWNED);
        self.wire_ps.pm_flags |= PmFlags::RESPAWNED.bits() as i32;
        self.pm_ps.set_sprint_time(MAX_SPRINT_TIME);
        self.pm_ps.ext.sprint_time = MAX_SPRINT_TIME as f32;
        self.pm_ps.sprint_exert_time = 0;
        self.pm_ps.stats[STAT_AIRLEFT] = HOLDBREATHTIME;
        self.pm_ps.ext.air_left = HOLDBREATHTIME;
        self.wire_ps.stats[STAT_SPRINTTIME] = clamp_i16(MAX_SPRINT_TIME);
        self.wire_ps.stats[STAT_AIRLEFT] = clamp_i16(HOLDBREATHTIME);
        // `ps.maxs = playerMaxs` undoes `player_die`'s `DEAD_BODYHEIGHT_BBOX`; the water level is
        // recomputed by the next pmove (`ClientSpawn` runs one `ClientThink`), so a stale lava or
        // underwater reading from the death spot never hurts the fresh life.
        self.pm_ps.stand_maxs_z = STAND_MAXS.z;
        self.pm_ps.maxs.z = STAND_MAXS.z;
        self.pm_ps.water_level = 0;
        self.pm_ps.water_type = 0;
        // `ClientSpawn` clears the playerstate (`ps.onFireStart`); the fresh life is invulnerable
        // through any leftover `s.onFireEnd`, so drop the burn outright.
        self.burn = PlayerBurn {
            broadcast_until: self.burn.broadcast_until,
            ..PlayerBurn::default()
        };
        self.wire_ps.on_fire_start = 0;
    }

    /// Publish the view and its command offsets together. Even noclip can change the offsets
    /// when `PM_UpdateViewAngles` clamps pitch.
    pub(in crate::vehicles) fn sync_pmove_view(&mut self, old_delta_angles: Vec3) {
        self.wire_ps.viewangles = self.pm_ps.view_angles;
        self.wire_ps.viewheight = self.pm_ps.view_height;
        self.wire_ps.leanf = self.pm_ps.leanf;
        if self.pm_ps.delta_angles != old_delta_angles {
            self.wire_ps.delta_angles = self
                .pm_ps
                .delta_angles
                .to_array()
                .map(|a| i32::from(angle2short(a)));
        }
    }

    /// Become a free-flying noclip spectator; caller must have already vacated any vehicle seat.
    pub(in crate::vehicles) fn become_spectator(&mut self) {
        self.spectator = true;
        self.team = EntityTeam::Neutral;
        self.health = 0;
        self.respawn_at_ms = 0;
        self.last_reinforce_ms = 0;
        self.seat = None;
        self.pm_ps.pm_type = PmType::Noclip;
        self.pm_ps.pm_flags = PmFlags::empty();
        self.pm_ps.eflags = EntityFlags::empty();
        self.pm_ps.velocity = Vec3::ZERO;
        self.pm_ps.leanf = 0.0;
        self.pm_ps.speed = 640;
        self.pm_ps.weapons = [0; 2];
        self.pm_ps.weapon = 0;
        self.pm_ps.ammo.fill(0);
        self.pm_ps.ammoclip.fill(0);
        self.pm_ps.persistant[PERS_TEAM] = TEAM_SPECTATOR;
        self.wire_ps.pm_type = PmType::Noclip as i32;
        self.wire_ps.pm_flags = 0;
        self.wire_ps.e_flags = 0;
        self.wire_ps.velocity = Vec3::ZERO;
        self.wire_ps.leanf = 0.0;
        self.wire_ps.speed = 640;
        self.wire_ps.team_num = TEAM_SPECTATOR;
        self.wire_ps.persistant[PERS_TEAM] = TEAM_SPECTATOR as i16;
        self.pm_ps.viewlocked = 0;
        self.wire_ps.viewlocked = 0;
        self.wire_ps.viewlocked_ent_num = 0;
        encode_player_vehicle_seat(&mut self.wire_ps, None);
        // Noclip skips view updates at non-positive health. Give pmove the same nominal health
        // as prediction even after death, keeping self.health at zero for gameplay checks.
        self.pm_ps.stats[STAT_HEALTH] = 100;
        sync_pmove_weapon_state(&self.pm_ps, &mut self.wire_ps, self.pm_ps.health());
    }
}

/// `Cmd_Team_f` weapon latching with cross-team weapon fallback (e.g. Panzerfaust <-> Bazooka).
pub(in crate::vehicles) fn latched_weapons(
    p: &NativePlayer,
    team: EntityTeam,
    class: i32,
    weapon1: i32,
    weapon2: i32,
) -> (i32, i32) {
    let team_id = if team == EntityTeam::Allies {
        TEAM_ALLIES
    } else {
        TEAM_AXIS
    };
    let def = bg_classes::player_class_def(team_id, class);
    let class_change = class != p.player_class || class != p.latched_class;
    let fit = |list: &[bg_classes::ClassWeapon], weapon: i32| -> i32 {
        let has = |w: i32| w != 0 && list.iter().any(|c| c.weapon == w);
        let equivalent = bg_classes::team_equivalent_weapon(weapon);
        if has(weapon) {
            weapon
        } else if has(equivalent) {
            equivalent
        } else {
            0
        }
    };
    let mut primary = weapon1;
    if primary == 0 && !class_change {
        primary = fit(def.primary, p.primary_weapon);
    }
    if primary == 0 {
        primary = def.primary[0].weapon;
    }
    let mut secondary = weapon2;
    if secondary == 0 && !class_change {
        secondary = fit(def.secondary, p.secondary_weapon);
    }
    if secondary == 0 {
        secondary =
            bg_classes::best_secondary_weapon(team_id, class, primary, &p.stats.skill_levels);
    }
    (primary, secondary)
}

/// Compute `delta_angles` shorts so `cmd_angles + delta_angles == target_angles`.
pub(in crate::vehicles) fn compute_delta_angles(
    target_deg: Vec3,
    raw_cmd_angles: [i32; 3],
) -> ([i32; 3], Vec3) {
    let target_shorts = [
        i32::from(angle2short(target_deg.x)),
        i32::from(angle2short(target_deg.y)),
        i32::from(angle2short(target_deg.z)),
    ];
    let delta_wire = [
        i32::from((target_shorts[0].wrapping_sub(raw_cmd_angles[0])) as i16),
        i32::from((target_shorts[1].wrapping_sub(raw_cmd_angles[1])) as i16),
        i32::from((target_shorts[2].wrapping_sub(raw_cmd_angles[2])) as i16),
    ];
    let delta_deg = Vec3::new(
        short2angle(delta_wire[0] as i16),
        short2angle(delta_wire[1] as i16),
        short2angle(delta_wire[2] as i16),
    );
    (delta_wire, delta_deg)
}
