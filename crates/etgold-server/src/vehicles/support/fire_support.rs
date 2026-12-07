//! Per-team fire-support rate limits and missions: g_weapon.c `G_AvailableAirstrike` /
//! `G_AvailableArtillery`, `G_AddAirstrikeToCounters` / `G_AddArtilleryToCounters`,
//! `G_MaxAvailableAirstrikes` / `G_MaxAvailableArtillery`, `weapon_callAirStrike`,
//! `Weapon_Artillery`, `artillerySpotterThink`, the g_main.c `G_RunFrame` counter decay,
//! `team_maxAirstrikes` / `team_maxArtillery` / `g_heavyWeaponRestriction` cvars, and the
//! `NO_AIRSTRIKE` / `NO_ARTILLERY` bits published in `ps.ammo[WP_ARTY]` for the HUD charge bar.

use etgold_physics::bg_classes::{self, PC_FIELDOPS};
use etgold_physics::{
    CollisionWorld, ENTITYNUM_NONE, MASK_SHOT, SURF_NOIMPACT, angle_vectors, snap_vector,
};
use glam::Vec3;

use super::super::NativeVehicleGameHost;
use super::super::combat::{Blast, DamageCause};
use super::super::host::xp_stats::SK_SIGNALS;
use super::super::ordnance::{
    self, AIRSTRIKE_BOMB, ARMORED_HULL_EXPLOSIVE_SCALE, ARTILLERY_SHELL, ARTILLERY_SPOTTER_SHELL,
    AirstrikePlane, EV_AIRSTRIKEMESSAGE, EV_ARTYMESSAGE, EV_GENERAL_SOUND, EV_MISSILE_FALLING,
    EV_MISSILE_MISS_SMALL, GAMESOUND_WPN_AIRSTRIKE_PLANE, Launch, LiveOrdnance, MASK_MISSILESHOT,
    MAX_PENDING_STRIKES, OrdnanceKind, OrdnanceSpec, Path, PendingStrike, StrikeKind, WP_ARTY,
    dir_to_byte, means_of_death::MOD_ARTY, temp_event_state,
};
use crate::game_abi::GameEngineBridge;
use crate::interest::EntityTeam;

/// A team whose counter is above one minute of budget is refused further fire missions.
const COUNTER_BUDGET_MS: i32 = 60_000;
/// bg_public.h `NO_AIRSTRIKE` / `NO_ARTILLERY` (`ps.ammo[WP_ARTY]` bits).
pub(in crate::vehicles) const NO_AIRSTRIKE: i32 = 1;
pub(in crate::vehicles) const NO_ARTILLERY: i32 = 2;
/// g_cvars.c default of `g_heavyWeaponRestriction`.
const DEFAULT_HEAVY_WEAPON_RESTRICTION: i32 = 100;

/// Bombs per airstrike, their spacing along the strike line, interval, delay from marker
/// confirmation to first impact, bomber speed, and pre-roll / post-run margins.
const AIRSTRIKE_BOMBS: usize = 10;
const AIRSTRIKE_SPACING: f32 = 115.0;
const AIRSTRIKE_INTERVAL_MS: i32 = 100;
const AIRSTRIKE_DELAY_MS: i32 = 2_500;
const AIRSTRIKE_PLANE_SPEED: f32 = 1_400.0;
const AIRSTRIKE_PLANE_PREROLL_MS: i32 = 1_200;
const AIRSTRIKE_PLANE_TAIL_MS: i32 = 1_200;

/// g_weapon.c:Weapon_Artillery / artillerySpotterThink fire mission. The spotter thinks 5 s after
/// the call and drops the spotter round (`count = 5`: the spotter round, then four shells, or
/// eight shells at Signals level 3+).
const ARTILLERY_SPOTTER_DELAY_MS: i32 = 5_000;
const ARTILLERY_SHELLS: usize = 4;
const ARTILLERY_SHELLS_SKILLED: usize = 8;
/// Signals level 2+ reduces airstrike / artillery charge bar cost to 66% (`ReadyToCallArtillery`).
const ARTILLERY_SKILLED_CHARGE_FRACTION: f32 = 0.66;
/// Spotter round scatter (`crandom() * 50`, "to prevent spotter round assassinations") and shell
/// scatter (`crandom() * 250`).
const ARTILLERY_SPOTTER_SPREAD: f32 = 50.0;
const ARTILLERY_SPREAD: f32 = 250.0;
/// The next shell drops at the last bomb's `nextthink` (fire_missile WP_ARTY: +2000, plus 3950
/// after the spotter round) `+ crandom() * 800`.
const ARTILLERY_SHELL_THINK_MS: i32 = 2_000;
const ARTILLERY_SPOTTER_EXTRA_MS: i32 = 3_950;
const ARTILLERY_JITTER_MS: f32 = 800.0;
/// Bombs fall from the sky to the ground in 750 ms (`(ground - sky) / 0.75`).
const ARTILLERY_FALL_MS: i32 = 750;
/// Stock W:ET binocular target designation range (`g_weapon.c:Weapon_Artillery`).
const ARTILLERY_RANGE: f32 = 8_192.0;
/// Upper bound on binocular target designation range for large open ETGold Worlds (`.egw`),
/// matching the client's crosshair scan ceiling across the `±40 000`-unit precision band.
const NATIVE_ARTILLERY_RANGE_MAX: f32 = 131_072.0;

