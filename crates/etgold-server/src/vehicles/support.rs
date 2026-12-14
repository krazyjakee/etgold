//! Native host class support abilities: medic health packs, syringe revives, medic regeneration,
//! and the ET team max-health bonus; field ops ammo packs; spawn protection and the wounded /
//! tap-out window before respawn.

/// Per-team airstrike / artillery rate limits and fire missions.
pub(in crate::vehicles) mod fire_support;

use etgold_physics::bg_classes::{self, PC_MEDIC, TEAM_ALLIES, TEAM_AXIS};
use etgold_physics::weapon::{WEAPON_TYPE_GRENADE, WEAPON_TYPE_SYRINGUE};
use etgold_physics::{
    CollisionWorld, ENTITYNUM_NONE, EntityFlags, MASK_SOLID, MAX_WEAPONS, PmFlags, PmType,
    PmovePlayerState, STAND_MAXS, STAND_MINS, STAT_HEALTH, WP_NUM_WEAPONS, WeaponState,
    angle_vectors, bg_add_predictable_event, owns_weapon, snap_vector, weapon_entry,
};
use glam::Vec3;

use super::host::xp_stats::{
    SK_BATTLE_SENSE, SK_FIRST_AID, SK_SIGNALS, WS_SYRINGE, sync_player_xp_to_ps,
};
use super::ordnance::{
    self, BounceProfile, DroppedPack, EV_ITEM_PICKUP, EV_PLAYER_REVIVE, ITEM_MAXS, ITEM_MINS,
    MAX_PACKS_PER_CLIENT, Motion, PW_INVULNERABLE, PackKind, Path, temp_event_state,
};
use super::{
    NativeVehicleGameHost, aabb_overlaps, clamp_i16, ray_aabb_distance, sync_pmove_weapon_state,
    weapon_slot,
};
use crate::interest::EntityTeam;

/// `item_health` quantity.
const HEALTH_PACK_HEAL: i32 = 20;

/// The thrower cannot pick their own pack back up this soon after throwing it.
const PACK_OWNER_PICKUP_DELAY_MS: i32 = 1_000;

/// `MagicSink`: dropped packs vanish after this long.
const PACK_LIFETIME_MS: i32 = 30_000;

/// Dropped packs land solidly with minimal rebound (`G_BounceItem`).
const PACK_BOUNCE: BounceProfile = BounceProfile {
    restitution: 0.18,
    friction: 0.35,
    stop_speed: 65.0,
};

/// Medic syringe reach from the eye.
const SYRINGE_RANGE: f32 = 72.0;

/// Spawn protection after a revive.
const REVIVE_SHIELD_MS: i32 = 3_000;

/// `ReviveEntity`: `PMF_TIME_LOCKPLAYER` for the revive animation (`pm_time = 2100`).
const REVIVE_LOCK_MS: i32 = 2_100;

/// Medic self-regeneration per second (`ClientTimerActions`).
const MEDIC_REGEN_PER_SEC: i32 = 3;

/// `stats[STAT_MAX_HEALTH]` (ET:Legacy `statIndex_t` slot 3, the internal numbering the Native
/// host speaks on the wire). The cgame HUD health bar and low-health warning read it.
pub(super) const STAT_MAX_HEALTH: usize = 3;

const fn team_id(team: EntityTeam) -> i32 {
    if matches!(team, EntityTeam::Allies) {
        TEAM_ALLIES
    } else {
        TEAM_AXIS
    }
}

fn give_weapon_bit(weapons: &mut [i32; 2], weapon: i32) {
    if let Ok(w) = usize::try_from(weapon)
        && w < 64
    {
        weapons[w / 32] |= 1 << (w % 32);
    }
}

