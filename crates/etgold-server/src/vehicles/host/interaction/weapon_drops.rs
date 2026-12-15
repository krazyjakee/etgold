//! Dropped weapons (ET:Legacy g_items.c `G_DropWeapon` / `LaunchItem` / `Pickup_Weapon`,
//! g_combat.c `TossWeapons`, g_cmds.c `Do_Activate_f`).
//!
//! * Going to limbo with a body (tap out, forced limbo, but not a gib or a team switch) and
//!   disconnecting outside limbo toss the primary weapon with its clip (plus the reserve for
//!   clipless weapons, plus the rifle grenades of a KAR98 / Carbine). It sinks after 30 s.
//! * Activate on a dropped weapon within `CH_ACTIVATE_DIST` picks it up: one already carried
//!   only adds its ammo, otherwise it is swapped for the current primary if the class can use it
//!   (or its other-team equivalent), at most once a second (`dropWeaponTime`).
//! * Touching a dropped weapon the player already carries takes its ammo (`Touch_Item_Auto`
//!   with the default `cg_autoactivate 1`); anything else needs Activate.

use etgold_physics::bg_classes::{self, TEAM_ALLIES, TEAM_AXIS, WP_CARBINE, WP_KAR98};
use etgold_physics::weapon::{WEAPON_TYPE_RIFLENADE, WEAPON_TYPE_SCOPED, WEAPON_TYPE_SET};
use etgold_physics::{
    CollisionWorld, ENTITYNUM_NONE, MASK_SOLID, PmFlags, STAND_MAXS, STAND_MINS, WeaponState,
    angle_vectors, bg_add_predictable_event, owns_weapon, weapon_entry, weapon_has_type,
};
use glam::Vec3;

use super::super::NativeVehicleGameHost;
use crate::interest::EntityTeam;
use crate::vehicles::combat::GIB_HEALTH;
use crate::vehicles::ordnance::{
    self, BounceProfile, DroppedWeapon, EV_ITEM_PICKUP, ITEM_MAXS, ITEM_MINS, Motion, Path,
    WEAPON_DROP_LIFETIME_MS, weapon_item_index,
};
use crate::vehicles::player::NativePlayer;
use crate::vehicles::{aabb_overlaps, ray_aabb_distance, sync_pmove_weapon_state, weapon_slot};

/// `CH_ACTIVATE_DIST`: Activate reach from the eye.
pub(in crate::vehicles) const CH_ACTIVATE_DIST: f32 = 96.0;
/// `Pickup_Weapon`: no second weapon swap within this long of the last (`dropWeaponTime`).
pub(in crate::vehicles) const WEAPON_SWAP_COOLDOWN_MS: i32 = 1_000;
/// Dropped weapons land like the other dropped items (`G_BounceItem`).
const WEAPON_DROP_BOUNCE: BounceProfile = BounceProfile {
    restitution: 0.18,
    friction: 0.35,
    stop_speed: 65.0,
};
/// Dropped weapons one map may hold; the oldest sinks first beyond this.
const MAX_WEAPON_DROPS: usize = 64;

const fn team_id(team: EntityTeam) -> i32 {
    if matches!(team, EntityTeam::Allies) {
        TEAM_ALLIES
    } else {
        TEAM_AXIS
    }
}

fn set_weapon_bit(weapons: &mut [i32; 2], weapon: i32, on: bool) {
    if let Ok(w) = usize::try_from(weapon)
        && w < 64
    {
        let bit = 1i32 << (w % 32);
        if on {
            weapons[w / 32] |= bit;
        } else {
            weapons[w / 32] &= !bit;
        }
    }
}

/// The alternate mode that comes and goes with `weapon` (rifle grenade, scope, set MG / mortar).
fn linked_alt(weapon: i32) -> Option<i32> {
    let alt = weapon_entry(weapon).weap_alts;
    let mask = WEAPON_TYPE_RIFLENADE | WEAPON_TYPE_SCOPED | WEAPON_TYPE_SET;
    (alt > 0 && weapon_has_type(alt, mask)).then_some(alt)
}

