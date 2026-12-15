use etgold_physics::bg_classes::{
    WP_AKIMBO_COLT, WP_AKIMBO_LUGER, WP_AKIMBO_SILENCEDCOLT, WP_AKIMBO_SILENCEDLUGER, WP_CARBINE,
    WP_COLT, WP_FG42, WP_FG42_SCOPE, WP_GARAND, WP_GARAND_SCOPE, WP_K43, WP_K43_SCOPE, WP_KAR98,
    WP_KNIFE, WP_KNIFE_KABAR, WP_LUGER, WP_MOBILE_BROWNING, WP_MOBILE_BROWNING_SET, WP_MOBILE_MG42,
    WP_MOBILE_MG42_SET, WP_MP34, WP_MP40, WP_SILENCED_COLT, WP_SILENCER, WP_STEN, WP_THOMPSON,
};
use etgold_physics::weapon::WEAPON_TYPE_SET;
use etgold_physics::{
    CollisionWorld, ENTITYNUM_WORLD, PmFlags, PmType, STAT_HEALTH, weapon_has_type,
};
use glam::Vec3;

use super::super::ordnance::{
    EV_OBITUARY, PW_INVULNERABLE, dir_to_byte, means_of_death as mod_, temp_event_state,
};
use super::super::{NativeVehicleGameHost, clamp_i16};

/// `GIB_HEALTH`: a body at or below this health is gibbed and can no longer be revived.
pub(in crate::vehicles) const GIB_HEALTH: i32 = -175;
/// ET:Legacy `FORCE_LIMBO_HEALTH` for the Native host.
pub(in crate::vehicles) const FORCE_LIMBO_HEALTH: i32 = -113;
/// Original W:ET `bg_public.h` cutoff for knife finishes. A 100-point backstab finishes
/// even a freshly wounded player at 0 HP, while lighter hits accumulate normally.
const KNIFE_FORCE_LIMBO_HEALTH: i32 = -75;
/// `G_DamageExt`: a single hit taking more than this on a client gibs outright ("190 is greater
/// than 2x mauser headshot, so headshots don't gib").
const DIRECT_GIB_TAKE: i32 = 190;
/// `G_DamageExt` floor for the health of a freshly killed client.
const MIN_HEALTH: i32 = -999;
/// `P_DamageFeedback`: at most one `EV_PAIN` every 700 ms.
const PAIN_DEBOUNCE_MS: i32 = 700;
/// `P_DamageFeedback` caps `ps.damageCount` at 127.
const MAX_DAMAGE_COUNT: i32 = 127;
/// `g_knockback` default (g_cvars.c).
pub(in crate::vehicles) const G_KNOCKBACK: f32 = 1000.0;
/// `G_DamageExt`: `float mass = 200`.
const KNOCKBACK_MASS: f32 = 200.0;
/// `G_DamageExt`: `knockback = MIN(take, 200)`.
const MAX_KNOCKBACK: i32 = 200;
/// `G_ClampExplosiveKnockbackVelocity`: `KNOCKBACK_EXPLOSION_AIR_MAX_XY * 1000 /
/// KNOCKBACK_EXPLOSION_AIR_MAX_MSEC` (96 u over 200 ms).
pub(in crate::vehicles) const EXPLOSIVE_KNOCKBACK_MAX_XY: f32 = 96.0 * 1000.0 / 200.0;
/// `KNOCKBACK_EXPLOSION_AIR_MAX_Z * 1000 / KNOCKBACK_EXPLOSION_AIR_MAX_MSEC` (64 u over 200 ms).
pub(in crate::vehicles) const EXPLOSIVE_KNOCKBACK_MAX_Z: f32 = 64.0 * 1000.0 / 200.0;

/// `EV_PAIN` (eventParm = health after the hit).
pub(in crate::vehicles) const EV_PAIN: i32 = 63;
/// `EV_GIB_PLAYER` (`otherEntityNum` = body, eventParm = `DirToByte(dir)`).
pub(in crate::vehicles) const EV_GIB_PLAYER: i32 = 73;
/// `EV_MEDIC_CALL` ("Medic!" yell on a revivable death).
pub(in crate::vehicles) const EV_MEDIC_CALL: i32 = 127;