/// Binocular artillery ("Fire for effect") designation range for `world`: stock `8192` units on
/// compact BSP maps, scaled up to the world diagonal on large open ETGold Worlds (such as Iron
/// Valley) so Field Ops can call artillery anywhere they have binocular line of sight.
#[must_use]
pub(crate) fn artillery_range(world: &dyn CollisionWorld) -> f32 {
    let diagonal = world
        .inline_model_bounds(0)
        .map_or(f32::NAN, |(mins, maxs)| (maxs - mins).length());
    if diagonal.is_finite() {
        diagonal.clamp(ARTILLERY_RANGE, NATIVE_ARTILLERY_RANGE_MAX)
    } else {
        ARTILLERY_RANGE
    }
}

/// The red / blue smoke spotter shown at an artillery target until the barrage is over.
const ARTILLERY_SPOTTER: OrdnanceSpec = OrdnanceSpec {
    kind: OrdnanceKind::Spotter,
    weapon: bg_classes::WP_SMOKE_MARKER,
    splash_damage: 0,
    splash_radius: 0.0,
    means_of_death: MOD_ARTY,
};

/// Which fire-support budget a mission draws on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::vehicles) enum FireSupport {
    Airstrike,
    Artillery,
}

/// `level.{axis,allied}{Airstrike,Artillery}Counter` and the cvars that size them.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(in crate::vehicles) struct FireSupportState {
    pub axis_airstrike: i32,
    pub allied_airstrike: i32,
    pub axis_artillery: i32,
    pub allied_artillery: i32,
    /// `team_maxAirstrikes` (strikes per team per minute, `0` = use the restriction).
    pub team_max_airstrikes: f32,
    /// `team_maxArtillery`.
    pub team_max_artillery: f32,
    /// `g_heavyWeaponRestriction` (percent).
    pub heavy_weapon_restriction: i32,
    /// Level time of the last decay step (`level.frameTime`).
    pub last_frame_ms: Option<i32>,
}

impl Default for FireSupportState {
    fn default() -> Self {
        Self {
            axis_airstrike: 0,
            allied_airstrike: 0,
            axis_artillery: 0,
            allied_artillery: 0,
            team_max_airstrikes: 0.0,
            team_max_artillery: 0.0,
            heavy_weapon_restriction: DEFAULT_HEAVY_WEAPON_RESTRICTION,
            last_frame_ms: None,
        }
    }
}

impl FireSupportState {
    /// Axis uses the axis counter, everyone else the allied one (the `else` branch in ET).
    fn counter_mut(&mut self, team: EntityTeam, kind: FireSupport) -> &mut i32 {
        match (team, kind) {
            (EntityTeam::Axis, FireSupport::Airstrike) => &mut self.axis_airstrike,
            (EntityTeam::Axis, FireSupport::Artillery) => &mut self.axis_artillery,
            (_, FireSupport::Airstrike) => &mut self.allied_airstrike,
            (_, FireSupport::Artillery) => &mut self.allied_artillery,
        }
    }

    fn counter(&self, team: EntityTeam, kind: FireSupport) -> i32 {
        match (team, kind) {
            (EntityTeam::Axis, FireSupport::Airstrike) => self.axis_airstrike,
            (EntityTeam::Axis, FireSupport::Artillery) => self.axis_artillery,
            (_, FireSupport::Airstrike) => self.allied_airstrike,
            (_, FireSupport::Artillery) => self.allied_artillery,
        }
    }

    /// `G_AvailableAirstrike` / `G_AvailableArtillery`.
    pub(in crate::vehicles) fn available(&self, team: EntityTeam, kind: FireSupport) -> bool {
        self.counter(team, kind) <= COUNTER_BUDGET_MS
    }