/// `BG_AddMagicAmmo(ps, .., 1)`: one grenade (back up to the class spawn count, re-granting the
/// grenade weapon after the last throw), one syringe, and one clip of reserve for every other
/// owned ammo weapon (capped at `maxAmmo`). Returns whether anything was added.
pub(super) fn add_magic_ammo(ps: &mut PmovePlayerState, team: EntityTeam, class: i32) -> bool {
    let def = bg_classes::player_class_def(team_id(team), class);
    let mut added = false;
    let grenade = def.grenade;
    if grenade.weapon > 0 {
        let gwd = weapon_entry(grenade.weapon);
        let ammo_slot = weapon_slot(gwd.ammo_index);
        let clip_slot = weapon_slot(gwd.clip_index);
        let cap = grenade.starting_ammo.max(1);
        if ps.ammo[ammo_slot].saturating_add(ps.ammoclip[clip_slot]) < cap {
            ps.ammo[ammo_slot] += 1;
            give_weapon_bit(&mut ps.weapons, grenade.weapon);
            added = true;
        }
    }
    let mut topped = [false; MAX_WEAPONS];
    for weapon in 1..WP_NUM_WEAPONS as i32 {
        if weapon == grenade.weapon || !owns_weapon(ps.weapons, weapon) {
            continue;
        }
        let wd = weapon_entry(weapon);
        if !wd.use_ammo || wd.kind & WEAPON_TYPE_GRENADE != 0 {
            continue;
        }
        if wd.kind & WEAPON_TYPE_SYRINGUE != 0 {
            let slot = weapon_slot(wd.clip_index);
            if ps.ammoclip[slot] < wd.max_ammo {
                ps.ammoclip[slot] = (ps.ammoclip[slot] + 1).min(wd.max_ammo);
                added = true;
            }
            continue;
        }
        let slot = weapon_slot(wd.ammo_index);
        if std::mem::replace(&mut topped[slot], true) {
            continue;
        }
        if ps.ammo[slot] < wd.max_ammo {
            ps.ammo[slot] = ps.ammo[slot]
                .saturating_add(wd.max_clip.max(1))
                .min(wd.max_ammo);
            added = true;
        }
    }
    added
}

impl NativeVehicleGameHost {
    /// `CG_GetPlayerMaxHealth` / `AddMedicTeamBonus`: 100 + 10 per medic on the team (at most
    /// 125), medics themselves x1.12, published in `ps.stats[STAT_MAX_HEALTH]`.
    pub(super) fn refresh_max_health(&mut self) {
        let (mut axis, mut allies) = (0i32, 0i32);
        for p in self.players.values() {
            if p.spectator || p.player_class != PC_MEDIC {
                continue;
            }
            match p.team {
                EntityTeam::Axis => axis += 1,
                EntityTeam::Allies => allies += 1,
                EntityTeam::Neutral => {}
            }
        }
        for p in self.players.values_mut() {
            let medics = match p.team {
                EntityTeam::Axis => axis,
                EntityTeam::Allies => allies,
                EntityTeam::Neutral => 0,
            };
            let mut max = (100 + 10 * medics).min(125);
            if p.stats.skill_levels[SK_BATTLE_SENSE] >= 3 {
                max += 15;
            }
            if p.player_class == PC_MEDIC {
                // `pers.maxHealth *= 1.12` (int *= double, truncating).
                max = (f64::from(max) * 1.12) as i32;
            }
            p.max_health = max;
            p.pm_ps.stats[STAT_MAX_HEALTH] = max;
            p.wire_ps.stats[STAT_MAX_HEALTH] = clamp_i16(max);
        }
    }

    /// `ClientSpawn` tail shared by every (re)spawn: class / team max health and spawn
    /// protection (`ps.powerups[PW_INVULNERABLE]`, broken by firing). Medics spawn at
    /// `STAT_MAX_HEALTH / 1.12` (`stats[STAT_HEALTH] /= 1.12`), e.g. 109 of 123.
    pub(super) fn finish_spawn(&mut self, client: i32, now: i32) {
        self.refresh_max_health();
        let shield = self.spawn_shield_ms;
        if let Some(p) = self.players.get_mut(&client)
            && !p.spectator
        {
            p.health = if p.player_class == PC_MEDIC {
                // int /= double, truncating, exactly as g_client.c:ClientSpawn.
                (f64::from(p.max_health) / 1.12) as i32
            } else {
                p.max_health
            };
            p.pm_ps.stats[STAT_HEALTH] = p.health;
            p.wire_ps.stats[STAT_HEALTH] = clamp_i16(p.health);
            p.wire_ps.powerups[PW_INVULNERABLE] = if shield > 0 {
                now.saturating_add(shield)
            } else {
                0
            };
            p.died_at_ms = 0;
        }
    }

