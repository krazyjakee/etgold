use etgold_physics::bg_classes::{
    WP_AKIMBO_COLT, WP_AKIMBO_LUGER, WP_AKIMBO_SILENCEDCOLT, WP_AKIMBO_SILENCEDLUGER, WP_CARBINE,
    WP_COLT, WP_FG42, WP_FG42_SCOPE, WP_GARAND, WP_GARAND_SCOPE, WP_K43, WP_K43_SCOPE, WP_KAR98,
    WP_KNIFE, WP_KNIFE_KABAR, WP_LUGER, WP_MOBILE_BROWNING, WP_MOBILE_BROWNING_SET, WP_MOBILE_MG42,
    WP_MOBILE_MG42_SET, WP_MP34, WP_MP40, WP_SILENCED_COLT, WP_SILENCER, WP_STEN, WP_THOMPSON,
};
use etgold_physics::{CollisionWorld, ENTITYNUM_WORLD, STAT_HEALTH};
use glam::Vec3;

use super::super::ordnance::{
    EV_OBITUARY, PW_INVULNERABLE, means_of_death as mod_, temp_event_state,
};
use super::super::{NativeVehicleGameHost, clamp_i16};

/// An obituary is placed halfway between attacker and victim beyond this distance so both see it
/// through the distance-culled Native interest engine.
const OBITUARY_MIDPOINT_DISTANCE: f32 = 4096.0;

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

impl NativeVehicleGameHost {
    /// `G_Damage` for a player: spawn protection, health, `P_DamageFeedback`, death and obituary.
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
        if p.spectator || p.health <= 0 || p.wire_ps.powerups[PW_INVULNERABLE] > level_time {
            return 0;
        }
        p.health = (p.health - damage).max(0);
        p.pm_ps.stats[STAT_HEALTH] = p.health;
        p.wire_ps.stats[STAT_HEALTH] = clamp_i16(p.health);
        let dir = from.map(|f| f - p.wire_ps.origin);
        let (pitch, yaw) = match dir {
            Some(d) if d.is_finite() && d.length_squared() > 1e-6 => damage_dir_bytes(d),
            _ => (255, 255),
        };
        p.wire_ps.damage_pitch = pitch;
        p.wire_ps.damage_yaw = yaw;
        p.wire_ps.damage_count = damage.min(255);
        p.wire_ps.damage_event = (p.wire_ps.damage_event + 1) & 0xff;
        if p.health <= 0 {
            self.kill_player(victim, level_time, world);
            self.spawn_obituary(victim, attacker, cause, level_time);
        }
        damage
    }

    /// `EV_OBITUARY` temp entity for the kill feed.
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
        let victim_origin = self
            .players
            .get(&victim)
            .map_or(Vec3::ZERO, |p| p.wire_ps.origin);
        let attacker_origin = self
            .players
            .get(&attacker)
            .filter(|_| attacker != victim)
            .map(|p| p.wire_ps.origin);
        let origin = match attacker_origin {
            Some(a) if a.distance(victim_origin) > OBITUARY_MIDPOINT_DISTANCE => {
                (a + victim_origin) * 0.5
            }
            _ => victim_origin,
        };
        let mut es = temp_event_state(0, origin, EV_OBITUARY, cause.mod_id);
        es.other_entity_num = victim;
        es.other_entity_num2 = if self.players.contains_key(&attacker) {
            attacker
        } else {
            ENTITYNUM_WORLD
        };
        es.weapon = cause.weapon;
        es.loop_sound = i32::from(cause.headshot);
        if self.ordnance.spawn_temp_event(es, level_time).is_none() {
            tracing::debug!(victim, attacker, "no free entity slot for an obituary");
        }
    }
}