/// `meansOfDeath_t` values the Native host only needs here.
const MOD_GRENADE: i32 = 4;
/// `MOD_FLAMETHROWER` (flame chunks and afterburn).
pub(in crate::vehicles) const MOD_FLAMETHROWER: i32 = 17;
const MOD_MAPMORTAR: i32 = 19;
const MOD_MAPMORTAR_SPLASH: i32 = 20;
const MOD_TELEFRAG: i32 = 31;
/// `MOD_SUICIDE` (`/kill`).
pub(in crate::vehicles) const MOD_SUICIDE: i32 = 33;
const MOD_CRUSH_CONSTRUCTION: i32 = 47;
const MOD_CRUSH_CONSTRUCTIONDEATH: i32 = 48;
const MOD_CRUSH_CONSTRUCTIONDEATH_NOATTACKER: i32 = 49;
/// `MOD_SWITCHTEAM` (`SetTeam`: leaving a team alive; cgame prints no obituary).
pub(in crate::vehicles) const MOD_SWITCHTEAM: i32 = 59;
/// `MOD_BACKSTAB` (`Weapon_Knife` from behind).
pub(in crate::vehicles) const MOD_BACKSTAB: i32 = 65;

/// `modTable[mod].isExplosive`: only explosive damage may take a body past `GIB_HEALTH`.
pub(in crate::vehicles) const fn is_explosive_mod(mod_id: i32) -> bool {
    matches!(
        mod_id,
        MOD_GRENADE
            | mod_::MOD_PANZERFAUST
            | mod_::MOD_GRENADE_LAUNCHER
            | mod_::MOD_GRENADE_PINEAPPLE
            | MOD_MAPMORTAR
            | MOD_MAPMORTAR_SPLASH
            | mod_::MOD_DYNAMITE
            | mod_::MOD_AIRSTRIKE
            | mod_::MOD_ARTY
            | mod_::MOD_EXPLOSIVE
            | mod_::MOD_GPG40
            | mod_::MOD_M7
            | mod_::MOD_LANDMINE
            | mod_::MOD_SATCHEL
            | mod_::MOD_MORTAR
            | mod_::MOD_MORTAR2
            | mod_::MOD_BAZOOKA
    )
}

/// `modTable[mod].noYellMedic`: deaths that never raise `EV_MEDIC_CALL`.
const fn no_yell_medic(mod_id: i32) -> bool {
    matches!(
        mod_id,
        mod_::MOD_UNKNOWN
            | MOD_FLAMETHROWER
            | mod_::MOD_CRUSH
            | MOD_TELEFRAG
            | MOD_SUICIDE
            | MOD_CRUSH_CONSTRUCTION
            | MOD_CRUSH_CONSTRUCTIONDEATH
            | MOD_CRUSH_CONSTRUCTIONDEATH_NOATTACKER
            | MOD_SWITCHTEAM
            | MOD_BACKSTAB
    )
}

/// `G_DamageExt` health bookkeeping: new health of a client at `health` taking `take` points of
/// `mod_id` damage. Bullets and other non-explosive damage stop at `GIB_HEALTH + 1`; any single
/// hit above 190 gibs outright.
pub(in crate::vehicles) const fn damaged_health(health: i32, take: i32, mod_id: i32) -> i32 {
    let mut out = health.saturating_sub(take);
    if out <= GIB_HEALTH && !is_explosive_mod(mod_id) {
        out = GIB_HEALTH + 1;
    }
    if take > DIRECT_GIB_TAKE {
        out = GIB_HEALTH - 1;
    }
    if out < MIN_HEALTH { MIN_HEALTH } else { out }
}

/// Kill-feed cause of a damage event (`meansOfDeath`, weapon icon, and headshot flag).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(in crate::vehicles) struct DamageCause {
    pub mod_id: i32,
    pub weapon: i32,
    pub headshot: bool,
}

impl DamageCause {
    pub(in crate::vehicles) const fn new(mod_id: i32, weapon: i32) -> Self {
        Self {
            mod_id,
            weapon,
            headshot: false,
        }
    }
}