/// `G_GetPrimaryWeaponForClient`: the first class primary (either team's list) the player owns.
pub(in crate::vehicles) fn primary_weapon_of(p: &NativePlayer) -> i32 {
    if p.spectator || p.team == EntityTeam::Neutral {
        return 0;
    }
    [TEAM_AXIS, TEAM_ALLIES]
        .into_iter()
        .flat_map(|team| bg_classes::player_class_def(team, p.player_class).primary)
        .map(|cw| cw.weapon)
        .find(|&w| w > 0 && owns_weapon(p.pm_ps.weapons, w))
        .unwrap_or(0)
}

/// `G_CanPickupWeapon`: not while reloading or with a hot weapon, and only a primary of the
/// player's class (the other team's weapon counts as its own-team equivalent).
fn can_pickup_weapon(p: &NativePlayer, weapon: i32) -> bool {
    if p.pm_ps.weaponstate == WeaponState::Reloading as i32 {
        return false;
    }
    if p.pm_ps.cur_weap_heat > 0 && p.pm_ps.weapon_time > 0 {
        return false;
    }
    let equivalent = bg_classes::team_equivalent_weapon(weapon);
    bg_classes::player_class_def(team_id(p.team), p.player_class)
        .primary
        .iter()
        .any(|cw| cw.weapon > 0 && (cw.weapon == weapon || cw.weapon == equivalent))
}

/// `Add_Ammo(ent, weapon, count, qfalse)`: reserve ammo, capped at `maxAmmo`.
fn add_ammo(p: &mut NativePlayer, weapon: i32, count: i32) {
    let ammo_index = weapon_entry(weapon).ammo_index;
    let max = weapon_entry(ammo_index).max_ammo.max(0);
    let slot = weapon_slot(ammo_index);
    p.pm_ps.ammo[slot] = p.pm_ps.ammo[slot].saturating_add(count.max(0)).min(max);
}

/// `G_AddEvent(other, EV_ITEM_PICKUP, modelindex)` on the picker and the wire sync.
fn pickup_feedback(p: &mut NativePlayer, weapon: i32) {
    let item = weapon_item_index(weapon).unwrap_or(0);
    bg_add_predictable_event(&mut p.pm_ps, EV_ITEM_PICKUP, item);
    p.push_entity_event(EV_ITEM_PICKUP, item);
    sync_pmove_weapon_state(&p.pm_ps, &mut p.wire_ps, p.health);
}

