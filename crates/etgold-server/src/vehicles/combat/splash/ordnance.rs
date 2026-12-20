//! Ordnance launch, stepping, landmine triggering/spotting, satchel lifecycle, and snapshot
//! entity assembly.

use etgold_net::{EntityState, TrajectoryType};
use etgold_physics::bg_classes::{PC_COVERTOPS, WP_SATCHEL, WP_SATCHEL_DET};
use etgold_physics::{
    CollisionWorld, ENTITYNUM_WORLD, EntityFlags, MASK_SHOT, PmFlags, STAND_MAXS, STAND_MINS,
    angle_vectors, footstep_for_surface, weapon_entry,
};
use glam::Vec3;

use super::custom_weapons::CUSTOM_PROJECTILE_GRAVITY;
use crate::interest::{EntityTeam, TrackedEntity};
use crate::vehicles::combat::GIB_HEALTH;
use crate::vehicles::host::xp_stats::SK_MILITARY_INTELLIGENCE;
use crate::vehicles::ordnance::{
    self, EV_GRENADE_BOUNCE, LiveOrdnance, MAX_LANDMINES_PER_TEAM, MAX_ORDNANCE_PER_CLIENT, Motion,
    OrdnanceKind, OrdnanceSpec, Path, ProjectileHitBody, StrikeKind,
};
use crate::vehicles::player::NativePlayer;
use crate::vehicles::{NativeVehicleGameHost, hull_closest_point, weapon_slot};

/// g_missile.c:LandMinePostTrigger: blast delay after the last player steps off a triggered mine.
const LANDMINE_TRIGGER_DELAY_MS: i32 = 300;
/// g_missile.c `LANDMINE_TRIGGER_DIST`: trigger sphere radius around the mine (sEntWillTriggerMine).
const LANDMINE_TRIGGER_DIST: f32 = 64.0;
/// sEntWillTriggerMine: players more than this far above or below the mine never set it off.
const LANDMINE_TRIGGER_MAX_DZ: f32 = 45.0;
/// g_weapon.c:G_ArmLandmine `nextthink = level.time + 2000` -> G_LandminePrime.
const LANDMINE_PRIME_DELAY_MS: i32 = 2_000;
/// g_teammapdata.c:G_CheckSpottedLandMines runs every 500 ms (`lastMapSpottedMinesUpdate`).
pub(super) const LANDMINE_SPOT_INTERVAL_MS: i32 = 500;
/// G_CheckSpottedLandMines: `count2 += 50` per pass, revealed at 250.
const LANDMINE_SPOT_PER_PASS: i32 = 50;
const LANDMINE_SPOT_COMPLETED: i32 = 250;
/// g_teammapdata.c `BINOCULAR_ANGLE` (full frustum angle in degrees).
const BINOCULAR_ANGLE_DEG: f32 = 13.3;
const BOUNCE_SOUND_COOLDOWN_MS: i32 = 160;