    /// Per-frame player upkeep: spawn protection expiry and, once a second, medic regeneration,
    /// over-max decay and the team max-health bonus.
    pub(super) fn tick_player_upkeep(&mut self, level_time: i32) {
        for p in self.players.values_mut() {
            let until = p.wire_ps.powerups[PW_INVULNERABLE];
            if until != 0 && level_time >= until {
                p.wire_ps.powerups[PW_INVULNERABLE] = 0;
            }
        }
        if level_time < self.next_regen_ms {
            return;
        }
        self.next_regen_ms = level_time.saturating_add(1_000);
        self.refresh_max_health();
        for p in self.players.values_mut() {
            if p.spectator || p.health <= 0 {
                continue;
            }
            let before = p.health;
            if p.player_class == PC_MEDIC && p.health < p.max_health {
                p.health = (p.health + MEDIC_REGEN_PER_SEC).min(p.max_health);
            } else if p.health > p.max_health {
                p.health -= 1;
            }
            if p.health != before {
                p.pm_ps.stats[STAT_HEALTH] = p.health;
                p.wire_ps.stats[STAT_HEALTH] = clamp_i16(p.health);
            }
        }
    }

    /// Tap out of the wounded state (g_active.c:ClientThink_real `limbo`): no more revives, the
    /// player respawns with their team's next reinforcement wave (`host/reinforce.rs`). Only
    /// once `respawnTime` (death + 800 ms) has passed.
    pub(super) fn tap_out(&mut self, client: i32, now: i32) {
        let Some(p) = self.players.get_mut(&client) else {
            return;
        };
        if p.spectator
            || p.health > 0
            || p.respawn_at_ms <= 0
            || p.pm_ps.pm_flags.contains(PmFlags::LIMBO)
            || now <= p.respawn_at_ms
        {
            return;
        }
        p.pm_ps.pm_flags.insert(PmFlags::LIMBO);
        p.wire_ps.pm_flags |= PmFlags::LIMBO.bits() as i32;
    }

    /// `Weapon_Medic` / `Weapon_MagicAmmo`: toss a pack 64 units ahead (`LaunchItem`).
    pub(super) fn throw_pack(
        &mut self,
        client: i32,
        kind: PackKind,
        now: i32,
        world: &dyn CollisionWorld,
    ) {
        let Some((origin, view_height, angles, ground)) = self
            .players
            .get(&client)
            .filter(|p| !p.spectator && p.health > 0)
            .map(|p| {
                let ps = &p.pm_ps;
                (
                    ps.origin,
                    ps.view_height,
                    ps.view_angles,
                    ps.ground_entity_num,
                )
            })
        else {
            return;
        };
        let (forward, _, _) = angle_vectors(angles);
        if !origin.is_finite() || !forward.is_finite() {
            return;
        }
        let mut offset = forward * 64.0;
        offset.z += view_height as f32 * 0.5;
        let mut velocity = forward * 75.0;
        velocity.z += 50.0 + self.crandom() * 25.0;
        snap_vector(&mut velocity);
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

        velocity += self.world_ents.train_velocity(ground, start);
        let owned = self
            .ordnance
            .packs
            .iter()
            .filter(|p| p.owner == client)
            .count();
        if owned >= MAX_PACKS_PER_CLIENT
            && let Some(oldest) = self
                .ordnance
                .packs
                .iter()
                .enumerate()
                .filter(|(_, p)| p.owner == client)
                .min_by_key(|(_, p)| p.spawned_ms)
                .map(|(idx, _)| idx)
        {
            let gone = self.ordnance.packs.remove(oldest);
            self.ordnance.pool.free(gone.entity_num, now);
        }
        let Some(entity_num) = self.ordnance.pool.alloc(now) else {
            tracing::warn!(client, "ordnance entity pool exhausted; pack discarded");
            return;
        };
        self.ordnance.packs.push(DroppedPack {
            entity_num,
            owner: client,
            ground_entity: ENTITYNUM_NONE,
            kind,
            path: Path::gravity(start, velocity, now),
            origin: start,
            last_step_ms: now,
            spawned_ms: now,
            expire_at_ms: now.saturating_add(PACK_LIFETIME_MS),
        });
    }