impl NativeVehicleGameHost {
    /// `G_DropWeapon`: throw `weapon` 64 u ahead (pitch clamped to +-30) and take it, its linked
    /// alternate mode and its clip off the player. Returns the dropped item's entity number.
    pub(in crate::vehicles) fn drop_weapon(
        &mut self,
        client: i32,
        weapon: i32,
        now: i32,
        world: &dyn CollisionWorld,
    ) -> Option<i32> {
        weapon_item_index(weapon)?;
        let p = self.players.get(&client)?;
        if !owns_weapon(p.pm_ps.weapons, weapon) {
            return None;
        }
        let (origin, view_height, mut angles) =
            (p.pm_ps.origin, p.pm_ps.view_height, p.pm_ps.view_angles);
        if !origin.is_finite() || !angles.is_finite() {
            return None;
        }
        angles.x = angles.x.clamp(-30.0, 30.0);
        let yaw = angles.y;
        let (forward, _, _) = angle_vectors(angles);
        let mut offset = forward * 64.0;
        offset.z += view_height as f32 / 2.0;
        let mut velocity = forward * 75.0;
        // `random()` in `[0, 1]`.
        velocity.z += 50.0 + (self.crandom() + 1.0) * 0.5 * 35.0;
        let tr = world.trace_world_and_entities(
            origin,
            origin + offset,
            ITEM_MINS,
            ITEM_MAXS,
            ENTITYNUM_NONE,
            MASK_SOLID,
            false,
        );
        let start = if tr.start_solid || tr.all_solid {
            origin
        } else {
            tr.end_pos
        };

        if self.ordnance.weapon_drops.len() >= MAX_WEAPON_DROPS {
            let gone = self.ordnance.weapon_drops.remove(0);
            self.ordnance.pool.free(gone.entity_num, now);
        }
        let Some(entity_num) = self.ordnance.pool.alloc(now) else {
            tracing::warn!(
                client,
                weapon,
                "entity pool exhausted; dropped weapon discarded"
            );
            return None;
        };
        let p = self.players.get_mut(&client)?;
        let wd = weapon_entry(weapon);
        let clip = weapon_slot(wd.clip_index);
        let reserve = weapon_slot(wd.ammo_index);
        let count = if wd.use_clip {
            p.pm_ps.ammoclip[clip]
        } else {
            p.pm_ps.ammo[reserve].saturating_add(p.pm_ps.ammoclip[clip])
        };
        let alt_ammo = if weapon == WP_KAR98 || weapon == WP_CARBINE {
            p.pm_ps.ammo[weapon_slot(weapon_entry(wd.weap_alts).ammo_index)]
        } else {
            0
        };
        set_weapon_bit(&mut p.pm_ps.weapons, weapon, false);
        p.stats.info_dirty |= self.loadout_limits.is_some();
        let alt = linked_alt(weapon);
        if let Some(alt) = alt {
            set_weapon_bit(&mut p.pm_ps.weapons, alt, false);
        }
        if p.pm_ps.weapon == weapon || alt == Some(p.pm_ps.weapon) {
            p.pm_ps.weapon = 0;
        }
        p.pm_ps.ammoclip[clip] = 0;
        sync_pmove_weapon_state(&p.pm_ps, &mut p.wire_ps, p.health);

        self.ordnance.weapon_drops.push(DroppedWeapon {
            entity_num,
            owner: client,
            weapon,
            count: count.max(0),
            alt_ammo: alt_ammo.max(0),
            yaw,
            path: Path::gravity(start, velocity, now),
            origin: start,
            last_step_ms: now,
            expire_at_ms: now.saturating_add(WEAPON_DROP_LIFETIME_MS),
        });
        Some(entity_num)
    }

    /// `TossWeapons`: drop the primary weapon of `client` (if any).
    pub(in crate::vehicles) fn toss_primary_weapon(
        &mut self,
        client: i32,
        now: i32,
        world: &dyn CollisionWorld,
    ) -> Option<i32> {
        let primary = self.players.get(&client).map_or(0, primary_weapon_of);
        if primary == 0 {
            return None;
        }
        self.drop_weapon(client, primary, now, world)
    }

    /// `limbo(ent, makeCorpse)` -> `TossWeapons`: every player that went to limbo since the last
    /// frame with a body (not gibbed, not a team switch, which enters limbo at `GIB_HEALTH`)
    /// tosses the primary weapon once per life.
    pub(in crate::vehicles) fn toss_limbo_weapons(&mut self, now: i32, world: &dyn CollisionWorld) {
        let mut tossers: Vec<i32> = Vec::new();
        for (&cid, p) in &mut self.players {
            if p.spectator || p.limbo_weapon_tossed || !p.pm_ps.pm_flags.contains(PmFlags::LIMBO) {
                continue;
            }
            p.limbo_weapon_tossed = true;
            if p.health > GIB_HEALTH {
                tossers.push(cid);
            }
        }
        tossers.sort_unstable();
        for cid in tossers {
            self.toss_primary_weapon(cid, now, world);
        }
    }

    /// `ClientDisconnect` -> `TossWeapons` for a player not already in limbo.
    pub(in crate::vehicles) fn toss_weapon_on_disconnect(
        &mut self,
        client: i32,
        now: i32,
        world: &dyn CollisionWorld,
    ) {
        let tosses = self.players.get(&client).is_some_and(|p| {
            !p.spectator && !p.pm_ps.pm_flags.contains(PmFlags::LIMBO) && !p.limbo_weapon_tossed
        });
        if tosses {
            self.toss_primary_weapon(client, now, world);
        }
    }

    /// `Cmd_Activate_f` -> `Do_Activate_f` on an `ET_ITEM`: the nearest dropped weapon the view
    /// ray hits within [`CH_ACTIVATE_DIST`] before any wall. Returns whether one was targeted
    /// (Activate is then spent on it, picked up or not).
    pub(in crate::vehicles) fn activate_weapon_drop(
        &mut self,
        client: i32,
        now: i32,
        world: &dyn CollisionWorld,
    ) -> bool {
        let Some(entity_num) = self.targeted_drop(client, world).map(|d| d.entity_num) else {
            return false;
        };
        self.pickup_weapon_drop(client, entity_num, now, world);
        true
    }