impl NativeVehicleGameHost {
    pub(in crate::vehicles) fn launch_ordnance(
        &mut self,
        client: i32,
        spec: OrdnanceSpec,
        fuse_ms: i32,
        level_time: i32,
        world: &dyn CollisionWorld,
    ) {
        let Some((eye, angles, team, origin)) = self
            .players
            .get(&client)
            .filter(|p| !p.spectator && p.health > 0)
            .map(|p| {
                (
                    p.pm_ps.origin + Vec3::new(0.0, 0.0, p.pm_ps.view_height as f32),
                    p.pm_ps.view_angles,
                    p.team,
                    p.pm_ps.origin,
                )
            })
        else {
            return;
        };
        if self.ordnance.owned_ordnance(client) >= MAX_ORDNANCE_PER_CLIENT {
            tracing::debug!(client, "ordnance cap reached; shot discarded");
            return;
        }
        if spec.kind == OrdnanceKind::Landmine
            && self
                .ordnance
                .live
                .iter()
                .filter(|o| o.spec.kind == OrdnanceKind::Landmine && o.team == team)
                .count()
                >= MAX_LANDMINES_PER_TEAM
        {
            self.ordnance.notify(
                client,
                "cp \"Your team has too many landmines placed.\"".to_owned(),
            );
            return;
        }
        let Some(launch) = ordnance::launch(spec.kind, eye, angles, level_time, world) else {
            return;
        };
        let Some(entity_num) = self.ordnance.pool.alloc(level_time) else {
            tracing::warn!(client, "ordnance entity pool exhausted; shot discarded");
            return;
        };
        let mut o = LiveOrdnance::new(entity_num, spec, client, team, launch, level_time);
        if spec.kind.throwable()
            && let Some(player) = self.players.get(&client)
        {
            o.path.delta += self
                .world_ents
                .train_velocity(player.pm_ps.ground_entity_num, o.origin);
        }
        o.thrower_origin = origin;
        let (fuse, expire) = match spec.kind {
            OrdnanceKind::Grenade => {
                let fuse = if fuse_ms > 0 {
                    fuse_ms.min(4_000)
                } else {
                    2_500
                };
                (Some(fuse), fuse + 1_000)
            }
            OrdnanceKind::RifleGrenade => (Some(4_000), 5_000),
            // weapFireTable: rockets explode after 20 s (removed quietly above the sky); mortar
            // shells have no fuse and fly until they hit something or leave the world.
            OrdnanceKind::Rocket => (Some(20_000), 21_000),
            OrdnanceKind::MortarShell => (None, 30_000),
            OrdnanceKind::Dynamite => (None, 60_000),
            OrdnanceKind::Landmine => (None, 120_000),
            OrdnanceKind::Satchel => (None, 300_000),
            // Smoke marker calls the bomber at 1.5 s and burns through warning + run + tail.
            OrdnanceKind::SmokeMarker => (Some(1_500), 10_000),
            // W:ET `weapFireTable` / `weapon_smokeBombExplode`: 2.5 s fuse, then 1 s grow + 15 s
            // smoke + 2 s post-smoke tail.
            OrdnanceKind::SmokeBomb => (Some(2_500), 21_000),
            OrdnanceKind::Spotter
            | OrdnanceKind::SpotterShell
            | OrdnanceKind::ArtilleryShell
            | OrdnanceKind::TankShell => (None, 6_000),
        };
        o.fuse_at_ms = fuse.map(|f| level_time.saturating_add(f));
        o.expire_at_ms = level_time.saturating_add(expire);
        o.armed = spec.kind == OrdnanceKind::Satchel;
        self.ordnance.live.push(o);
    }

    pub(in crate::vehicles) fn fill_player_bodies(&self, bodies: &mut Vec<ProjectileHitBody>) {
        bodies.clear();
        for (&client, p) in &self.players {
            if p.spectator || p.health <= 0 || p.seat.is_some() {
                continue;
            }
            let (mins, maxs) = if p.pm_ps.maxs.z > p.pm_ps.mins.z {
                (p.pm_ps.mins, p.pm_ps.maxs)
            } else {
                (STAND_MINS, STAND_MAXS)
            };
            bodies.push(ProjectileHitBody {
                client,
                mins: p.wire_ps.origin + mins,
                maxs: p.wire_ps.origin + maxs,
            });
        }
        debug_assert!(bodies.windows(2).all(|w| w[0].client < w[1].client));
    }

    /// g_missile.c:sEntWillTriggerMine: a player body (alive or wounded, not in limbo or gibbed)
    /// whose origin is within `LANDMINE_TRIGGER_DIST` of the mine and less than 45 units above
    /// or below it (jumping over a mine does not set it off).
    fn player_will_trigger_mine(p: &NativePlayer, mine: Vec3) -> bool {
        if p.spectator
            || p.seat.is_some()
            || p.health <= GIB_HEALTH
            || p.pm_ps.pm_flags.contains(PmFlags::LIMBO)
        {
            return false;
        }
        let d = mine - p.wire_ps.origin;
        d.length_squared() <= LANDMINE_TRIGGER_DIST * LANDMINE_TRIGGER_DIST
            && d.z.abs() < LANDMINE_TRIGGER_MAX_DZ
    }