    /// g_main.c `G_RunFrame`: every counter drains by the frame time, never below zero.
    pub(in crate::vehicles) fn decay(&mut self, now: i32) {
        let frame_ms = self
            .last_frame_ms
            .map_or(0, |last| now.saturating_sub(last).max(0));
        self.last_frame_ms = Some(now);
        for c in [
            &mut self.axis_airstrike,
            &mut self.allied_airstrike,
            &mut self.axis_artillery,
            &mut self.allied_artillery,
        ] {
            *c = c.saturating_sub(frame_ms).max(0);
        }
    }

    /// `G_AddAirstrikeToCounters` / `G_AddArtilleryToCounters` for a mission `team` just called;
    /// `max_per_minute` is `G_MaxAvailable*` for that team.
    pub(in crate::vehicles) fn add(
        &mut self,
        team: EntityTeam,
        kind: FireSupport,
        max_per_minute: i32,
    ) {
        let team_max = match kind {
            FireSupport::Airstrike => self.team_max_airstrikes,
            FireSupport::Artillery => self.team_max_artillery,
        };
        let restriction = self.heavy_weapon_restriction;
        let counter = self.counter_mut(team, kind);
        if team_max != 0.0 {
            // `counter += 60000 / team_maxAirstrikes.value` (float, truncated back to int).
            *counter = (*counter as f32 + COUNTER_BUDGET_MS as f32 / team_max) as i32;
        } else if restriction != 0 {
            if let Some(step) = COUNTER_BUDGET_MS.checked_div(max_per_minute) {
                *counter = counter.saturating_add(step);
            }
        } else {
            *counter = 0;
        }
    }
}

/// `G_MaxAvailableAirstrikes` / `G_MaxAvailableArtillery`: missions per team per minute,
/// `ceil(clamp(fieldops, 2, 6) * team players * g_heavyWeaponRestriction * 1%)`.
pub(in crate::vehicles) fn max_available_per_minute(
    team_players: i32,
    fieldops: i32,
    heavy_weapon_restriction: i32,
) -> i32 {
    let fieldops = fieldops.clamp(2, 6);
    (f64::from(fieldops) * f64::from(team_players) * f64::from(heavy_weapon_restriction) * 0.01)
        .ceil() as i32
}

/// `atof` of a float cvar; unset or malformed reads as `0`.
fn float_cvar(engine: &dyn GameEngineBridge, name: &str) -> f32 {
    engine
        .cvar_string(name)
        .trim()
        .parse::<f32>()
        .ok()
        .filter(|v| v.is_finite())
        .unwrap_or(0.0)
}

impl NativeVehicleGameHost {
    /// Per-frame fire-support upkeep (`G_RunFrame` counter decay, cvar refresh) and the
    /// `ClientThink_real` HUD bits in `ps.ammo[WP_ARTY]`.
    pub(in crate::vehicles) fn fire_support_frame(
        &mut self,
        level_time: i32,
        engine: &dyn GameEngineBridge,
    ) {
        let fs = &mut self.ordnance.fire_support;
        fs.team_max_airstrikes = float_cvar(engine, "team_maxAirstrikes");
        fs.team_max_artillery = float_cvar(engine, "team_maxArtillery");
        fs.heavy_weapon_restriction = engine
            .cvar_string("g_heavyWeaponRestriction")
            .trim()
            .parse::<f64>()
            .ok()
            .filter(|v| v.is_finite())
            .map_or(DEFAULT_HEAVY_WEAPON_RESTRICTION, |v| v as i32);
        fs.decay(level_time);
        let fs = *fs;
        let slot = usize::try_from(WP_ARTY).unwrap_or(0);
        for p in self.players.values_mut() {
            let mut bits = 0;
            if !fs.available(p.team, FireSupport::Airstrike) {
                bits |= NO_AIRSTRIKE;
            }
            if !fs.available(p.team, FireSupport::Artillery) {
                bits |= NO_ARTILLERY;
            }
            if let Some(a) = p.pm_ps.ammo.get_mut(slot) {
                *a = bits;
            }
            if let Some(a) = p.wire_ps.ammo.get_mut(slot) {
                *a = bits as i16;
            }
        }
    }

    /// `G_TeamCount(ent, -1)` and `G_CountTeamFieldops` for `team`: its connected players
    /// (counting the caller) and how many of them play field ops.
    fn fire_support_team_counts(&self, team: EntityTeam) -> (i32, i32) {
        let (mut players, mut fieldops) = (0i32, 0i32);
        for p in self.players.values() {
            if p.spectator || p.team != team {
                continue;
            }
            players += 1;
            if p.player_class == PC_FIELDOPS {
                fieldops += 1;
            }
        }
        (players.max(1), fieldops)
    }