    /// `Touch_Item` / `Pickup_Health` / `Pickup_Weapon` (magic ammo) for `client`. Returns
    /// whether the pack was used (packs that would do nothing stay on the ground).
    fn apply_pack(&mut self, client: i32, kind: PackKind) -> bool {
        let Some(p) = self.players.get_mut(&client) else {
            return false;
        };
        let used = match kind {
            PackKind::Health => {
                if p.health >= p.max_health {
                    false
                } else {
                    p.health = (p.health + HEALTH_PACK_HEAL).min(p.max_health);
                    true
                }
            }
            PackKind::Ammo => add_magic_ammo(&mut p.pm_ps, p.team, p.player_class),
        };
        if !used {
            return false;
        }
        p.pm_ps.stats[STAT_HEALTH] = p.health;
        // `G_AddEvent(other, EV_ITEM_PICKUP, ..)`: the picker hears it through the playerstate,
        // everyone else through the entity.
        bg_add_predictable_event(&mut p.pm_ps, EV_ITEM_PICKUP, kind.item_index());
        sync_pmove_weapon_state(&p.pm_ps, &mut p.wire_ps, p.health);
        p.push_entity_event(EV_ITEM_PICKUP, kind.item_index());
        true
    }

    /// Fly, bounce and expire dropped packs; hand them to the first player touching one who can
    /// use it.
    pub(super) fn run_packs(&mut self, now: i32, world: &dyn CollisionWorld) {
        let packs = std::mem::take(&mut self.ordnance.packs);
        let mut kept = Vec::with_capacity(packs.len());
        for mut pack in packs {
            let motion = ordnance::step_body(
                &mut pack.path,
                &mut pack.origin,
                &mut pack.last_step_ms,
                now,
                (ITEM_MINS, ITEM_MAXS),
                Some(PACK_BOUNCE),
                world,
                &[],
                -1,
                ENTITYNUM_NONE,
            );
            let mut used = matches!(motion, Motion::Lost) || now >= pack.expire_at_ms;
            if !used && !pack.path.is_moving() {
                if let Some(id) =
                    ordnance::support_entity(world, pack.origin, (ITEM_MINS, ITEM_MAXS))
                {
                    pack.ground_entity = id;
                } else {
                    pack.ground_entity = ENTITYNUM_NONE;
                    pack.path = Path::gravity(pack.origin, Vec3::ZERO, now);
                }
            }
            if !used {
                let (item_mins, item_maxs) = (pack.origin + ITEM_MINS, pack.origin + ITEM_MAXS);
                let mut takers: Vec<i32> = self
                    .players
                    .iter()
                    .filter(|&(&cid, p)| {
                        if p.spectator || p.health <= 0 || p.seat.is_some() {
                            return false;
                        }
                        if cid == pack.owner
                            && now < pack.spawned_ms.saturating_add(PACK_OWNER_PICKUP_DELAY_MS)
                        {
                            return false;
                        }
                        let (mins, maxs) = if p.pm_ps.maxs.z > p.pm_ps.mins.z {
                            (p.pm_ps.mins, p.pm_ps.maxs)
                        } else {
                            (STAND_MINS, STAND_MAXS)
                        };
                        let o = p.wire_ps.origin;
                        aabb_overlaps(item_mins, item_maxs, o + mins, o + maxs)
                    })
                    .map(|(&cid, _)| cid)
                    .collect();
                takers.sort_unstable();
                let picked_by = takers
                    .into_iter()
                    .find(|&cid| self.apply_pack(cid, pack.kind));
                used = picked_by.is_some();
                if let Some(taker) = picked_by
                    && taker != pack.owner
                {
                    let same_team = self
                        .players
                        .get(&taker)
                        .zip(self.players.get(&pack.owner))
                        .is_some_and(|(t, o)| !o.spectator && t.team == o.team);
                    if same_team {
                        match pack.kind {
                            PackKind::Health => {
                                self.add_skill_points(
                                    pack.owner,
                                    SK_FIRST_AID,
                                    1.0,
                                    "healing a teammate",
                                );
                            }
                            PackKind::Ammo => {
                                self.add_skill_points(
                                    pack.owner,
                                    SK_SIGNALS,
                                    1.0,
                                    "resupplying a teammate",
                                );
                            }
                        }
                    }
                }
            }
            if used {
                self.ordnance.pool.free(pack.entity_num, now);
            } else {
                kept.push(pack);
            }
        }
        kept.append(&mut self.ordnance.packs);
        self.ordnance.packs = kept;
    }