    /// Bodies on the mine of `team` planted by `owner`.
    ///
    /// `arming` (G_LandmineThink, a primed mine): enemies, the planter and occupied enemy
    /// vehicles set it off. Native servers run without friendly fire, so teammates never do
    /// (owner decision); the planter does, as in ET, and is kept safe while arming by the 2 s
    /// prime delay. Otherwise (LandminePostThink, a triggered mine): anyone still on it holds it.
    fn landmine_occupied(&self, mine: Vec3, team: EntityTeam, owner: i32, arming: bool) -> bool {
        let player = self.players.iter().any(|(&client, p)| {
            (!arming || p.team != team || client == owner)
                && Self::player_will_trigger_mine(p, mine)
        });
        if player {
            return true;
        }
        self.vehicles.iter().enumerate().any(|(idx, v)| {
            if v.is_destroyed()
                || (arming && self.is_friendly_vehicle(idx, team))
                || !v.has_any_occupant()
            {
                return false;
            }
            let hull_radius = v.spec.hull_mins.abs().max(v.spec.hull_maxs.abs()).length();
            let max_dist = hull_radius + 16.0;
            if v.move_state.origin.distance_squared(mine) > max_dist * max_dist {
                return false;
            }
            hull_closest_point(v, mine).is_some_and(|c| c.distance_squared(mine) <= 16.0 * 16.0)
        })
    }

    /// g_teammapdata.c:G_SetupFrustum_ForBinoculars + G_VisibleFromBinoculars: `point` lies in
    /// the binocular frustum from `eye` and nothing solid blocks the line to it.
    fn visible_from_binoculars(
        world: &dyn CollisionWorld,
        viewer: i32,
        eye: Vec3,
        view_angles: Vec3,
        point: Vec3,
    ) -> bool {
        let (forward, right, up) = angle_vectors(view_angles);
        let (xs, xc) = (BINOCULAR_ANGLE_DEG.to_radians() * 0.5).sin_cos();
        let d = point - eye;
        let inside = [
            forward * xs + right * xc,
            forward * xs - right * xc,
            forward * xs + up * xc,
            forward * xs - up * xc,
        ]
        .iter()
        .all(|n| n.dot(d) > 0.0);
        if !inside || !world.in_pvs(eye, point) {
            return false;
        }
        // Mines are not linked for traces: aim just above the disc and accept a hit right at it.
        let target = point + Vec3::new(0.0, 0.0, 4.0);
        let tr = world.trace_world_and_entities(
            eye,
            target,
            Vec3::ZERO,
            Vec3::ZERO,
            viewer,
            MASK_SHOT,
            false,
        );
        !tr.start_solid && (tr.fraction >= 1.0 || tr.end_pos.distance(target) <= 8.0)
    }

    /// g_teammapdata.c:G_CheckSpottedLandMines: every 500 ms each living covert ops looking
    /// through binoculars adds 50 spotting progress to the armed enemy mines in view; at 250 the
    /// mine is revealed (`modelindex2`) to everyone with the `PM_MINES` popup
    /// (`G_PopupMessageForMines`).
    fn spot_landmines(&mut self, level_time: i32, world: &dyn CollisionWorld) {
        if level_time.saturating_sub(self.ordnance.last_mine_spot_ms) < LANDMINE_SPOT_INTERVAL_MS {
            return;
        }
        self.ordnance.last_mine_spot_ms = level_time;
        if !self
            .ordnance
            .live
            .iter()
            .any(|o| o.spec.kind == OrdnanceKind::Landmine && o.armed && !o.spotted)
        {
            return;
        }
        let mut spotters: Vec<(i32, EntityTeam, Vec3, Vec3)> = self
            .players
            .iter()
            .filter(|(_, p)| {
                !p.spectator
                    && p.health > 0
                    && p.seat.is_none()
                    && matches!(p.team, EntityTeam::Axis | EntityTeam::Allies)
                    && !p.pm_ps.pm_flags.contains(PmFlags::LIMBO)
                    && p.player_class == PC_COVERTOPS
                    && p.pm_ps.eflags.contains(EntityFlags::ZOOMING)
            })
            .map(|(&client, p)| {
                (
                    client,
                    p.team,
                    p.pm_ps.origin + Vec3::new(0.0, 0.0, p.pm_ps.view_height as f32),
                    p.pm_ps.view_angles,
                )
            })
            .collect();
        spotters.sort_unstable_by_key(|s| s.0);
        for (client, team, eye, angles) in spotters {
            if !eye.is_finite() {
                continue;
            }
            let mut hint = None;
            let mut revealed: Vec<Vec3> = Vec::new();
            for o in &mut self.ordnance.live {
                if o.spec.kind != OrdnanceKind::Landmine
                    || !o.armed
                    || o.triggered
                    || o.spotted
                    || o.team == team
                    || !Self::visible_from_binoculars(world, client, eye, angles, o.origin)
                {
                    continue;
                }
                o.spotter = Some((client, level_time));
                o.spot_progress =
                    (o.spot_progress + LANDMINE_SPOT_PER_PASS).min(LANDMINE_SPOT_COMPLETED);
                if o.spot_progress >= LANDMINE_SPOT_COMPLETED {
                    o.spotted = true;
                    revealed.push(o.origin);
                }
                hint = Some((level_time, o.spot_progress));
            }
            if let Some(hint) = hint {
                self.ordnance.mine_spot_hints.insert(client, hint);
            }
            // `effect2Time`: the spotter's enemy (the mine's team).
            let mine_team = if team == EntityTeam::Axis {
                EntityTeam::Allies
            } else {
                EntityTeam::Axis
            };
            for origin in revealed {
                self.mines_spotted_popup(client, mine_team, origin, level_time);
                self.ordnance
                    .notify(client, "cp \"Landmine revealed\"".to_owned());
                self.add_skill_points(client, SK_MILITARY_INTELLIGENCE, 2.0, "spotting a landmine");
            }
        }
    }