/// `GetWeaponTableData(weapon)->mod` for bullet and melee weapons.
pub(in crate::vehicles) const fn bullet_means_of_death(weapon: i32) -> i32 {
    match weapon {
        WP_KNIFE => mod_::MOD_KNIFE,
        WP_KNIFE_KABAR => mod_::MOD_KNIFE_KABAR,
        WP_LUGER => mod_::MOD_LUGER,
        WP_COLT => mod_::MOD_COLT,
        WP_SILENCER => mod_::MOD_SILENCER,
        WP_SILENCED_COLT => mod_::MOD_SILENCED_COLT,
        WP_AKIMBO_COLT => mod_::MOD_AKIMBO_COLT,
        WP_AKIMBO_LUGER => mod_::MOD_AKIMBO_LUGER,
        WP_AKIMBO_SILENCEDCOLT => mod_::MOD_AKIMBO_SILENCEDCOLT,
        WP_AKIMBO_SILENCEDLUGER => mod_::MOD_AKIMBO_SILENCEDLUGER,
        WP_MP40 => mod_::MOD_MP40,
        WP_THOMPSON => mod_::MOD_THOMPSON,
        WP_STEN => mod_::MOD_STEN,
        WP_MP34 => mod_::MOD_MP34,
        WP_FG42 => mod_::MOD_FG42,
        WP_FG42_SCOPE => mod_::MOD_FG42SCOPE,
        WP_GARAND => mod_::MOD_GARAND,
        WP_GARAND_SCOPE => mod_::MOD_GARAND_SCOPE,
        WP_K43 => mod_::MOD_K43,
        WP_K43_SCOPE => mod_::MOD_K43_SCOPE,
        WP_CARBINE => mod_::MOD_CARBINE,
        WP_KAR98 => mod_::MOD_KAR98,
        WP_MOBILE_MG42 | WP_MOBILE_MG42_SET => mod_::MOD_MOBILE_MG42,
        WP_MOBILE_BROWNING | WP_MOBILE_BROWNING_SET => mod_::MOD_MOBILE_BROWNING,
        _ => mod_::MOD_UNKNOWN,
    }
}

/// One `EV_FIRE_WEAPON*` raised by pmove.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::vehicles) struct FiredShot {
    pub weapon: i32,
    pub event: i32,
    pub parm: i32,
    pub fuse_ms: i32,
    /// Pre-fire `aimSpreadScale` captured before `pm_weapon` added the shot's recoil spike.
    pub aim_spread: i32,
}

/// `vectoangles` of the damage direction as `(damagePitch, damageYaw)` bytes.
pub(super) fn damage_dir_bytes(dir: Vec3) -> (i32, i32) {
    let mut yaw = dir.y.atan2(dir.x).to_degrees();
    if yaw < 0.0 {
        yaw += 360.0;
    }
    let mut pitch = dir.z.atan2(dir.x.hypot(dir.y)).to_degrees();
    if pitch < 0.0 {
        pitch += 360.0;
    }
    let to_byte = |angle: f32| ((angle / 360.0 * 256.0) as i32) & 0xff;
    (to_byte(-pitch), to_byte(yaw))
}

/// `G_DamageExt` knockback input: the attack `dir` (normalized on use; a zero vector stands for
/// ET's `vec3_origin`, which still sets `PMF_TIME_KNOCKBACK` but pushes nothing), the `take` the
/// push scales with (before head-shot, adrenaline and flak-jacket scaling) and
/// `DAMAGE_HALF_KNOCKBACK`. Damage without a direction (`dir == NULL`) passes no `Knockback`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(in crate::vehicles) struct Knockback {
    pub dir: Vec3,
    pub take: i32,
    pub half: bool,
}

/// `G_DamageExt` knockback amount: `MIN(take, 200)`, halved for `DAMAGE_HALF_KNOCKBACK` and
/// halved again while the target holds a `WEAPON_TYPE_SET` weapon. ET keeps it in an `int`, so
/// every halving truncates.
pub(in crate::vehicles) fn knockback_amount(take: i32, half: bool, held_weapon: i32) -> i32 {
    let mut knockback = take.clamp(0, MAX_KNOCKBACK);
    if half {
        knockback /= 2;
    }
    if weapon_has_type(held_weapon, WEAPON_TYPE_SET) {
        knockback /= 2;
    }
    knockback
}