    /// `G_AvailableAirstrike` / `G_AvailableArtillery` for `team`.
    pub(in crate::vehicles) fn fire_support_available(
        &self,
        team: EntityTeam,
        kind: FireSupport,
    ) -> bool {
        self.ordnance.fire_support.available(team, kind)
    }

    /// `G_AddAirstrikeToCounters` / `G_AddArtilleryToCounters` for a mission `team` just called.
    pub(in crate::vehicles) fn add_fire_support(&mut self, team: EntityTeam, kind: FireSupport) {
        let (players, fieldops) = self.fire_support_team_counts(team);
        let fs = &mut self.ordnance.fire_support;
        let max = max_available_per_minute(players, fieldops, fs.heavy_weapon_restriction);
        fs.add(team, kind, max);
    }

    /// Send a `SVF_SINGLECLIENT` HQ fire-support voice-over event (`EV_AIRSTRIKEMESSAGE` /
    /// `EV_ARTYMESSAGE`) to `owner` (`density`: `0` denied, `1` abort, `2` firing).
    fn send_hq_support_voice(&mut self, owner: i32, event: i32, density: i32, now: i32) {
        let Some(origin) = self.players.get(&owner).map(|p| p.wire_ps.origin) else {
            return;
        };
        let mut es = temp_event_state(0, origin, event, 0);
        es.density = density;
        es.client_num = owner;
        // `G_GlobalClientEvent`: `effect1Time = 1` ("don't buffer" HQ voice-over).
        es.effect1_time = 1;
        let _ = self.ordnance.spawn_single_client_event(es, owner, now);
    }

    /// Spawn a falling `WP_ARTY` missile (`TR_LINEAR` over [`ARTILLERY_FALL_MS`]) from open sky
    /// down onto `hit` and raise `EV_MISSILE_FALLING` for its incoming whistle and ballistic arc.
    #[allow(clippy::too_many_arguments)]
    pub(in crate::vehicles) fn spawn_falling_arty_shell(
        &mut self,
        spec: OrdnanceSpec,
        owner: i32,
        team: EntityTeam,
        hit: Vec3,
        spotter_expire_at_ms: i32,
        now: i32,
        world: &dyn CollisionWorld,
    ) {
        let Some(entity_num) = self.ordnance.pool.alloc(now) else {
            tracing::debug!(owner, "no free entity slot for falling artillery shell");
            return;
        };
        let sky_z = ordnance::sky_altitude_above(world, hit, 2_400.0);
        let start = Vec3::new(hit.x, hit.y, sky_z);
        let fall_secs = ARTILLERY_FALL_MS as f32 * 0.001;
        let mut delta = Vec3::new(0.0, 0.0, (hit.z - sky_z) / fall_secs);
        snap_vector(&mut delta);
        let launch = Launch {
            start,
            path: Path::linear(start, delta, now),
        };
        let mut shell = LiveOrdnance::new(entity_num, spec, owner, team, launch, now);
        shell.spotter_expire_at_ms = spotter_expire_at_ms;
        // Safety fallback fuse if terrain geometry somehow shifts beneath the shell.
        shell.fuse_at_ms = Some(now.saturating_add(ARTILLERY_FALL_MS + 1_500));
        shell.expire_at_ms = now.saturating_add(ARTILLERY_FALL_MS + 2_000);
        shell.push_event(EV_MISSILE_FALLING, 0);
        self.ordnance.live.push(shell);
    }

    /// Spawn the stationary red/blue artillery spotter smoke marker at `pos` when the spotter
    /// round impacts.
    fn spawn_artillery_spotter_smoke(
        &mut self,
        owner: i32,
        team: EntityTeam,
        pos: Vec3,
        expire_at_ms: i32,
        now: i32,
    ) {
        let Some(entity_num) = self.ordnance.pool.alloc(now) else {
            return;
        };
        let launch = Launch {
            start: pos,
            path: Path::stationary(pos, now),
        };
        let mut spotter =
            LiveOrdnance::new(entity_num, ARTILLERY_SPOTTER, owner, team, launch, now);
        spotter.expire_at_ms = expire_at_ms.max(now.saturating_add(2_000));
        self.ordnance.live.push(spotter);
    }