    /// Per-frame ordnance upkeep: temp events, projectiles, charges, packs and queued strikes.
    pub(in crate::vehicles) fn run_ordnance(
        &mut self,
        level_time: i32,
        world: &dyn CollisionWorld,
    ) {
        self.tick_custom_vehicle_weapons(level_time, world);
        if self.ordnance.live.is_empty()
            && self.ordnance.packs.is_empty()
            && self.ordnance.planes.is_empty()
            && self.ordnance.temp_events.is_empty()
            && self.ordnance.strikes.is_empty()
        {
            return;
        }
        {
            let pool = &mut self.ordnance.pool;
            self.ordnance.temp_events.retain(|t| {
                let keep = t.expire_at_ms > level_time;
                if !keep {
                    pool.free(t.state.number, level_time);
                }
                keep
            });
            self.ordnance.planes.retain(|p| {
                let keep = p.expire_at_ms > level_time;
                if !keep {
                    pool.free(p.entity_num, level_time);
                }
                keep
            });
        }

        self.spot_landmines(level_time, world);
        if !self.ordnance.live.is_empty() {
            let mut bodies = std::mem::take(&mut self.player_bodies_scratch);
            self.fill_player_bodies(&mut bodies);
            let mut detonations: Vec<(OrdnanceSpec, i32, EntityTeam, Vec3, Vec3, i32)> = Vec::new();
            let mut spotter_impacts: Vec<(i32, EntityTeam, Vec3, Vec3, i32, i32)> = Vec::new();
            let mut markers: Vec<(i32, i32, EntityTeam, Vec3, Vec3)> = Vec::new();
            let mut lost_satchels: Vec<i32> = Vec::new();
            let live = std::mem::take(&mut self.ordnance.live);
            let mut kept = Vec::with_capacity(live.len());
            for mut o in live {
                let kind = o.spec.kind;
                let mut remove = false;
                let custom_gravity = self.custom_projectile_gravity_for(o.entity_num);
                let step_dt = (level_time.saturating_sub(o.last_step_ms) as f32 * 0.001).max(0.0);
                let mut custom_vel_start = None;
                if let Some(g_scale) = custom_gravity
                    && o.path.tr_type == TrajectoryType::Linear
                    && step_dt > 0.0
                {
                    let v0 = o.path.delta;
                    custom_vel_start = Some((v0, g_scale));
                    o.path.base = o.origin;
                    o.path.time = o.last_step_ms;
                    o.path.delta = v0
                        - Vec3::new(
                            0.0,
                            0.0,
                            0.5 * CUSTOM_PROJECTILE_GRAVITY * g_scale * step_dt,
                        );
                }
                let motion =
                    ordnance::step_missile(&mut o, level_time, world, &bodies, |id, pos| {
                        self.world_ents.train_velocity(id, pos)
                    });
                if let Some((v0, g_scale)) = custom_vel_start
                    && matches!(motion, Motion::Moving)
                {
                    o.path.base = o.origin;
                    o.path.time = level_time;
                    o.path.delta =
                        v0 - Vec3::new(0.0, 0.0, CUSTOM_PROJECTILE_GRAVITY * g_scale * step_dt);
                }
                match motion {
                    Motion::Impact {
                        pos,
                        normal,
                        hit_entity,
                    } => {
                        if kind == OrdnanceKind::SpotterShell {
                            spotter_impacts.push((
                                o.owner,
                                o.team,
                                pos,
                                normal,
                                hit_entity,
                                o.spotter_expire_at_ms,
                            ));
                        } else {
                            detonations.push((o.spec, o.owner, o.team, pos, normal, hit_entity));
                        }
                        remove = true;
                    }
                    Motion::Lost => remove = true,
                    Motion::Bounced { surface_flags, .. }
                    | Motion::Stopped { surface_flags, .. } => {
                        // G_MissileImpact: `EV_GRENADE_BOUNCE` on every bounce (rate-limited so a
                        // body wedged in geometry cannot flood the event slots).
                        if level_time.saturating_sub(o.last_bounce_event_ms)
                            >= BOUNCE_SOUND_COOLDOWN_MS
                        {
                            o.push_event(EV_GRENADE_BOUNCE, footstep_for_surface(surface_flags));
                            o.last_bounce_event_ms = level_time;
                        }
                    }
                    Motion::Moving => {}
                }
                if !remove
                    && !o.path.is_moving()
                    && kind.bounces()
                    && (matches!(motion, Motion::Stopped { .. })
                        || o.ground_entity != ENTITYNUM_WORLD)
                {
                    if let Some(id) = ordnance::support_entity(world, o.origin, kind.bounds()) {
                        // The last bounce can report a wall, body or stale ground contact.
                        o.ground_entity = id;
                    } else {
                        o.ground_entity = etgold_physics::ENTITYNUM_NONE;
                        o.path = Path::gravity(o.origin, Vec3::ZERO, level_time);
                    }
                }
                if !remove && o.in_sky && o.fuse_at_ms.is_some_and(|t| level_time >= t) {
                    // A fuse running out above the skybox hurts nobody: drop it quietly.
                    remove = true;
                }
                if !remove {
                    let fuse_due = o.fuse_at_ms.is_some_and(|t| level_time >= t);
                    match kind {
                        OrdnanceKind::SmokeMarker => {
                            if fuse_due && !o.strike_called {
                                o.strike_called = true;
                                markers.push((
                                    o.entity_num,
                                    o.owner,
                                    o.team,
                                    o.origin,
                                    o.thrower_origin,
                                ));
                            } else if fuse_due {
                                // G_ExplodeMissile: the canister goes off once the strike is called
                                // or refused (140 / 140, MOD_SMOKEGRENADE).
                                detonations.push((
                                    o.spec,
                                    o.owner,
                                    o.team,
                                    o.origin,
                                    Vec3::Z,
                                    ENTITYNUM_WORLD,
                                ));
                                remove = true;
                            }
                        }
                        OrdnanceKind::SmokeBomb => {
                            if o.smoke_since_ms.is_none() && fuse_due {
                                o.smoke_since_ms = Some(level_time);
                                o.expire_at_ms = level_time.saturating_add(18_000);
                            }
                        }
                        OrdnanceKind::Landmine => {
                            // Unarmed mines are inert (no fuse) until they expire.
                            if o.armed && !o.triggered {
                                // G_LandminePrime: live 2 s after arming, then G_LandmineThink
                                // -> LandMineTrigger (`effect1Time = 2`, `s.time` = trigger time).
                                let primed = level_time
                                    >= o.armed_at_ms.saturating_add(LANDMINE_PRIME_DELAY_MS);
                                if primed && self.landmine_occupied(o.origin, o.team, o.owner, true)
                                {
                                    o.triggered = true;
                                    o.triggered_at_ms = level_time;
                                    o.fuse_at_ms = None;
                                }
                            } else if o.triggered && o.fuse_at_ms.is_none() {
                                // LandminePostThink -> LandMinePostTrigger: blows 300 ms after
                                // nobody is left on it (an engineer may still defuse it meanwhile).
                                if !self.landmine_occupied(o.origin, o.team, o.owner, false) {
                                    o.fuse_at_ms =
                                        Some(level_time.saturating_add(LANDMINE_TRIGGER_DELAY_MS));
                                }
                            } else if fuse_due {
                                detonations.push((
                                    o.spec,
                                    o.owner,
                                    o.team,
                                    o.origin,
                                    Vec3::Z,
                                    ENTITYNUM_WORLD,
                                ));
                                remove = true;
                            }
                        }
                        OrdnanceKind::Spotter | OrdnanceKind::Satchel => {}
                        OrdnanceKind::SpotterShell => {
                            if fuse_due {
                                spotter_impacts.push((
                                    o.owner,
                                    o.team,
                                    o.origin,
                                    Vec3::Z,
                                    ENTITYNUM_WORLD,
                                    o.spotter_expire_at_ms,
                                ));
                                remove = true;
                            }
                        }
                        _ => {
                            if fuse_due {
                                detonations.push((
                                    o.spec,
                                    o.owner,
                                    o.team,
                                    o.origin,
                                    Vec3::Z,
                                    ENTITYNUM_WORLD,
                                ));
                                remove = true;
                            }
                        }
                    }
                }
                if !remove && level_time >= o.expire_at_ms {
                    remove = true;
                }
                if remove {
                    if kind == OrdnanceKind::Satchel {
                        lost_satchels.push(o.owner);
                    }
                    self.remove_custom_projectile_gravity(o.entity_num);
                    self.ordnance.pool.free(o.entity_num, level_time);
                } else {
                    kept.push(o);
                }
            }
            self.player_bodies_scratch = bodies;
            kept.append(&mut self.ordnance.live);
            self.ordnance.live = kept;

            for (spec, owner, team, pos, normal, hit_entity) in detonations {
                self.detonate_with_hit(
                    spec, owner, team, pos, normal, hit_entity, level_time, world,
                );
            }
            for (owner, team, pos, normal, hit_entity, spotter_expire_at_ms) in spotter_impacts {
                self.artillery_spotter_impact(
                    owner,
                    team,
                    pos,
                    normal,
                    hit_entity,
                    spotter_expire_at_ms,
                    level_time,
                    world,
                );
            }
            for owner in lost_satchels {
                self.reset_satchel_detonator(owner);
            }
            for (marker_ent, owner, team, marker, thrower) in markers {
                // weapon_checkAirStrike: with friendly fire off, the marker of a thrower who left
                // for the spectators fizzles harmlessly within 50 ms.
                let fizzles = self.players.get(&owner).is_none_or(|p| p.spectator);
                let explode_at_ms = if fizzles {
                    level_time.saturating_add((self.crandom() * 50.0) as i32)
                } else {
                    self.call_airstrike(owner, team, marker, thrower, level_time, world)
                };
                if let Some(m) = self
                    .ordnance
                    .live
                    .iter_mut()
                    .find(|o| o.entity_num == marker_ent)
                {
                    if fizzles {
                        m.spec.splash_damage = 0;
                    }
                    m.fuse_at_ms = Some(explode_at_ms.max(level_time));
                    m.expire_at_ms = explode_at_ms.max(level_time).saturating_add(1_000);
                }
            }
        }
        self.run_packs(level_time, world);

        if self.ordnance.strikes.iter().any(|s| level_time >= s.at_ms) {
            let mut due = Vec::new();
            let mut i = 0usize;
            while i < self.ordnance.strikes.len() {
                if level_time >= self.ordnance.strikes[i].at_ms {
                    due.push(self.ordnance.strikes.remove(i));
                } else {
                    i += 1;
                }
            }
            for strike in due {
                match strike.kind {
                    StrikeKind::AirstrikeBomb => {
                        self.detonate(
                            strike.spec,
                            strike.owner,
                            strike.team,
                            strike.origin,
                            Vec3::Z,
                            level_time,
                            world,
                        );
                    }
                    StrikeKind::ArtillerySpotter {
                        spotter_expire_at_ms,
                    } => {
                        self.spawn_falling_arty_shell(
                            strike.spec,
                            strike.owner,
                            strike.team,
                            strike.origin,
                            spotter_expire_at_ms,
                            level_time,
                            world,
                        );
                    }
                    StrikeKind::ArtilleryShell => {
                        self.spawn_falling_arty_shell(
                            strike.spec,
                            strike.owner,
                            strike.team,
                            strike.origin,
                            0,
                            level_time,
                            world,
                        );
                    }
                }
            }
        }
    }