/// `G_DamageExt`: your own grenades, dynamite, rifle grenades and landmines only lift you a
/// quarter as much (`targ == attacker`); the panzerfaust keeps its full vertical push.
const fn self_knockback_damps_vertical(mod_id: i32) -> bool {
    matches!(
        mod_id,
        MOD_GRENADE
            | mod_::MOD_GRENADE_LAUNCHER
            | mod_::MOD_GRENADE_PINEAPPLE
            | mod_::MOD_DYNAMITE
            | mod_::MOD_GPG40
            | mod_::MOD_M7
            | mod_::MOD_LANDMINE
    )
}

/// `G_DamageExt` "figure momentum add": `velocity + dir * g_knockback * knockback / mass`, the
/// self-explosive vertical damping and `G_ClampExplosiveKnockbackVelocity` for explosive MODs.
pub(in crate::vehicles) fn knockback_velocity(
    velocity: Vec3,
    dir: Vec3,
    knockback: i32,
    self_hit: bool,
    mod_id: i32,
) -> Vec3 {
    let dir = if dir.is_finite() {
        dir.normalize_or_zero()
    } else {
        Vec3::ZERO
    };
    let mut out = velocity + dir * (G_KNOCKBACK * knockback as f32 / KNOCKBACK_MASS);
    if self_hit && self_knockback_damps_vertical(mod_id) {
        out.z *= 0.25;
    }
    if is_explosive_mod(mod_id) {
        out.x = out
            .x
            .clamp(-EXPLOSIVE_KNOCKBACK_MAX_XY, EXPLOSIVE_KNOCKBACK_MAX_XY);
        out.y = out
            .y
            .clamp(-EXPLOSIVE_KNOCKBACK_MAX_XY, EXPLOSIVE_KNOCKBACK_MAX_XY);
        out.z = out
            .z
            .clamp(-EXPLOSIVE_KNOCKBACK_MAX_Z, EXPLOSIVE_KNOCKBACK_MAX_Z);
    }
    out
}

impl NativeVehicleGameHost {
    /// `G_DamageExt` for a player: spawn protection, health, `P_DamageFeedback` + `EV_PAIN`,
    /// `player_die` (obituary, "Medic!") and the wounded-body rules: a downed body keeps taking
    /// damage, goes to limbo below the damage type's cutoff and is gibbed at `GIB_HEALTH`.
    /// `from` is the damage source point (shooter eye or blast origin), `None` for world damage.
    /// Returns the damage dealt (`0` when blocked).
    #[allow(clippy::too_many_arguments)]
    pub(in crate::vehicles) fn damage_player(
        &mut self,
        victim: i32,
        attacker: i32,
        damage: i32,
        cause: DamageCause,
        from: Option<Vec3>,
        level_time: i32,
        world: &dyn CollisionWorld,
    ) -> i32 {
        if damage <= 0 {
            return 0;
        }
        let Some(p) = self.players.get_mut(&victim) else {
            return 0;
        };
        // A gibbed body no longer takes damage (`GibEntity`: `takedamage = qfalse`).
        if p.spectator || p.health <= GIB_HEALTH || p.wire_ps.powerups[PW_INVULNERABLE] > level_time
        {
            return 0;
        }
        let take = damage;
        let was_alive = p.health > 0;
        let health_before = p.health;
        // `damage_from` is the attack direction (source -> victim). `P_DamageFeedback` encodes
        // its angles and cgame negates them so the indicator points back at the attacker.
        let dir = from
            .map(|f| p.wire_ps.origin - f)
            .filter(|d| d.is_finite() && d.length_squared() > 1e-6);
        p.health = damaged_health(p.health, take, cause.mod_id);
        p.pm_ps.stats[STAT_HEALTH] = p.health;
        p.wire_ps.stats[STAT_HEALTH] = clamp_i16(p.health);
        if p.health > 0 {
            // `P_DamageFeedback` (skipped once `player_die` has set `PM_DEAD`).
            let (pitch, yaw) = dir.map_or((255, 255), damage_dir_bytes);
            p.wire_ps.damage_pitch = pitch;
            p.wire_ps.damage_yaw = yaw;
            p.wire_ps.damage_count = take.min(MAX_DAMAGE_COUNT);
            p.wire_ps.damage_event = (p.wire_ps.damage_event + 1) & 0xff;
            if level_time > p.pain_debounce_ms {
                p.pain_debounce_ms = level_time.saturating_add(PAIN_DEBOUNCE_MS);
                p.add_client_event(EV_PAIN, p.health);
            }
            self.record_player_damage(victim, attacker, take, level_time);
            return take;
        }
        let gibbed = p.health <= GIB_HEALTH;
        let force_limbo_health = match cause.mod_id {
            mod_::MOD_KNIFE | mod_::MOD_KNIFE_KABAR | MOD_BACKSTAB => KNIFE_FORCE_LIMBO_HEALTH,
            _ => FORCE_LIMBO_HEALTH,
        };
        let past_force_limbo = p.health < force_limbo_health;
        let underwater = p.pm_ps.water_level >= 3;
        let gib_dir = dir.unwrap_or(Vec3::ZERO);
        if was_alive {
            self.record_player_damage(victim, attacker, take.min(health_before.max(0)), level_time);
            // `player_die`.
            self.note_death_anim_context(victim, cause.weapon, from);
            self.kill_player(victim, level_time, world);
            self.record_player_death_and_kill_xp(victim, attacker, cause, level_time);
            self.spawn_obituary(victim, attacker, cause, level_time);
            if gibbed {
                self.gib_player(victim, gib_dir, health_before, level_time);
                self.record_player_gib(victim, attacker, true);
            } else if !no_yell_medic(cause.mod_id)
                && !underwater
                && let Some(p) = self.players.get_mut(&victim)
            {
                p.add_client_event(EV_MEDIC_CALL, 0);
            }
        } else if gibbed {
            // `body_die` / `GibEntity` on a wounded body.
            self.gib_player(victim, gib_dir, health_before, level_time);
            self.record_player_gib(victim, attacker, false);
        } else if past_force_limbo {
            self.force_limbo(victim, level_time);
        }
        take
    }

