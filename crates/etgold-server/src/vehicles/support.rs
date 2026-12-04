//! Native host class support abilities (#137): medic health packs, syringe revives, medic
//! regeneration and the ET team max-health bonus; field ops ammo packs, smoke-marker airstrikes
//! and binocular artillery; spawn protection and the wounded / tap-out window before respawn.

use etgold_physics::bg_classes::{self, PC_FIELDOPS, PC_MEDIC, TEAM_ALLIES, TEAM_AXIS};
use etgold_physics::weapon::{WEAPON_TYPE_GRENADE, WEAPON_TYPE_SYRINGUE};
use etgold_physics::{
    CollisionWorld, ENTITYNUM_NONE, EntityFlags, MASK_SHOT, MASK_SOLID, MAX_WEAPONS, PmFlags,
    PmType, PmovePlayerState, STAND_MAXS, STAND_MINS, STAT_HEALTH, WP_NUM_WEAPONS, angle_vectors,
    bg_add_predictable_event, owns_weapon, snap_vector, weapon_entry,
};
use glam::Vec3;

use super::ordnance::{
    self, AIRSTRIKE_BOMB, ARTILLERY_SHELL, ARTILLERY_SPOTTER_SHELL, AirstrikePlane, BounceProfile,
    DroppedPack, EV_AIRSTRIKEMESSAGE, EV_ARTYMESSAGE, EV_GENERAL_SOUND, EV_ITEM_PICKUP,
    EV_MISSILE_FALLING, EV_PLAYER_REVIVE, GAMESOUND_WPN_AIRSTRIKE_PLANE, ITEM_MAXS, ITEM_MINS,
    Launch, LiveOrdnance, MAX_PACKS_PER_CLIENT, MAX_PENDING_STRIKES, Motion, OrdnanceKind,
    OrdnanceSpec, PW_INVULNERABLE, PackKind, Path, PendingStrike, StrikeKind,
    means_of_death::MOD_ARTY, temp_event_state,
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

/// Medic self-regeneration per second (`ClientTimerActions`).
const MEDIC_REGEN_PER_SEC: i32 = 3;

/// `stats[STAT_MAX_HEALTH]` (ET:Legacy `statIndex_t` slot 3, the internal numbering the Native
/// host speaks on the wire). The cgame HUD health bar and low-health warning read it.
pub(super) const STAT_MAX_HEALTH: usize = 3;

/// A wounded player cannot tap out during the first second after dying.
pub(super) const TAPOUT_GRACE_MS: i32 = 1_000;

/// Fastest respawn after death (tapping out right away).
pub(super) const TAPOUT_RESPAWN_MS: i32 = 3_000;

/// Bombs per airstrike, their spacing along the strike line, interval, delay from marker
/// confirmation to first impact, bomber speed, and pre-roll / post-run margins.
const AIRSTRIKE_BOMBS: usize = 10;
const AIRSTRIKE_SPACING: f32 = 115.0;
const AIRSTRIKE_INTERVAL_MS: i32 = 100;
const AIRSTRIKE_DELAY_MS: i32 = 2_500;
const AIRSTRIKE_PLANE_SPEED: f32 = 1_400.0;
const AIRSTRIKE_PLANE_PREROLL_MS: i32 = 1_200;
const AIRSTRIKE_PLANE_TAIL_MS: i32 = 1_200;

/// Artillery fire mission: shells, scatter radius, fall duration (`750 ms` like ET:Legacy),
/// spotter launch delay, and barrage timing.
const ARTILLERY_SHELLS: usize = 7;
const ARTILLERY_SPREAD: f32 = 250.0;
const ARTILLERY_FALL_MS: i32 = 750;
const ARTILLERY_SPOTTER_LAUNCH_MS: i32 = 600;
const ARTILLERY_DELAY_MS: i32 = 4_000;
const ARTILLERY_INTERVAL_MS: i32 = 700;

/// Binocular target designation range.
const ARTILLERY_RANGE: f32 = 8192.0;

/// The red / blue smoke spotter shown at an artillery target until the barrage is over.
const ARTILLERY_SPOTTER: OrdnanceSpec = OrdnanceSpec {
    kind: OrdnanceKind::Spotter,
    weapon: bg_classes::WP_SMOKE_MARKER,
    splash_damage: 0,
    splash_radius: 0.0,
    means_of_death: MOD_ARTY,
};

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

    /// Tap out of the wounded state (`limbo`): no more revives, respawn as soon as the minimum
    /// death time has passed.
    pub(super) fn tap_out(&mut self, client: i32, now: i32) {
        let Some(p) = self.players.get_mut(&client) else {
            return;
        };
        if p.spectator
            || p.health > 0
            || p.respawn_at_ms <= 0
            || p.pm_ps.pm_flags.contains(PmFlags::LIMBO)
            || now < p.died_at_ms.saturating_add(TAPOUT_GRACE_MS)
        {
            return;
        }
        p.pm_ps.pm_flags.insert(PmFlags::LIMBO);
        p.wire_ps.pm_flags |= PmFlags::LIMBO.bits() as i32;
        let earliest = now.max(p.died_at_ms.saturating_add(TAPOUT_RESPAWN_MS));
        p.respawn_at_ms = p.respawn_at_ms.min(earliest);
    }

    /// `Weapon_Medic` / `Weapon_MagicAmmo`: toss a pack 64 units ahead (`LaunchItem`).
    pub(super) fn throw_pack(
        &mut self,
        client: i32,
        kind: PackKind,
        now: i32,
        world: &dyn CollisionWorld,
    ) {
        let Some((origin, view_height, angles)) = self
            .players
            .get(&client)
            .filter(|p| !p.spectator && p.health > 0)
            .map(|p| (p.pm_ps.origin, p.pm_ps.view_height, p.pm_ps.view_angles))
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
            if !used
                && !pack.path.is_moving()
                && ordnance::unsupported(world, pack.origin, (ITEM_MINS, ITEM_MAXS))
            {
                pack.path = Path::gravity(pack.origin, Vec3::ZERO, now);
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
                used = takers
                    .into_iter()
                    .any(|cid| self.apply_pack(cid, pack.kind));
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
        if let Some((target, _)) = best {
            self.revive_player(target, medic, now);
        }
    }

    /// `ReviveEntity`: back on their feet at half health with brief protection.
    pub(super) fn revive_player(&mut self, target: i32, medic: i32, now: i32) {
        let shield = if self.spawn_shield_ms > 0 {
            REVIVE_SHIELD_MS
        } else {
            0
        };
        self.refresh_max_health();
        let Some(p) = self.players.get_mut(&target) else {
            return;
        };
        if p.spectator || p.health > 0 {
            return;
        }
        p.health = ((p.max_health + 1) / 2).max(1);
        p.pm_ps.stats[STAT_HEALTH] = p.health;
        p.wire_ps.stats[STAT_HEALTH] = clamp_i16(p.health);
        p.pm_ps.pm_type = PmType::Normal;
        p.wire_ps.pm_type = PmType::Normal as i32;
        p.pm_ps.eflags.remove(EntityFlags::DEAD);
        p.wire_ps.e_flags &= !(EntityFlags::DEAD.bits() as i32);
        p.pm_ps.pm_flags.remove(PmFlags::LIMBO);
        p.wire_ps.pm_flags &= !(PmFlags::LIMBO.bits() as i32);
        // `ReviveEntity` -> `ClientSpawn(revived, toggleTeleport)`: teleport bit, PMF_RESPAWNED,
        // fresh stamina and breath.
        p.reset_spawn_vitals();
        p.pm_ps.velocity = Vec3::ZERO;
        p.wire_ps.velocity = Vec3::ZERO;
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
        let _ = self.ordnance.spawn_single_client_event(es, owner, now);
    }

    /// Spawn a falling `WP_ARTY` missile (`TR_LINEAR` over [`ARTILLERY_FALL_MS`]) from open sky
    /// down onto `hit` and raise `EV_MISSILE_FALLING` for its incoming whistle and ballistic arc.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn spawn_falling_arty_shell(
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
    pub(super) fn spawn_artillery_spotter_smoke(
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

    /// `weapon_callAirStrike`: confirm open sky, play HQ voice-over and jet flyby sound, spawn
    /// the team bomber (`ET_AIRSTRIKE_PLANE`), and drop ten bombs **perpendicular** to the
    /// thrower -> marker line (`G_AirStrikeExplode`). Returns `Some(last_bomb_ms)` when called.
    pub(super) fn call_airstrike(
        &mut self,
        owner: i32,
        team: EntityTeam,
        marker: Vec3,
        thrower: Vec3,
        now: i32,
        world: &dyn CollisionWorld,
    ) -> Option<i32> {
        if !ordnance::open_sky_above(world, marker) {
            self.send_hq_support_voice(owner, EV_AIRSTRIKEMESSAGE, 1, now);
            self.ordnance.notify(
                owner,
                "cpm \"Airstrike aborted: no clear sky above the marker.\"".to_owned(),
            );
            return None;
        }
        if self.ordnance.strikes.len() + AIRSTRIKE_BOMBS > MAX_PENDING_STRIKES {
            self.send_hq_support_voice(owner, EV_AIRSTRIKEMESSAGE, 0, now);
            self.ordnance.notify(
                owner,
                "cpm \"Airstrike denied: too many fire missions in progress.\"".to_owned(),
            );
            return None;
        }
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
        self.send_hq_support_voice(owner, EV_AIRSTRIKEMESSAGE, 2, now);
        let plane_snd =
            temp_event_state(0, marker, EV_GENERAL_SOUND, GAMESOUND_WPN_AIRSTRIKE_PLANE);
        let _ = self.ordnance.spawn_temp_event(plane_snd, now);
        self.ordnance
            .notify(owner, "cpm \"Airstrike inbound!\"".to_owned());
        Some(last_bomb_ms)
    }

    /// `Weapon_Artillery`: a field ops with a full charge bar designates the spot their
    /// binoculars point at; HQ confirms, an incoming spotter shell whistles in to plant red/blue
    /// spotter smoke, and a barrage of falling `WP_ARTY` shells arcs in from off-map batteries.
    pub(super) fn call_artillery(&mut self, owner: i32, now: i32, world: &dyn CollisionWorld) {
        let Some((eye, forward, team, class, charge_time)) = self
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
                )
            })
        else {
            return;
        };
        if class != PC_FIELDOPS || forward == Vec3::ZERO || !eye.is_finite() {
            return;
        }
        let full_bar = self.pmove_config.charge_times.fieldops;
        if full_bar > 0 && now.saturating_sub(charge_time) < full_bar {
            self.send_hq_support_voice(owner, EV_ARTYMESSAGE, 0, now);
            self.ordnance.notify(
                owner,
                "cp \"You do not have enough charge for a fire mission.\"".to_owned(),
            );
            return;
        }
        let tr = world.trace_world_and_entities(
            eye,
            eye + forward * ARTILLERY_RANGE,
            Vec3::ZERO,
            Vec3::ZERO,
            ENTITYNUM_NONE,
            MASK_SHOT,
            false,
        );
        if tr.start_solid || tr.fraction >= 1.0 {
            self.send_hq_support_voice(owner, EV_ARTYMESSAGE, 1, now);
            self.ordnance
                .notify(owner, "cp \"Invalid artillery target.\"".to_owned());
            return;
        }
        let target = tr.end_pos + tr.plane_normal * 2.0;
        if !ordnance::open_sky_above(world, target) {
            self.send_hq_support_voice(owner, EV_ARTYMESSAGE, 1, now);
            self.ordnance.notify(
                owner,
                "cp \"Artillery target is not under open sky.\"".to_owned(),
            );
            return;
        }
        if self.ordnance.strikes.len() + ARTILLERY_SHELLS + 1 > MAX_PENDING_STRIKES {
            self.send_hq_support_voice(owner, EV_ARTYMESSAGE, 0, now);
            self.ordnance.notify(
                owner,
                "cp \"Fire mission denied: too many in progress.\"".to_owned(),
            );
            return;
        }
        if let Some(p) = self.players.get_mut(&owner) {
            p.pm_ps.class_weapon_time = now;
            p.wire_ps.class_weapon_time = now;
        }
        let last_shell_ms = now
            .saturating_add(ARTILLERY_DELAY_MS + ARTILLERY_SHELLS as i32 * ARTILLERY_INTERVAL_MS);
        // 1. Incoming spotter round: whistles in first and drops the team-colored spotter smoke.
        self.ordnance.strikes.push(PendingStrike {
            at_ms: now.saturating_add(ARTILLERY_SPOTTER_LAUNCH_MS),
            origin: target,
            owner,
            team,
            spec: ARTILLERY_SPOTTER_SHELL,
            kind: StrikeKind::ArtillerySpotter {
                spotter_expire_at_ms: last_shell_ms.saturating_add(1_500),
            },
        });
        // 2. Main barrage: each shell launches from the sky `ARTILLERY_FALL_MS` before impact so
        //    clients draw the incoming arc, smoke ribbon and artillery whistle.
        for i in 0..ARTILLERY_SHELLS {
            let ox = self.crandom() * ARTILLERY_SPREAD;
            let oy = self.crandom() * ARTILLERY_SPREAD;
            let Some(hit) = ordnance::drop_point(world, target.x + ox, target.y + oy, target.z)
            else {
                continue;
            };
            let jitter = (self.crandom() * 200.0) as i32;
            let impact_delay = ARTILLERY_DELAY_MS + i as i32 * ARTILLERY_INTERVAL_MS + jitter;
            let launch_at = now
                .saturating_add(impact_delay.saturating_sub(ARTILLERY_FALL_MS))
                .max(now.saturating_add(1));
            self.ordnance.strikes.push(PendingStrike {
                at_ms: launch_at,
                origin: hit,
                owner,
                team,
                spec: ARTILLERY_SHELL,
                kind: StrikeKind::ArtilleryShell,
            });
        }
        self.send_hq_support_voice(owner, EV_ARTYMESSAGE, 2, now);
        self.ordnance
            .notify(owner, "cpm \"Fire mission called!\"".to_owned());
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