    pub(in crate::vehicles) fn reset_satchel_detonator(&mut self, owner: i32) {
        let Some(p) = self.players.get_mut(&owner) else {
            return;
        };
        let det = weapon_slot(weapon_entry(WP_SATCHEL_DET).clip_index);
        let satchel = weapon_slot(weapon_entry(WP_SATCHEL).clip_index);
        if p.pm_ps.ammoclip[det] == 0 {
            return;
        }
        p.pm_ps.ammoclip[det] = 0;
        p.pm_ps.ammoclip[satchel] = 1;
        p.wire_ps.ammoclip[det] = 0;
        p.wire_ps.ammoclip[satchel] = 1;
    }

    pub(in crate::vehicles) fn remove_owned_satchels(&mut self, client: i32, level_time: i32) {
        let pool = &mut self.ordnance.pool;
        self.ordnance.live.retain(|o| {
            let drop = o.owner == client && o.spec.kind == OrdnanceKind::Satchel;
            if drop {
                pool.free(o.entity_num, level_time);
            }
            !drop
        });
    }

    pub(in crate::vehicles) fn detonate_satchels(
        &mut self,
        client: i32,
        level_time: i32,
        world: &dyn CollisionWorld,
    ) {
        let mut blown = Vec::new();
        let pool = &mut self.ordnance.pool;
        self.ordnance.live.retain(|o| {
            let blow = o.owner == client && o.spec.kind == OrdnanceKind::Satchel;
            if blow {
                pool.free(o.entity_num, level_time);
                blown.push((o.spec, o.team, o.origin));
            }
            !blow
        });
        // Always empty the detonator so it never gets stuck when no satchels remain.
        self.reset_satchel_detonator(client);
        for (spec, team, origin) in blown {
            self.detonate(spec, client, team, origin, Vec3::Z, level_time, world);
        }
    }