    /// `Weapon_Syringe`: revive the wounded teammate the medic's syringe points at.
    pub(super) fn syringe_revive(&mut self, medic: i32, now: i32, world: &dyn CollisionWorld) {
        let Some((eye, forward, team)) = self
            .players
            .get(&medic)
            .filter(|p| !p.spectator && p.health > 0 && p.seat.is_none())
            .map(|p| {
                let (forward, _, _) = angle_vectors(p.pm_ps.view_angles);
                (
                    p.pm_ps.origin + Vec3::new(0.0, 0.0, p.pm_ps.view_height as f32),
                    forward.normalize_or_zero(),
                    p.team,
                )
            })
        else {
            return;
        };
        if forward == Vec3::ZERO || !eye.is_finite() {
            return;
        }
        let mut best: Option<(i32, f32)> = None;
        for (&cid, p) in &self.players {
            if cid == medic
                || p.spectator
                || p.team != team
                || p.health > 0
                || p.respawn_at_ms <= 0
                || p.pm_ps.pm_flags.contains(PmFlags::LIMBO)
            {
                continue;
            }
            // The body lies at the death spot (`DEAD` box, slightly generous).
            let o = p.wire_ps.origin;
            let (bmin, bmax) = (
                o + Vec3::new(-24.0, -24.0, -32.0),
                o + Vec3::new(24.0, 24.0, 8.0),
            );
            let Some(t) = ray_aabb_distance(eye, forward, bmin, bmax, SYRINGE_RANGE) else {
                continue;
            };
            if best.is_some_and(|(_, b)| b <= t) {
                continue;
            }
            let tr = world.trace_world_and_entities(
                eye,
                eye + forward * t,
                Vec3::ZERO,
                Vec3::ZERO,
                ENTITYNUM_NONE,
                MASK_SOLID,
                false,
            );
            if !tr.start_solid && tr.fraction >= 1.0 {
                best = Some((cid, t));
            }
        }
        match best {
            Some((target, _)) => self.revive_player(target, medic, now),
            // "If the medicine wasn't used, give back the ammo".
            None => self.refund_syringe(medic),
        }
    }

    /// `Weapon_Syringe` refund: a syringe that revived nobody returns its ammo
    /// (`ammoclip[clipIndex] += 1`), so medics never run dry from misses.
    fn refund_syringe(&mut self, medic: i32) {
        let Some(p) = self.players.get_mut(&medic) else {
            return;
        };
        let clip = weapon_slot(weapon_entry(bg_classes::WP_MEDIC_SYRINGE).clip_index);
        p.pm_ps.ammoclip[clip] = p.pm_ps.ammoclip[clip].saturating_add(1);
        p.wire_ps.ammoclip[clip] = clamp_i16(p.pm_ps.ammoclip[clip]);
    }

