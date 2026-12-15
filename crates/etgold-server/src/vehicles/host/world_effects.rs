//! World damage for Native host players (g_active.c): `G_FallDamage` for the pmove landing
//! events and `P_WorldEffects` drowning, slime and lava.

use etgold_physics::{
    CONTENTS_LAVA, CONTENTS_SLIME, CollisionWorld, ENTITYNUM_WORLD, EV_FALL_DMG_10, EV_FALL_DMG_15,
    EV_FALL_DMG_25, EV_FALL_DMG_50, EV_FALL_NDIE, PmFlags, STAT_AIRLEFT,
};

use super::NativeVehicleGameHost;
use crate::vehicles::combat::{DamageCause, GIB_HEALTH};
use crate::vehicles::ordnance::{EV_GENERAL_SOUND, temp_event_state};

/// `MOD_WATER` (drowned).
pub(in crate::vehicles) const MOD_WATER: i32 = 27;
/// `MOD_SLIME`.
pub(in crate::vehicles) const MOD_SLIME: i32 = 28;
/// `MOD_LAVA`.
pub(in crate::vehicles) const MOD_LAVA: i32 = 29;
/// `MOD_FALLING`.
pub(in crate::vehicles) const MOD_FALLING: i32 = 32;

/// `UNDERWATER_DAMAGE`: the drowning damage ramp restarts here on surfacing.
pub(in crate::vehicles) const UNDERWATER_DAMAGE: i32 = 2;
/// `P_WorldEffects` caps the per-second drowning damage at 15.
const MAX_DROWN_DAMAGE: i32 = 15;
/// One drowning hit per second once the breath is gone (`airOutTime += 1000`).
const DROWN_INTERVAL_MS: i32 = 1_000;
/// `FORCE_LIMBO_HEALTH`: bodies below this no longer drown.
const FORCE_LIMBO_HEALTH: i32 = -113;
/// `30 * waterlevel` lava damage per pain debounce.
const LAVA_DAMAGE_PER_LEVEL: i32 = 30;
/// `pain_debounce_time = level.time + 200`: world damage replaces the normal pain sound.
const WORLD_PAIN_DEBOUNCE_MS: i32 = 200;

/// `gameSounds_t` indices (`EV_GENERAL_SOUND` eventParm, bg_public.h).
const GAMESOUND_PLAYER_GURP1: i32 = 1;
const GAMESOUND_PLAYER_GURP2: i32 = 2;
const GAMESOUND_PLAYER_BUBBLE: i32 = 3;

/// `ClientEvents`: the pmove landing events that hurt (`EV_FALL_SHORT` / `_MEDIUM` / `_FAR` don't).
pub(in crate::vehicles) const fn is_fall_damage_event(event: i32) -> bool {
    matches!(
        event,
        EV_FALL_NDIE | EV_FALL_DMG_10 | EV_FALL_DMG_15 | EV_FALL_DMG_25 | EV_FALL_DMG_50
    )
}

/// `G_FallDamage` amounts. `EV_FALL_NDIE` (death pits) always gibs: `GIB_DAMAGE(health)` on a
/// living player, `-GIB_HEALTH + 1` on a wounded body.
pub(in crate::vehicles) const fn fall_damage(event: i32, health: i32) -> i32 {
    match event {
        EV_FALL_NDIE if health > 0 => health - GIB_HEALTH + 1,
        EV_FALL_NDIE => -GIB_HEALTH + 1,
        EV_FALL_DMG_50 => 50,
        EV_FALL_DMG_25 => 25,
        EV_FALL_DMG_15 => 15,
        EV_FALL_DMG_10 => 10,
        _ => 5,
    }
}

impl NativeVehicleGameHost {
    /// `G_FallDamage` for one `EV_FALL_*` event from the pmove event window (`ClientEvents`):
    /// world damage with `MOD_FALLING`, no attacker, direction or knockback, and no normal pain
    /// sound (cgame plays the landing pain from the event itself).
    pub(in crate::vehicles) fn apply_fall_damage(
        &mut self,
        client: i32,
        event: i32,
        level_time: i32,
        world: &dyn CollisionWorld,
    ) {
        if !is_fall_damage_event(event) {
            return;
        }
        let Some(p) = self.players.get_mut(&client) else {
            return;
        };
        if p.spectator || p.seat.is_some() {
            return;
        }
        let damage = fall_damage(event, p.health);
        p.pain_debounce_ms = level_time.saturating_add(WORLD_PAIN_DEBOUNCE_MS);
        let _ = self.damage_player(
            client,
            ENTITYNUM_WORLD,
            damage,
            DamageCause::new(MOD_FALLING, 0),
            None,
            level_time,
            world,
        );
    }