    /// Collect sorted `(axis_zoomed_covertops, allies_zoomed_covertops)` client numbers for
    /// `G_LandmineSnapshotCallback` reveal lists.
    pub(in crate::vehicles) fn zoomed_covertops_by_team(&self) -> (Vec<i32>, Vec<i32>) {
        let mut axis = Vec::new();
        let mut allies = Vec::new();
        for (&client, p) in &self.players {
            if p.spectator
                || p.player_class != PC_COVERTOPS
                || !p.pm_ps.eflags.contains(EntityFlags::ZOOMING)
            {
                continue;
            }
            match p.team {
                EntityTeam::Axis => axis.push(client),
                EntityTeam::Allies => allies.push(client),
                EntityTeam::Neutral => {}
            }
        }
        axis.sort_unstable();
        allies.sort_unstable();
        (axis, allies)
    }

    /// g_missile.c:G_LandmineSnapshotCallback for ordnance entity `entity_num`: `Some(reveal_to)`
    /// when it is an armed, untriggered, unspotted landmine the enemy team must not receive,
    /// listing the enemy covert ops zoomed in with binoculars, who still get it. Own team and
    /// spectators always receive it. PVS is left to the interest engine; Battle Sense and
    /// shoutcasters are not ported.
    #[cfg(test)]
    pub(in crate::vehicles) fn landmine_enemy_reveal(&self, entity_num: i32) -> Option<Vec<i32>> {
        let mine = self
            .ordnance
            .live
            .iter()
            .find(|o| o.entity_num == entity_num && o.landmine_hidden_from_enemies())?;
        let (axis, allies) = self.zoomed_covertops_by_team();
        let reveal = match mine.team {
            EntityTeam::Axis => allies,
            EntityTeam::Allies => axis,
            EntityTeam::Neutral => Vec::new(),
        };
        Some(reveal)
    }