    /// `G_HQSay`: a yellow HQ / pilot line in `client`'s chat.
    fn hq_say(&mut self, client: i32, name: &str, message: &str) {
        self.ordnance
            .notify(client, format!("gamechat \"{name}^3{message}\" 1"));
    }

    /// `weapon_checkAirStrike` + `weapon_callAirStrike`: refuse when the team's airstrike budget
    /// is spent ("All available planes are already en-route.") or the marker has no open sky
    /// ("Aborting, can't see target."); otherwise charge the budget, play the pilot's HQ
    /// voice-over and the jet flyby sound, spawn the team bomber (`ET_AIRSTRIKE_PLANE`) and drop
    /// ten bombs **perpendicular** to the thrower -> marker line (`G_AirStrikeExplode`).
    /// Returns when the marker canister itself goes off (`G_ExplodeMissile`): 1 s after a
    /// refusal, 1.95 s after an abort, just after the last bomb otherwise.
    pub(in crate::vehicles) fn call_airstrike(
        &mut self,
        owner: i32,
        team: EntityTeam,
        marker: Vec3,
        thrower: Vec3,
        now: i32,
        world: &dyn CollisionWorld,
    ) -> i32 {
        let refused_at = now.saturating_add(1_000);
        if !self.fire_support_available(team, FireSupport::Airstrike)
            || self.ordnance.strikes.len() + AIRSTRIKE_BOMBS > MAX_PENDING_STRIKES
        {
            self.hq_say(owner, "HQ: ", "All available planes are already en-route.");
            self.send_hq_support_voice(owner, EV_AIRSTRIKEMESSAGE, 0, now);
            return refused_at;
        }
        if !ordnance::open_sky_above(world, marker) {
            self.hq_say(owner, "Pilot: ", "Aborting, can't see target.");
            self.send_hq_support_voice(owner, EV_AIRSTRIKEMESSAGE, 1, now);
            return now.saturating_add(1_950 + (self.crandom() * 50.0) as i32);
        }
        // Arty / airstrike rate limiting.
        self.add_fire_support(team, FireSupport::Airstrike);
        let mut to_marker = marker - thrower;
        to_marker.z = 0.0;
        let to_marker = if to_marker.is_finite() && to_marker.length_squared() > 1e-4 {
            to_marker.normalize()
        } else {
            Vec3::X
        };
        // W:ET drops bombs perpendicular to the thrower -> marker line (left-to-right across the
        // Field Ops's view) so the bombing run sweeps the front instead of hitting the caller.
        let bomb_axis = Vec3::new(to_marker.y, -to_marker.x, 0.0);
        let side = to_marker;
        let half = (AIRSTRIKE_BOMBS as f32 - 1.0) * 0.5;
        let first_bomb_ms = now.saturating_add(AIRSTRIKE_DELAY_MS);
        let mut last_bomb_ms = first_bomb_ms;
        let mut max_ground_z = marker.z;
        for i in 0..AIRSTRIKE_BOMBS {
            let along = (i as f32 - half) * AIRSTRIKE_SPACING;
            let point = marker + bomb_axis * along + side * (self.crandom() * 32.0);
            let Some(hit) = ordnance::drop_point(world, point.x, point.y, marker.z) else {
                continue;
            };
            max_ground_z = max_ground_z.max(hit.z);
            let jitter = (self.crandom() * 40.0) as i32;
            let at = first_bomb_ms
                .saturating_add(i as i32 * AIRSTRIKE_INTERVAL_MS + jitter)
                .max(now.saturating_add(1));
            last_bomb_ms = last_bomb_ms.max(at);
            self.ordnance.strikes.push(PendingStrike {
                at_ms: at,
                origin: hit,
                owner,
                team,
                spec: AIRSTRIKE_BOMB,
                kind: StrikeKind::AirstrikeBomb,
            });
        }
        // Spawn the overhead bombing-run aircraft (`ET_AIRSTRIKE_PLANE`) along `bomb_axis`.
        if let Some(plane_ent) = self.ordnance.pool.alloc(now) {
            let plane_spawn_ms = first_bomb_ms
                .saturating_sub(AIRSTRIKE_PLANE_PREROLL_MS)
                .max(now);
            let preroll_secs = first_bomb_ms.saturating_sub(plane_spawn_ms) as f32 * 0.001;
            let desired_plane_z = (max_ground_z + 650.0).max(marker.z + 750.0);
            let ceiling_z = ordnance::sky_altitude_above(world, marker, 2_400.0);
            let plane_z = desired_plane_z.min(ceiling_z);
            let first_bomb_xy = marker - bomb_axis * (half * AIRSTRIKE_SPACING);
            let start_xy = first_bomb_xy - bomb_axis * (AIRSTRIKE_PLANE_SPEED * preroll_secs);
            let start = Vec3::new(start_xy.x, start_xy.y, plane_z);
            let mut vel = bomb_axis * AIRSTRIKE_PLANE_SPEED;
            snap_vector(&mut vel);
            let yaw_deg = bomb_axis.y.atan2(bomb_axis.x).to_degrees();
            self.ordnance.planes.push(AirstrikePlane {
                entity_num: plane_ent,
                owner,
                team,
                path: Path::linear(start, vel, plane_spawn_ms),
                yaw_deg,
                spawn_ms: plane_spawn_ms,
                first_bomb_ms,
                expire_at_ms: last_bomb_ms.saturating_add(AIRSTRIKE_PLANE_TAIL_MS),
            });
        }
        // HQ confirm voice-over + spatial jet flyby sound (`GAMESOUND_WPN_AIRSTRIKE_PLANE`).
        self.hq_say(owner, "Pilot: ", "Affirmative, on my way!");
        self.send_hq_support_voice(owner, EV_AIRSTRIKEMESSAGE, 2, now);
        let plane_snd =
            temp_event_state(0, marker, EV_GENERAL_SOUND, GAMESOUND_WPN_AIRSTRIKE_PLANE);
        let _ = self.ordnance.spawn_temp_event(plane_snd, now);
        // The canister goes off about 50 ms after the last bomb lands, as in ET (bombs land
        // 1.0-1.9 s after the call, the canister at 1.95 s).
        last_bomb_ms.saturating_add(50 + (self.crandom() * 50.0) as i32)
    }