    /// [`Self::damage_player`] plus the `G_DamageExt` knockback impulse. ET adds the push before
    /// `player_die`, which keeps the velocity, so a killing blow still throws the body. The Native
    /// push is added after the damage; `kill_player` keeps the velocity like `player_die`, so the
    /// result is the same. Riders in a vehicle
    /// and noclip players are never pushed, nor is a body that went to limbo (gibbed). Friendly
    /// fire is off on Native servers, so only self damage reaches here from a teammate, and it
    /// pushes (rocket / grenade jumps).
    #[allow(clippy::too_many_arguments)]
    pub(in crate::vehicles) fn damage_player_ext(
        &mut self,
        victim: i32,
        attacker: i32,
        damage: i32,
        cause: DamageCause,
        from: Option<Vec3>,
        knockback: Option<Knockback>,
        level_time: i32,
        world: &dyn CollisionWorld,
    ) -> i32 {
        // `FL_NO_KNOCKBACK` / noclip / vehicle riders, judged before `player_die` can eject them.
        let knockback = knockback.and_then(|kb| {
            let p = self.players.get(&victim)?;
            if p.seat.is_some() || p.pm_ps.pm_type == PmType::Noclip {
                return None;
            }
            let amount = knockback_amount(kb.take, kb.half, p.pm_ps.weapon);
            (amount > 0).then_some((amount, kb.dir))
        });
        let dealt = self.damage_player(victim, attacker, damage, cause, from, level_time, world);
        if dealt <= 0 {
            return dealt;
        }
        if let Some((amount, dir)) = knockback
            && let Some(p) = self.players.get_mut(&victim)
            && !p.spectator
            && p.seat.is_none()
            && !p.pm_ps.pm_flags.contains(PmFlags::LIMBO)
        {
            let velocity = knockback_velocity(
                p.pm_ps.velocity,
                dir,
                amount,
                victim == attacker,
                cause.mod_id,
            );
            p.pm_ps.velocity = velocity;
            p.wire_ps.velocity = velocity;
            // "set the timer so that the other client can't cancel out the movement immediately"
            if p.pm_ps.pm_time == 0 {
                p.pm_ps.pm_time = (amount * 2).clamp(50, 200);
                p.pm_ps.pm_flags.insert(PmFlags::TIME_KNOCKBACK);
                p.wire_ps.pm_time = p.pm_ps.pm_time;
                p.wire_ps.pm_flags |= PmFlags::TIME_KNOCKBACK.bits() as i32;
            }
        }
        dealt
    }