    /// Ordnance, packs, planes and temp events as
    /// `(state, team, single client, broadcast, hidden_landmine)`.
    pub(in crate::vehicles) fn ordnance_entities(
        &self,
    ) -> Vec<(EntityState, EntityTeam, Option<i32>, bool, bool)> {
        let now = self.last_frame_time;
        let mut out = Vec::with_capacity(
            self.ordnance.live.len()
                + self.ordnance.packs.len()
                + self.ordnance.planes.len()
                + self.ordnance.temp_events.len(),
        );
        let attach = |state: &mut EntityState, ground| {
            if self.world_ents.on_train(ground) {
                // Interpolate the committed item positions. The default mover adjustment
                // rotates around the viewer, which is wrong for remote points on a curve.
                state.ground_entity_num = ground;
                state.pos.tr_type = TrajectoryType::Interpolate;
                state.pos.tr_type_raw = TrajectoryType::Interpolate.as_i32();
            }
        };
        for o in &self.ordnance.live {
            let mut state = o.entity_state(i32::from(o.team.wire_id()), now);
            if !o.path.is_moving() {
                attach(&mut state, o.ground_entity);
            }
            out.push((state, o.team, None, false, o.landmine_hidden_from_enemies()));
        }
        for pack in &self.ordnance.packs {
            let team = self
                .players
                .get(&pack.owner)
                .map_or(EntityTeam::Neutral, |p| p.team);
            let mut state = pack.entity_state();
            if !pack.path.is_moving() {
                attach(&mut state, pack.ground_entity);
            }
            out.push((state, team, None, false, false));
        }
        // Weapons dropped by players entering limbo (`TossWeapons`).
        for drop in &self.ordnance.weapon_drops {
            out.push((drop.entity_state(), EntityTeam::Neutral, None, false, false));
        }
        for plane in &self.ordnance.planes {
            if now >= plane.spawn_ms {
                out.push((
                    plane.entity_state(i32::from(plane.team.wire_id()), now),
                    plane.team,
                    None,
                    false,
                    false,
                ));
            }
        }
        for t in &self.ordnance.temp_events {
            out.push((
                t.state,
                EntityTeam::Neutral,
                t.single_client,
                t.broadcast,
                false,
            ));
        }
        out
    }