    /// Where an artillery bomb aimed `spread` units around `target` lands
    /// (`artillerySpotterThink`): straight down from the sky above the target at a random
    /// `crandom() * spread` offset, onto whatever it meets first (roofs included). A column
    /// without ground falls back to the target itself.
    fn artillery_drop_point(
        &mut self,
        world: &dyn CollisionWorld,
        target: Vec3,
        spread: f32,
    ) -> Vec3 {
        let ox = self.crandom() * spread;
        let oy = self.crandom() * spread;
        let sky_z = ordnance::sky_altitude_above(world, target, 2_400.0);
        let start = Vec3::new(target.x + ox, target.y + oy, sky_z.max(target.z));
        let end = Vec3::new(start.x, start.y, target.z - 4_096.0);
        if start.is_finite() && end.is_finite() {
            let tr = world.trace_world_and_entities(
                start,
                end,
                Vec3::ZERO,
                Vec3::ZERO,
                ENTITYNUM_NONE,
                MASK_MISSILESHOT,
                false,
            );
            if !tr.start_solid && !tr.all_solid && tr.fraction < 1.0 {
                return tr.end_pos + tr.plane_normal * 2.0;
            }
        }
        ordnance::drop_point(world, target.x, target.y, target.z).unwrap_or(target)
    }

    /// The spotter round landing (`G_MissileImpact` of the first `artillerySpotterThink` bomb):
    /// the weapon's 400 direct damage to a struck client, its 90 / 50 splash (`splashDamage` /
    /// `splashRadius` overrides), and the red / blue spotter smoke (`G_ArtilleryExplode` smoke
    /// trails) marking the target until the barrage is over.
    #[allow(clippy::too_many_arguments)]
    pub(in crate::vehicles) fn artillery_spotter_impact(
        &mut self,
        owner: i32,
        team: EntityTeam,
        pos: Vec3,
        normal: Vec3,
        hit_entity: i32,
        spotter_expire_at_ms: i32,
        now: i32,
        world: &dyn CollisionWorld,
    ) {
        if !pos.is_finite() {
            return;
        }
        let n = if normal.is_finite() && normal.length_squared() > 1e-6 {
            normal.normalize()
        } else {
            Vec3::Z
        };
        let hit = pos + n * 2.0;
        let mut puff = temp_event_state(0, hit, EV_MISSILE_MISS_SMALL, dir_to_byte(n));
        puff.weapon = WP_ARTY;
        puff.client_num = owner;
        let _ = self.ordnance.spawn_temp_event(puff, now);
        let spec = ARTILLERY_SPOTTER_SHELL;
        let ignore = self.missile_direct_hit(spec, owner, team, hit_entity, -n, now, world);
        self.radius_damage(
            Blast {
                origin: hit,
                attacker: owner,
                attacker_team: team,
                damage: spec.splash_damage as f32,
                radius: spec.splash_radius,
                cause: DamageCause::new(spec.means_of_death, spec.weapon),
                direct_vehicle: None,
                tank_splash_scale: ARMORED_HULL_EXPLOSIVE_SCALE,
                ignore,
            },
            now,
            world,
        );
        self.spawn_artillery_spotter_smoke(owner, team, hit, spotter_expire_at_ms, now);
    }