    /// `ReviveEntity`: back on their feet at half health (or 100% with First Aid level 3) with
    /// brief protection.
    pub(super) fn revive_player(&mut self, target: i32, medic: i32, now: i32) {
        let shield = if self.spawn_shield_ms > 0 {
            REVIVE_SHIELD_MS
        } else {
            0
        };
        let full_revive = self
            .players
            .get(&medic)
            .is_some_and(|m| m.stats.skill_levels[SK_FIRST_AID] >= 3);
        self.refresh_max_health();
        let Some(p) = self.players.get_mut(&target) else {
            return;
        };
        if p.spectator || p.health > 0 {
            return;
        }
        // `healamt = (int)(ps.stats[STAT_MAX_HEALTH] * 0.5)` (or full max_health at First Aid L3).
        p.health = if full_revive {
            p.max_health.max(1)
        } else {
            ((p.max_health as f32 * 0.5) as i32).max(1)
        };
        p.pm_ps.stats[STAT_HEALTH] = p.health;
        p.wire_ps.stats[STAT_HEALTH] = clamp_i16(p.health);
        p.pm_ps.pm_type = PmType::Normal;
        p.wire_ps.pm_type = PmType::Normal as i32;
        p.pm_ps.eflags.remove(EntityFlags::DEAD);
        p.wire_ps.e_flags &= !(EntityFlags::DEAD.bits() as i32);
        p.pm_ps.pm_flags.remove(PmFlags::LIMBO);
        p.wire_ps.pm_flags &= !(PmFlags::LIMBO.bits() as i32);
        p.pm_ps.viewlocked = 0;
        p.wire_ps.viewlocked = 0;
        p.wire_ps.viewlocked_ent_num = 0;
        if let Some(f) = self.round.follow.get_mut(&target) {
            f.medic_lock_target = None;
            f.medic_lock_seen_ms = 0;
        }
        // `ReviveEntity` -> `ClientSpawn(revived, toggleTeleport)`: teleport bit, PMF_RESPAWNED,
        // fresh stamina and breath.
        p.reset_spawn_vitals();
        p.pm_ps.velocity = Vec3::ZERO;
        p.wire_ps.velocity = Vec3::ZERO;
        // `ReviveEntity`: weapon ready, then `ANIM_ET_REVIVE` holds the player still for 2.1 s
        // (`PMF_TIME_LOCKPLAYER`, `pm_time = 2100`).
        p.pm_ps.weaponstate = WeaponState::Ready as i32;
        p.wire_ps.weaponstate = p.pm_ps.weaponstate;
        p.pm_ps.pm_flags.insert(PmFlags::TIME_LOCKPLAYER);
        p.pm_ps.pm_time = REVIVE_LOCK_MS;
        p.wire_ps.pm_flags |= PmFlags::TIME_LOCKPLAYER.bits() as i32;
        p.wire_ps.pm_time = REVIVE_LOCK_MS;
        p.respawn_at_ms = 0;
        p.died_at_ms = 0;
        p.wire_ps.powerups[PW_INVULNERABLE] = if shield > 0 {
            now.saturating_add(shield)
        } else {
            0
        };
        let origin = p.wire_ps.origin;
        let mut es = temp_event_state(0, origin, EV_PLAYER_REVIVE, 0);
        es.client_num = medic;
        if self.ordnance.spawn_temp_event(es, now).is_none() {
            tracing::debug!(target, medic, "no free entity slot for a revive event");
        }
        // `ANIM_ET_REVIVE` (stand-up animation).
        self.animate_revive(target);
        // `cp "[lon]You have been revived by [lof]<medic>^7!"` (needs the engine for the name).
        self.objective_host
            .feedback
            .queue_revive_notice(target, medic);
        if let Some(m) = self.players.get_mut(&medic) {
            m.stats.revives = m.stats.revives.saturating_add(1);
            m.stats.weapons[WS_SYRINGE].shots = m.stats.weapons[WS_SYRINGE].shots.saturating_add(1);
            m.stats.weapons[WS_SYRINGE].hits = m.stats.weapons[WS_SYRINGE].hits.saturating_add(1);
            sync_player_xp_to_ps(m);
        }
        self.add_skill_points(medic, SK_FIRST_AID, 4.0, "reviving a teammate");
    }
}

#[cfg(test)]
mod tests {
    use etgold_physics::bg_classes::{PC_SOLDIER, WP_GRENADE_LAUNCHER, WP_MP40};

    use super::*;

    #[test]
    fn magic_ammo_restores_clips_and_grenades() {
        let mut ps = PmovePlayerState::default();
        let _ = bg_classes::set_wolf_spawn_weapons(&mut ps, TEAM_AXIS, PC_SOLDIER, 0, 0, &[0; 7]);
        let mp40 = weapon_entry(WP_MP40);
        let gren = weapon_entry(WP_GRENADE_LAUNCHER);
        let (ammo_slot, gren_slot) = (weapon_slot(mp40.ammo_index), weapon_slot(gren.ammo_index));
        let full_grenades = ps.ammo[gren_slot];
        assert!(full_grenades > 0, "soldiers spawn with grenades");
        ps.ammo[ammo_slot] = 0;
        ps.ammo[gren_slot] = 0;
        assert!(add_magic_ammo(&mut ps, EntityTeam::Axis, PC_SOLDIER));
        assert_eq!(ps.ammo[ammo_slot], mp40.max_clip);
        assert_eq!(ps.ammo[gren_slot], 1);
        assert!(owns_weapon(ps.weapons, WP_GRENADE_LAUNCHER));
        // Saturates instead of overflowing.
        for _ in 0..100 {
            let _ = add_magic_ammo(&mut ps, EntityTeam::Axis, PC_SOLDIER);
        }
        assert_eq!(ps.ammo[ammo_slot], mp40.max_ammo);
        assert!(!add_magic_ammo(&mut ps, EntityTeam::Axis, PC_SOLDIER));
        let mut weapons = [0, 0];
        give_weapon_bit(&mut weapons, 70);
        give_weapon_bit(&mut weapons, -1);
        assert_eq!(weapons, [0, 0]);
    }
}