    /// Append ordnance, packs, weapon drops, planes, and temp events directly into `out` as
    /// [`TrackedEntity`] records without allocating an intermediate tuple `Vec`.
    pub(in crate::vehicles) fn append_ordnance_tracked_entities(
        &self,
        out: &mut Vec<TrackedEntity>,
    ) {
        let now = self.last_frame_time;
        let attach = |state: &mut EntityState, ground| {
            if self.world_ents.on_train(ground) {
                state.ground_entity_num = ground;
                state.pos.tr_type = TrajectoryType::Interpolate;
                state.pos.tr_type_raw = TrajectoryType::Interpolate.as_i32();
            }
        };
        let mut zoomed_covertops: Option<(Vec<i32>, Vec<i32>)> = None;
        for o in &self.ordnance.live {
            let mut state = o.entity_state(i32::from(o.team.wire_id()), now);
            if !o.path.is_moving() {
                attach(&mut state, o.ground_entity);
            }
            let mut tracked = TrackedEntity::new(
                state,
                o.team,
                false,
                ordnance::GRENADE_MINS,
                ordnance::GRENADE_MAXS,
            );
            if o.landmine_hidden_from_enemies() {
                let (axis_zoomed, allies_zoomed) =
                    zoomed_covertops.get_or_insert_with(|| self.zoomed_covertops_by_team());
                let reveal = match o.team {
                    EntityTeam::Axis => allies_zoomed.clone(),
                    EntityTeam::Allies => axis_zoomed.clone(),
                    EntityTeam::Neutral => Vec::new(),
                };
                tracked = tracked.with_enemy_secret(reveal);
            }
            out.push(tracked);
        }
        for pack in &self.ordnance.packs {
            let team = self
                .players
                .get(&pack.owner)
                .map_or(EntityTeam::Neutral, |p| p.team);
            let mut state = pack.entity_state();
            if !pack.path.is_moving() {
                attach(&mut state, pack.ground_entity);
            }
            out.push(TrackedEntity::new(
                state,
                team,
                false,
                ordnance::GRENADE_MINS,
                ordnance::GRENADE_MAXS,
            ));
        }
        for drop in &self.ordnance.weapon_drops {
            out.push(TrackedEntity::new(
                drop.entity_state(),
                EntityTeam::Neutral,
                false,
                ordnance::GRENADE_MINS,
                ordnance::GRENADE_MAXS,
            ));
        }
        for plane in &self.ordnance.planes {
            if now >= plane.spawn_ms {
                out.push(TrackedEntity::new(
                    plane.entity_state(i32::from(plane.team.wire_id()), now),
                    plane.team,
                    false,
                    ordnance::GRENADE_MINS,
                    ordnance::GRENADE_MAXS,
                ));
            }
        }
        for t in &self.ordnance.temp_events {
            let mut tracked = TrackedEntity::new(
                t.state,
                EntityTeam::Neutral,
                false,
                ordnance::GRENADE_MINS,
                ordnance::GRENADE_MAXS,
            );
            if let Some(recipient) = t.single_client {
                tracked = tracked.with_single_client(recipient);
            }
            if t.broadcast {
                tracked = tracked.with_broadcast();
            }
            out.push(tracked);
        }
    }
}