    /// `ClientEndFrame` -> `P_WorldEffects` for every player, once per server frame.
    pub(in crate::vehicles) fn player_world_effects(
        &mut self,
        level_time: i32,
        world: &dyn CollisionWorld,
    ) {
        let mut wet_clients = std::mem::take(&mut self.world_effects_scratch);
        wet_clients.clear();
        for (&cid, p) in &mut self.players {
            let active =
                !p.spectator && !p.pm_ps.pm_flags.contains(PmFlags::LIMBO) && p.seat.is_none();
            if active && p.pm_ps.water_level > 0 {
                wet_clients.push(cid);
            } else {
                p.air_out_ms = level_time.saturating_add(p.pm_ps.stats[STAT_AIRLEFT].max(0));
                p.drown_damage = UNDERWATER_DAMAGE;
            }
        }
        if !wet_clients.is_empty() {
            wet_clients.sort_unstable();
            for &client in &wet_clients {
                self.player_world_effects_for(client, level_time, world);
            }
        }
        self.world_effects_scratch = wet_clients;
    }

    /// `P_WorldEffects`: while the head is under water (`waterlevel == 3`) and the breath has run
    /// out (`airOutTime`), drown once a second for 4, 6, ... up to 15 damage (`MOD_WATER`, or
    /// `MOD_SLIME` in slime) with a gurp instead of the pain sound; out of the water the clock
    /// follows `STAT_AIRLEFT` and the ramp resets. Any depth of lava burns `30 * waterlevel` per
    /// pain debounce. Spectators and limbo players take the `SpectatorClientEndFrame` path, and
    /// vehicle riders (no pmove, so a stale water level) only keep their air clock fresh.
    fn player_world_effects_for(&mut self, client: i32, now: i32, world: &dyn CollisionWorld) {
        let mut gurp = None;
        let mut drown = None;
        let (water_level, water_type) = {
            let Some(p) = self.players.get_mut(&client) else {
                return;
            };
            let active =
                !p.spectator && !p.pm_ps.pm_flags.contains(PmFlags::LIMBO) && p.seat.is_none();
            let water_level = if active { p.pm_ps.water_level } else { 0 };
            if water_level == 3 {
                if p.air_out_ms < now {
                    p.air_out_ms = p.air_out_ms.saturating_add(DROWN_INTERVAL_MS);
                    if p.health >= FORCE_LIMBO_HEALTH {
                        p.drown_damage = (p.drown_damage + 2).min(MAX_DROWN_DAMAGE);
                        if p.health > 0 {
                            gurp = Some((p.wire_ps.origin, p.health <= p.drown_damage));
                            p.pain_debounce_ms = now.saturating_add(WORLD_PAIN_DEBOUNCE_MS);
                        }
                        let mod_id = if p.pm_ps.water_type & CONTENTS_SLIME != 0 {
                            MOD_SLIME
                        } else {
                            MOD_WATER
                        };
                        drown = Some((p.drown_damage, mod_id));
                    }
                }
            } else {
                p.air_out_ms = now.saturating_add(p.pm_ps.stats[STAT_AIRLEFT].max(0));
                p.drown_damage = UNDERWATER_DAMAGE;
            }
            if !active {
                return;
            }
            (water_level, p.pm_ps.water_type)
        };

        if let Some((origin, last_breath)) = gurp {
            let sound = if last_breath {
                GAMESOUND_PLAYER_BUBBLE
            } else if self.crandom() < 0.0 {
                GAMESOUND_PLAYER_GURP1
            } else {
                GAMESOUND_PLAYER_GURP2
            };
            let es = temp_event_state(0, origin, EV_GENERAL_SOUND, sound);
            if self.ordnance.spawn_temp_event(es, now).is_none() {
                tracing::debug!(client, "no free entity slot for a drowning sound");
            }
        }
        if let Some((damage, mod_id)) = drown {
            let cause = DamageCause::new(mod_id, 0);
            let _ = self.damage_player(client, ENTITYNUM_WORLD, damage, cause, None, now, world);
        }

        // Sizzle damage.
        if water_level > 0
            && water_type & CONTENTS_LAVA != 0
            && self
                .players
                .get(&client)
                .is_some_and(|p| p.health > 0 && p.pain_debounce_ms <= now)
        {
            let cause = DamageCause::new(MOD_LAVA, 0);
            let damage = LAVA_DAMAGE_PER_LEVEL * water_level;
            let _ = self.damage_player(client, ENTITYNUM_WORLD, damage, cause, None, now, world);
        }
    }
}