    /// `GibEntity` (`EV_GIB_PLAYER`) plus the `limbo()` that `ClientThink` forces once health is at
    /// or below `GIB_HEALTH`: the body is hidden from snapshots and can no longer be revived.
    /// `damage` is the victim's health before the gibbing hit (ET passes it as `effect3Time`).
    /// The Native host applies all explosive damage through `G_RadiusDamage`, so the
    /// `G_IsHeavyDirectGib` flag (`weapon`) is always clear.
    pub(in crate::vehicles) fn gib_player(
        &mut self,
        client: i32,
        dir: Vec3,
        damage: i32,
        level_time: i32,
    ) {
        let Some(origin) = self.players.get(&client).map(|p| p.wire_ps.origin) else {
            return;
        };
        let dir = if dir.is_finite() {
            dir.normalize_or_zero()
        } else {
            Vec3::ZERO
        };
        let mut es = temp_event_state(0, origin, EV_GIB_PLAYER, dir_to_byte(dir));
        es.other_entity_num = client;
        es.effect3_time = damage;
        es.weapon = 0;
        if self.ordnance.spawn_temp_event(es, level_time).is_none() {
            tracing::debug!(client, "no free entity slot for a gib event");
        }
        self.force_limbo(client, level_time);
    }

    /// `limbo()` for a downed player: no more revives; the player respawns with their team's
    /// next reinforcement wave (`host/reinforce.rs`). Unlike a voluntary tap out there is no
    /// `respawnTime` lock.
    pub(in crate::vehicles) fn force_limbo(&mut self, client: i32, _now: i32) {
        let Some(p) = self.players.get_mut(&client) else {
            return;
        };
        if p.spectator || p.health > 0 || p.pm_ps.pm_flags.contains(PmFlags::LIMBO) {
            return;
        }
        p.pm_ps.pm_flags.insert(PmFlags::LIMBO);
        p.wire_ps.pm_flags |= PmFlags::LIMBO.bits() as i32;
        p.animate_corpse();
    }

    /// `Cmd_Kill_f`: a living player dies by `MOD_SUICIDE` (obituary) and goes straight to limbo;
    /// a wounded player just taps out (no second death, timer or ticket).
    pub(in crate::vehicles) fn cmd_kill(
        &mut self,
        client: i32,
        now: i32,
        world: &dyn CollisionWorld,
    ) {
        let Some(health) = self
            .players
            .get(&client)
            .filter(|p| !p.spectator)
            .map(|p| p.health)
        else {
            return;
        };
        if health <= 0 {
            self.force_limbo(client, now);
            return;
        }
        self.kill_player(client, now, world);
        let cause = DamageCause::new(MOD_SUICIDE, 0);
        self.record_player_death_and_kill_xp(client, client, cause, now);
        self.spawn_obituary(client, client, cause, now);
        self.force_limbo(client, now);
    }

    /// `EV_OBITUARY` temp entity for the kill feed, sent to every client like ET's
    /// `G_TempEntityNotLinked` + `SVF_BROADCAST`.
    pub(in crate::vehicles) fn spawn_obituary(
        &mut self,
        victim: i32,
        attacker: i32,
        cause: DamageCause,
        level_time: i32,
    ) {
        tracing::info!(
            victim,
            attacker,
            mod_id = cause.mod_id,
            weapon = cause.weapon,
            headshot = cause.headshot,
            "obituary"
        );
        let origin = self
            .players
            .get(&victim)
            .map_or(Vec3::ZERO, |p| p.wire_ps.origin);
        let mut es = temp_event_state(0, origin, EV_OBITUARY, cause.mod_id);
        es.other_entity_num = victim;
        es.other_entity_num2 = if self.players.contains_key(&attacker) {
            attacker
        } else {
            ENTITYNUM_WORLD
        };
        es.weapon = cause.weapon;
        es.loop_sound = i32::from(cause.headshot);
        if self
            .ordnance
            .spawn_broadcast_event(es, level_time)
            .is_none()
        {
            tracing::debug!(victim, attacker, "no free entity slot for an obituary");
        }
    }
}