    pub(super) fn can_activate_drop(
        &self,
        client: i32,
        now: i32,
        world: &dyn CollisionWorld,
    ) -> bool {
        let Some(drop) = self.targeted_drop(client, world) else {
            return false;
        };
        self.players.get(&client).is_some_and(|p| {
            owns_weapon(p.pm_ps.weapons, drop.weapon)
                || self.can_swap_drop(client, p, drop.weapon, now)
        })
    }

    fn can_swap_drop(&self, client: i32, p: &NativePlayer, weapon: i32, now: i32) -> bool {
        now.saturating_sub(p.drop_weapon_ms) >= WEAPON_SWAP_COOLDOWN_MS
            && !weapon_has_type(p.pm_ps.weapon, WEAPON_TYPE_SET)
            && can_pickup_weapon(p, weapon)
            && self.weapon_refusal(client, p.team, weapon).is_none()
    }

    fn targeted_drop(&self, client: i32, world: &dyn CollisionWorld) -> Option<&DroppedWeapon> {
        let (eye, angles) = self
            .players
            .get(&client)
            .filter(|p| !p.spectator && p.health > 0 && p.seat.is_none())
            .map(|p| {
                let eye = p.pm_ps.origin + Vec3::new(0.0, 0.0, p.pm_ps.view_height as f32);
                (eye, p.pm_ps.view_angles)
            })?;
        if self.ordnance.weapon_drops.is_empty() || !eye.is_finite() || !angles.is_finite() {
            return None;
        }
        let (forward, _, _) = angle_vectors(angles);
        // Check ray-AABB intersections against dropped weapons before tracing world geometry;
        // only trace for occlusion if at least one drop lies on the 96-unit view ray.
        let mut nearest: Option<(f32, &DroppedWeapon)> = None;
        for d in &self.ordnance.weapon_drops {
            let (mins, maxs) = (d.origin + ITEM_MINS, d.origin + ITEM_MAXS);
            if let Some(dist) = ray_aabb_distance(eye, forward, mins, maxs, CH_ACTIVATE_DIST)
                && nearest.is_none_or(|(best_d, _)| dist.total_cmp(&best_d).is_lt())
            {
                nearest = Some((dist, d));
            }
        }
        let (nearest_dist, nearest_drop) = nearest?;
        let tr = world.trace_world_and_entities(
            eye,
            eye + forward * CH_ACTIVATE_DIST,
            Vec3::ZERO,
            Vec3::ZERO,
            ENTITYNUM_NONE,
            MASK_SOLID,
            false,
        );
        let reach = CH_ACTIVATE_DIST * tr.fraction.clamp(0.0, 1.0);
        (nearest_dist <= reach).then_some(nearest_drop)
    }