    /// `Weapon_Artillery`: a field ops with a full charge bar (`ReadyToCallArtillery`, otherwise
    /// nothing happens) designates the spot their binoculars point at. Refused when the team's
    /// artillery budget is spent ("Insufficient fire support.") or the target has no open sky
    /// ("Aborting, can't see target."); aiming at the sky does nothing. Otherwise HQ confirms
    /// ("Firing for effect!"), the budget is charged, and `artillerySpotterThink` drops the
    /// spotter round 5 s later (±50 scatter, 90 / 50 splash), then four 400 / 400 shells (±250
    /// scatter): the first 5.95 s after the spotter round, each next one 2 s after the previous,
    /// every gap ±0.8 s. Each bomb falls from the sky for 750 ms.
    pub(in crate::vehicles) fn call_artillery(
        &mut self,
        owner: i32,
        now: i32,
        world: &dyn CollisionWorld,
    ) {
        let Some((eye, forward, team, class, charge_time, leanf, signals_level)) = self
            .players
            .get(&owner)
            .filter(|p| !p.spectator && p.health > 0 && p.seat.is_none())
            .map(|p| {
                let (forward, _, _) = angle_vectors(p.pm_ps.view_angles);
                (
                    p.pm_ps.origin + Vec3::new(0.0, 0.0, p.pm_ps.view_height as f32),
                    forward.normalize_or_zero(),
                    p.team,
                    p.player_class,
                    p.pm_ps.class_weapon_time,
                    p.pm_ps.leanf,
                    p.stats.skill_levels[SK_SIGNALS],
                )
            })
        else {
            return;
        };
        if class != PC_FIELDOPS || leanf != 0.0 || forward == Vec3::ZERO || !eye.is_finite() {
            return;
        }
        // ReadyToCallArtillery: full fieldops bar, or 66% at Signals Lv 2+.
        let full_bar = self.team_charge_times(team).fieldops;
        let charge_cost = if signals_level >= 2 {
            (full_bar as f32 * ARTILLERY_SKILLED_CHARGE_FRACTION) as i32
        } else {
            full_bar
        };
        if now.saturating_sub(charge_time) <= charge_cost {
            return;
        }
        if matches!(team, EntityTeam::Axis | EntityTeam::Allies)
            && !self.fire_support_available(team, FireSupport::Artillery)
        {
            self.hq_say(owner, "Fire Mission: ", "Insufficient fire support.");
            self.send_hq_support_voice(owner, EV_ARTYMESSAGE, 0, now);
            return;
        }
        let tr = world.trace_world_and_entities(
            eye,
            eye + forward * artillery_range(world),
            Vec3::ZERO,
            Vec3::ZERO,
            owner,
            MASK_SHOT,
            false,
        );
        if tr.start_solid || tr.fraction >= 1.0 || tr.surface_flags & SURF_NOIMPACT != 0 {
            return;
        }
        let target = tr.end_pos + tr.plane_normal * 2.0;
        if !ordnance::open_sky_above(world, target) {
            self.hq_say(owner, "Fire Mission: ", "Aborting, can't see target.");
            self.send_hq_support_voice(owner, EV_ARTYMESSAGE, 1, now);
            return;
        }
        let shell_count = if signals_level >= 3 {
            ARTILLERY_SHELLS_SKILLED
        } else {
            ARTILLERY_SHELLS
        };
        if self.ordnance.strikes.len() + shell_count + 1 > MAX_PENDING_STRIKES {
            // Server-wide cap on queued strikes (Native safety limit).
            self.hq_say(owner, "Fire Mission: ", "Insufficient fire support.");
            self.send_hq_support_voice(owner, EV_ARTYMESSAGE, 0, now);
            return;
        }
        // Arty / airstrike rate limiting.
        self.add_fire_support(team, FireSupport::Artillery);
        self.hq_say(owner, "Fire Mission: ", "Firing for effect!");
        self.send_hq_support_voice(owner, EV_ARTYMESSAGE, 2, now);
        if let Some(p) = self.players.get_mut(&owner) {
            let next_charge = if signals_level >= 2 {
                let floor = now.saturating_sub(full_bar);
                p.pm_ps
                    .class_weapon_time
                    .max(floor)
                    .saturating_add(charge_cost)
                    .min(now)
            } else {
                now
            };
            p.pm_ps.class_weapon_time = next_charge;
            p.wire_ps.class_weapon_time = next_charge;
        }

        // The spotter round, then the shells: each launches from the sky when the spotter
        // thinks and lands `ARTILLERY_FALL_MS` later.
        let spotter_at = now.saturating_add(ARTILLERY_SPOTTER_DELAY_MS);
        let spotter_hit = self.artillery_drop_point(world, target, ARTILLERY_SPOTTER_SPREAD);
        let mut shells = Vec::with_capacity(shell_count);
        let mut at = spotter_at;
        let mut think_ms = ARTILLERY_SHELL_THINK_MS + ARTILLERY_SPOTTER_EXTRA_MS;
        for _ in 0..shell_count {
            let jitter = (self.crandom() * ARTILLERY_JITTER_MS) as i32;
            at = at.saturating_add(think_ms + jitter);
            think_ms = ARTILLERY_SHELL_THINK_MS;
            let hit = self.artillery_drop_point(world, target, ARTILLERY_SPREAD);
            shells.push((at, hit));
        }
        let last_shell_ms = shells.last().map_or(spotter_at, |&(at, _)| at);
        self.ordnance.strikes.push(PendingStrike {
            at_ms: spotter_at,
            origin: spotter_hit,
            owner,
            team,
            spec: ARTILLERY_SPOTTER_SHELL,
            kind: StrikeKind::ArtillerySpotter {
                spotter_expire_at_ms: last_shell_ms
                    .saturating_add(ARTILLERY_FALL_MS)
                    .saturating_add(1_500),
            },
        });
        for (at_ms, origin) in shells {
            self.ordnance.strikes.push(PendingStrike {
                at_ms,
                origin,
                owner,
                team,
                spec: ARTILLERY_SHELL,
                kind: StrikeKind::ArtilleryShell,
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn heavy_weapon_restriction_sizes_the_per_minute_budget() {
        // Fewer than two field ops count as two; more than six as six.
        assert_eq!(max_available_per_minute(1, 0, 100), 2);
        assert_eq!(max_available_per_minute(12, 1, 100), 24);
        assert_eq!(max_available_per_minute(12, 9, 100), 72);
        // ceil(2 * 3 * 0.1) = 1.
        assert_eq!(max_available_per_minute(3, 2, 10), 1);
        assert_eq!(max_available_per_minute(4, 2, 0), 0);
    }

    #[test]
    fn counters_refuse_past_a_minute_and_drain_with_time() {
        let mut fs = FireSupportState::default();
        fs.decay(1_000);
        // Two strikes a minute: each one costs 30 s of budget.
        for _ in 0..3 {
            assert!(fs.available(EntityTeam::Axis, FireSupport::Airstrike));
            fs.add(EntityTeam::Axis, FireSupport::Airstrike, 2);
        }
        assert_eq!(fs.axis_airstrike, 90_000);
        assert!(!fs.available(EntityTeam::Axis, FireSupport::Airstrike));
        // Separate per team and per kind.
        assert!(fs.available(EntityTeam::Allies, FireSupport::Airstrike));
        assert!(fs.available(EntityTeam::Axis, FireSupport::Artillery));
        fs.decay(31_000);
        assert_eq!(fs.axis_airstrike, 60_000);
        assert!(fs.available(EntityTeam::Axis, FireSupport::Airstrike));
        fs.decay(200_000);
        assert_eq!(fs.axis_airstrike, 0, "never below zero");
        // A zero budget (no players) cannot divide by zero.
        fs.add(EntityTeam::Allies, FireSupport::Artillery, 0);
        assert_eq!(fs.allied_artillery, 0);
    }

    #[test]
    fn team_max_overrides_and_no_restriction_disables_the_limit() {
        let mut fs = FireSupportState {
            team_max_artillery: 4.0,
            ..FireSupportState::default()
        };
        fs.add(EntityTeam::Allies, FireSupport::Artillery, 99);
        assert_eq!(fs.allied_artillery, 15_000);
        let mut free = FireSupportState {
            heavy_weapon_restriction: 0,
            axis_artillery: 90_000,
            ..FireSupportState::default()
        };
        free.add(EntityTeam::Axis, FireSupport::Artillery, 1);
        assert_eq!(free.axis_artillery, 0);
        assert!(free.available(EntityTeam::Axis, FireSupport::Artillery));
    }
}