    /// `Pickup_Weapon` of the dropped weapon `entity_num` by `client`; returns whether it was
    /// taken (and removed from the world).
    pub(in crate::vehicles) fn pickup_weapon_drop(
        &mut self,
        client: i32,
        entity_num: i32,
        now: i32,
        world: &dyn CollisionWorld,
    ) -> bool {
        let Some(drop) = self
            .ordnance
            .weapon_drops
            .iter()
            .find(|d| d.entity_num == entity_num)
            .cloned()
        else {
            return false;
        };
        let Some(p) = self.players.get(&client) else {
            return false;
        };
        if p.spectator || p.health <= 0 || p.seat.is_some() {
            return false;
        }
        if owns_weapon(p.pm_ps.weapons, drop.weapon) {
            // Already carried: only its ammo (no drop / pickup "quick reload").
            let Some(p) = self.players.get_mut(&client) else {
                return false;
            };
            add_ammo(p, drop.weapon, drop.count);
            if drop.alt_ammo != 0 {
                add_ammo(p, weapon_entry(drop.weapon).weap_alts, drop.alt_ammo);
            }
            pickup_feedback(p, drop.weapon);
        } else {
            if !self.can_swap_drop(client, p, drop.weapon, now) {
                return false;
            }
            let primary = primary_weapon_of(p);
            if primary != 0 {
                self.drop_weapon(client, primary, now, world);
            }
            let Some(p) = self.players.get_mut(&client) else {
                return false;
            };
            p.drop_weapon_ms = now;
            set_weapon_bit(&mut p.pm_ps.weapons, drop.weapon, true);
            p.stats.info_dirty |= self.loadout_limits.is_some();
            if let Some(alt) = linked_alt(drop.weapon) {
                set_weapon_bit(&mut p.pm_ps.weapons, alt, true);
            }
            let wd = weapon_entry(drop.weapon);
            let (clip, reserve) = (weapon_slot(wd.clip_index), weapon_slot(wd.ammo_index));
            p.pm_ps.ammoclip[clip] = 0;
            p.pm_ps.ammo[reserve] = 0;
            if wd.use_clip {
                p.pm_ps.ammoclip[clip] = drop.count;
            } else {
                p.pm_ps.ammo[reserve] = drop.count;
            }
            if drop.alt_ammo != 0 {
                let alt_reserve = weapon_slot(weapon_entry(wd.weap_alts).ammo_index);
                p.pm_ps.ammo[alt_reserve] = drop.alt_ammo;
            }
            // The swap took the weapon out of the player's hands: hold the new one.
            if p.pm_ps.weapon == 0 {
                p.pm_ps.weapon = drop.weapon;
            }
            pickup_feedback(p, drop.weapon);
        }
        self.ordnance
            .weapon_drops
            .retain(|d| d.entity_num != entity_num);
        self.ordnance.pool.free(entity_num, now);
        true
    }

    /// Fly, bounce and sink dropped weapons; a player touching one they already carry takes
    /// its ammo (`Touch_Item_Auto`).
    pub(in crate::vehicles) fn run_weapon_drops(&mut self, now: i32, world: &dyn CollisionWorld) {
        let drops = std::mem::take(&mut self.ordnance.weapon_drops);
        let mut kept = Vec::with_capacity(drops.len());
        let mut touched: Vec<(i32, i32)> = Vec::new();
        for mut drop in drops {
            let motion = ordnance::step_body(
                &mut drop.path,
                &mut drop.origin,
                &mut drop.last_step_ms,
                now,
                (ITEM_MINS, ITEM_MAXS),
                Some(WEAPON_DROP_BOUNCE),
                world,
                &[],
                -1,
                ENTITYNUM_NONE,
            );
            if matches!(motion, Motion::Lost) || now >= drop.expire_at_ms {
                self.ordnance.pool.free(drop.entity_num, now);
                continue;
            }
            if !drop.path.is_moving()
                && ordnance::support_entity(world, drop.origin, (ITEM_MINS, ITEM_MAXS)).is_none()
            {
                drop.path = Path::gravity(drop.origin, Vec3::ZERO, now);
            }
            let (item_mins, item_maxs) = (drop.origin + ITEM_MINS, drop.origin + ITEM_MAXS);
            let toucher = self
                .players
                .iter()
                .filter(|&(_, p)| {
                    if p.spectator || p.health <= 0 || p.seat.is_some() {
                        return false;
                    }
                    if !owns_weapon(p.pm_ps.weapons, drop.weapon) {
                        return false;
                    }
                    let (mins, maxs) = if p.pm_ps.maxs.z > p.pm_ps.mins.z {
                        (p.pm_ps.mins, p.pm_ps.maxs)
                    } else {
                        (STAND_MINS, STAND_MAXS)
                    };
                    let o = p.pm_ps.origin;
                    aabb_overlaps(item_mins, item_maxs, o + mins, o + maxs)
                })
                .map(|(&cid, _)| cid)
                .min();
            if let Some(cid) = toucher {
                touched.push((cid, drop.entity_num));
            }
            kept.push(drop);
        }
        kept.append(&mut self.ordnance.weapon_drops);
        self.ordnance.weapon_drops = kept;
        for (cid, entity_num) in touched {
            self.pickup_weapon_drop(cid, entity_num, now, world);
        }
    }
}
