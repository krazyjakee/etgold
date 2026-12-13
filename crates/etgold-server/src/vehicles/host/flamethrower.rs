//! Flamethrower (WS15, audit A#37 / A#38): g_weapon.c:`Weapon_FlamethrowerFire` /
//! `G_BurnMeGood`, g_missile.c:`fire_flamechunk` / `G_RunFlamechunk` / `G_FlameDamage` /
//! `G_BurnTarget`, and the g_active.c:`P_WorldEffects` afterburn.
//!
//! ET's flame chunks are `SVF_NOCLIENT` (clients draw the stream themselves from `EF_FIRING`),
//! so here they are plain server-side state and never take an entity slot. Burning players carry
//! `onFireStart` / `onFireEnd` on their entity and `ps.onFireStart` for the cgame's burn effects.
//! Fuel use is pmove's (`PM_WeaponUseAmmo`, one per 50 ms shot); the flamer has no heat.

use etgold_physics::bg_classes::WP_FLAMETHROWER;
use etgold_physics::{
    CollisionWorld, ENTITYNUM_NONE, MASK_SHOT, MASK_WATER, PmFlags, SURF_NOIMPACT,
    SURFACE_CLIP_EPSILON, angle_vectors, snap_vector,
};
use glam::Vec3;

use super::NativeVehicleGameHost;
use crate::interest::EntityTeam;
use crate::vehicles::combat::{DamageCause, GIB_HEALTH, Knockback, MOD_FLAMETHROWER};
use crate::vehicles::ordnance::PW_INVULNERABLE;

/// `FLAME_START_SIZE`: a fresh chunk's burn radius (`ent->speed`).
const FLAME_START_SIZE: f32 = 1.0;
/// `FLAME_START_MAX_SIZE`: chunks grow 10 u per server frame up to this radius.
const FLAME_START_MAX_SIZE: f32 = 140.0;
/// `FLAME_START_SPEED`: nozzle speed.
const FLAME_START_SPEED: f32 = 1200.0;
/// `FLAME_MIN_SPEED`.
const FLAME_MIN_SPEED: f32 = 60.0;
/// `FLAME_FRICTION_PER_SEC` (`2 * FLAME_START_SPEED`).
const FLAME_FRICTION_PER_SEC: f32 = 2.0 * FLAME_START_SPEED;
/// `FLAME_LIFETIME`: `(int)((FLAMETHROWER_RANGE + 50) / FLAME_START_SPEED * 1000)`.
const FLAME_LIFETIME_MS: i32 = 2_125;
/// `G_RunFlamechunk` frees a chunk once it is older than `FLAME_LIFETIME - 150`.
const FLAME_FREE_AGE_MS: i32 = FLAME_LIFETIME_MS - 150;
/// `fire_flamechunk`: `s.pos.trDuration` (chunks decelerate this long).
const FLAME_DECEL_MS: i32 = 550;
/// `weapFireTable[WP_FLAMETHROWER].boundingBox`: +-4.
const FLAME_CHUNK_HALF: f32 = 4.0;
/// `DEFAULT_SV_FRAMETIME` (direct-hit burn gate, chunk growth step).
const SV_FRAMETIME_MS: i32 = 50;
/// `FRAMETIME` (indirect burn gate, chunk damage cycle).
const FRAMETIME_MS: i32 = 100;
/// `FIRE_FLASH_TIME`: a burn keeps the target alight this long.
const FIRE_FLASH_TIME_MS: i32 = 2_000;
/// g_active.c `MIN_BURN_INTERVAL`: afterburn ticks.
const MIN_BURN_INTERVAL_MS: i32 = 399;
/// `weaponTable[WP_FLAMETHROWER].damage`.
const FLAMETHROWER_DAMAGE: i32 = 5;
/// `Weapon_FlamethrowerFire` self-burn probe: 77 u from the eye, within 21 u of it horizontally.
const SELF_BURN_PROBE: f32 = 77.0;
const SELF_BURN_RADIUS_SQ: f32 = 441.0;
/// `client->flametime = level.time + 2500` ("flamethrower exploit fix": stay broadcast).
const FLAME_BROADCAST_MS: i32 = 2_500;
/// Safety cap on live chunks (one per flamer per 100 ms keeps far below it).
const MAX_FLAME_CHUNKS: usize = 1_024;

/// One `ET_FLAMETHROWER_CHUNK`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(in crate::vehicles) struct FlameChunk {
    /// `r.ownerNum` / `parent`.
    owner: i32,
    owner_team: EntityTeam,
    /// `r.currentOrigin`.
    origin: Vec3,
    /// `s.pos.trDelta`.
    delta: Vec3,
    /// `s.pos.trTime`: last move.
    tr_time: i32,
    /// `timestamp`: spawn time.
    timestamp: i32,
    /// `speed`: the burn radius.
    size: f32,
    /// `flameQuotaTime`: next `G_FlameDamage` sweep.
    damage_at: i32,
}

/// Cached touchable player world AABB for a single `run_flames` tick.
#[derive(Debug, Clone, Copy)]
struct FlamePlayerBox {
    client: i32,
    mins: Vec3,
    maxs: Vec3,
}

/// Live flame chunks and reusable per-tick collision scratch buffers.
#[derive(Debug, Default)]
pub(in crate::vehicles) struct FlameState {
    chunks: Vec<FlameChunk>,
    /// Level time of the previous run (`level.frameTime` for chunk growth).
    last_run_ms: Option<i32>,
    touchable_scratch: Vec<FlamePlayerBox>,
    bodies_scratch: Vec<i32>,
}

impl FlameState {
    #[cfg(test)]
    pub(in crate::vehicles) fn chunk_count(&self) -> usize {
        self.chunks.len()
    }

    /// Forget every chunk (map restart).
    pub(in crate::vehicles) fn clear(&mut self) {
        self.chunks.clear();
        self.last_run_ms = None;
    }
}

/// `G_RunFlamechunk` bounce: reflect `vel` off `normal` and scale `speed` by how head-on the hit
/// was. Returns the new `trDelta`.
fn bounce_flame(vel: Vec3, speed: f32, normal: Vec3) -> Vec3 {
    let dot = vel.dot(normal);
    let reflected = (vel - 2.0 * dot * normal).normalize_or_zero();
    let speed = (speed * 0.5 * (0.25 + 0.75 * ((dot + 1.0) * 0.5))).max(FLAME_MIN_SPEED);
    reflected * speed
}

/// Slab test of the ray `start + dir * t` against `[mins, maxs]`: entry distance in
/// `[0, max_t]` and entry-face normal (`-dir` when `start` is already inside, `t == 0`).
fn ray_box(start: Vec3, dir: Vec3, mins: Vec3, maxs: Vec3, max_t: f32) -> Option<(f32, Vec3)> {
    let mut t_enter = 0.0_f32;
    let mut t_exit = max_t;
    let mut normal = -dir;
    for axis in 0..3 {
        let (o, d) = (start[axis], dir[axis]);
        if d.abs() < 1e-6 {
            if o < mins[axis] || o > maxs[axis] {
                return None;
            }
            continue;
        }
        let inv = 1.0 / d;
        let (mut t1, mut t2) = ((mins[axis] - o) * inv, (maxs[axis] - o) * inv);
        let mut face = Vec3::ZERO;
        face[axis] = -d.signum();
        if t1 > t2 {
            std::mem::swap(&mut t1, &mut t2);
        }
        if t1 > t_enter {
            t_enter = t1;
            normal = face;
        }
        t_exit = t_exit.min(t2);
        if t_enter > t_exit {
            return None;
        }
    }
    // Touching the surface while leaving it is no hit.
    (t_exit > 0.0).then_some((t_enter, normal))
}

impl NativeVehicleGameHost {
    /// `Weapon_FlamethrowerFire`: set yourself alight when the nozzle points at your own feet,
    /// stay broadcast for 2.5 s and (`fire_flamechunk`, every other shot) emit a chunk from
    /// just below-right of the eye at `FLAME_START_SPEED`.
    pub(in crate::vehicles) fn fire_flamethrower(
        &mut self,
        client: i32,
        level_time: i32,
        world: &dyn CollisionWorld,
    ) {
        let Some((origin, mins_z, view_height, angles, team)) = self
            .players
            .get(&client)
            .filter(|p| !p.spectator && p.health > 0 && p.seat.is_none())
            .map(|p| {
                (
                    p.pm_ps.origin,
                    p.pm_ps.mins.z,
                    p.pm_ps.view_height as f32,
                    p.pm_ps.view_angles,
                    p.team,
                )
            })
        else {
            return;
        };
        let eye = origin + Vec3::new(0.0, 0.0, view_height);
        if !eye.is_finite() || !angles.is_finite() {
            return;
        }
        let (forward, right, up) = angle_vectors(angles);
        let forward = forward.normalize_or_zero();
        if forward == Vec3::ZERO {
            return;
        }

        // "Prevent flame thrower cheat, run & fire while aiming at the ground, don't get hurt."
        let half = Vec3::splat(FLAME_CHUNK_HALF);
        let tr = world.trace_world_and_entities(
            eye,
            eye + forward * SELF_BURN_PROBE,
            -half,
            half,
            ENTITYNUM_NONE,
            MASK_SHOT | MASK_WATER,
            false,
        );
        if tr.fraction < 1.0
            && tr.end_pos.z > origin.z + mins_z - 8.0
            && tr.end_pos.z < origin.z
            && (eye - tr.end_pos).truncate().length_squared() < SELF_BURN_RADIUS_SQ
        {
            self.burn_me_good(client, client, None, true, level_time, world);
        }

        let Some(p) = self.players.get_mut(&client) else {
            return;
        };
        p.burn.broadcast_until = level_time.saturating_add(FLAME_BROADCAST_MS);
        // `fire_flamechunk`: "Only spawn every other frame".
        if p.burn.skip_next_chunk {
            p.burn.skip_next_chunk = false;
            return;
        }
        p.burn.skip_next_chunk = true;
        if self.flames.chunks.len() >= MAX_FLAME_CHUNKS {
            return;
        }
        let start = eye - forward * 8.0 + right * 10.0 - up * 6.0;
        let mut delta = forward * FLAME_START_SPEED;
        snap_vector(&mut delta);
        self.flames.chunks.push(FlameChunk {
            owner: client,
            owner_team: team,
            origin: start,
            delta,
            tr_time: level_time,
            timestamp: level_time,
            size: FLAME_START_SIZE,
            // Damage sweeps stay on 100 ms boundaries however the trigger is tapped.
            damage_at: level_time.saturating_add(FRAMETIME_MS)
                - level_time.rem_euclid(FRAMETIME_MS),
        });
    }

    /// Per-frame flamethrower work: move, bounce and burn with every chunk (`G_RunFlamechunk`),
    /// then the burning players' afterburn (`P_WorldEffects`).
    pub(in crate::vehicles) fn run_flames(&mut self, level_time: i32, world: &dyn CollisionWorld) {
        let frame_ms = self
            .flames
            .last_run_ms
            .map_or(SV_FRAMETIME_MS, |last| level_time.saturating_sub(last))
            .clamp(0, 4 * FRAMETIME_MS);
        self.flames.last_run_ms = Some(level_time);
        if !self.flames.chunks.is_empty() {
            let mut chunks = std::mem::take(&mut self.flames.chunks);
            let mut touchable = std::mem::take(&mut self.flames.touchable_scratch);
            let mut bodies_scratch = std::mem::take(&mut self.flames.bodies_scratch);
            touchable.clear();
            let mut union_mins = Vec3::splat(f32::INFINITY);
            let mut union_maxs = Vec3::splat(f32::NEG_INFINITY);
            for (&client, p) in &self.players {
                if !Self::flame_can_touch(p) {
                    continue;
                }
                let o = p.wire_ps.origin;
                let mins = o + p.pm_ps.mins;
                let maxs = o + p.pm_ps.maxs;
                union_mins = union_mins.min(mins);
                union_maxs = union_maxs.max(maxs);
                touchable.push(FlamePlayerBox { client, mins, maxs });
            }
            touchable.sort_unstable_by_key(|b| b.client);
            let union_bounds = (!touchable.is_empty()).then_some((union_mins, union_maxs));

            chunks.retain_mut(|chunk| {
                self.run_flamechunk(
                    chunk,
                    frame_ms,
                    level_time,
                    world,
                    &touchable,
                    union_bounds,
                    &mut bodies_scratch,
                )
            });
            // Chunks cannot be spawned while running, but keep any that were.
            chunks.append(&mut self.flames.chunks);
            self.flames.chunks = chunks;
            touchable.clear();
            self.flames.touchable_scratch = touchable;
            bodies_scratch.clear();
            self.flames.bodies_scratch = bodies_scratch;
        }
        self.run_afterburn(level_time, world);
    }

    /// `G_RunFlamechunk`. Returns `false` once the chunk is freed.
    #[allow(clippy::too_many_arguments)]
    fn run_flamechunk(
        &mut self,
        chunk: &mut FlameChunk,
        frame_ms: i32,
        now: i32,
        world: &dyn CollisionWorld,
        touchable: &[FlamePlayerBox],
        union_bounds: Option<(Vec3, Vec3)>,
        bodies_scratch: &mut Vec<i32>,
    ) -> bool {
        let dt = now.saturating_sub(chunk.tr_time).max(0) as f32 / 1000.0;
        let age = now.saturating_sub(chunk.timestamp);
        let mut speed = chunk.delta.length();
        let vel = chunk.delta.normalize_or_zero();
        if age <= SV_FRAMETIME_MS {
            speed = FLAME_START_SPEED;
        } else if age <= FLAME_DECEL_MS {
            speed = (speed - dt * FLAME_FRICTION_PER_SEC).max(FLAME_MIN_SPEED);
            chunk.delta = vel * speed;
        }
        chunk.tr_time = now;
        let new_origin = chunk.origin + chunk.delta * dt;
        if !new_origin.is_finite() {
            return false;
        }

        let half = Vec3::splat(FLAME_CHUNK_HALF);
        let tr = world.trace_world_and_entities(
            chunk.origin,
            new_origin,
            -half,
            half,
            ENTITYNUM_NONE,
            MASK_SHOT | MASK_WATER,
            false,
        );
        // Players are not in the collision world: sweep the chunk box against their boxes
        // (`CONTENTS_BODY` / `CONTENTS_CORPSE`), skipping the owner like `r.ownerNum`.
        let travel = new_origin - chunk.origin;
        let travel_len = travel.length();
        let world_t = if tr.start_solid {
            0.0
        } else {
            tr.fraction * travel_len
        };
        let mut body_hit: Option<(i32, f32, Vec3)> = None;
        if travel_len > 1e-4
            && let Some((union_mins, union_maxs)) = union_bounds
        {
            let sweep_mins = chunk.origin.min(new_origin) - half;
            let sweep_maxs = chunk.origin.max(new_origin) + half;
            if crate::vehicles::aabb_overlaps(sweep_mins, sweep_maxs, union_mins, union_maxs) {
                let dir = travel / travel_len;
                for b in touchable {
                    if b.client == chunk.owner {
                        continue;
                    }
                    if let Some((t, normal)) =
                        ray_box(chunk.origin, dir, b.mins - half, b.maxs + half, world_t)
                        && body_hit.is_none_or(|(_, best, _)| t < best)
                        && self
                            .players
                            .get(&b.client)
                            .is_some_and(Self::flame_can_touch)
                    {
                        body_hit = Some((b.client, t, normal));
                    }
                }
            }
        }

        let mut ignore = None;
        match body_hit {
            _ if tr.start_solid => chunk.delta = Vec3::ZERO,
            // Starting inside a body is a `startsolid` trace too.
            Some((_, t, _)) if t <= 0.0 => chunk.delta = Vec3::ZERO,
            Some((cid, t, normal)) => {
                // Stop just short of the box like a trace's `SURFACE_CLIP_EPSILON` endpos.
                chunk.origin += travel / travel_len * (t - SURFACE_CLIP_EPSILON).max(0.0);
                chunk.delta = bounce_flame(vel, speed, normal);
                self.burn_target(chunk, cid, true, now, world);
                ignore = Some(cid);
            }
            None if tr.fraction < 1.0 && tr.surface_flags & SURF_NOIMPACT == 0 => {
                chunk.origin = tr.end_pos;
                chunk.delta = bounce_flame(vel, speed, tr.plane_normal);
            }
            None => chunk.origin = new_origin,
        }

        // "Do damage to nearby entities, every 100ms".
        if chunk.damage_at <= now {
            chunk.damage_at = now.saturating_add(FRAMETIME_MS);
            self.flame_damage(
                chunk,
                ignore,
                now,
                world,
                touchable,
                union_bounds,
                bodies_scratch,
            );
        }

        if chunk.size < FLAME_START_MAX_SIZE {
            chunk.size = (chunk.size + 10.0 * (frame_ms as f32 / SV_FRAMETIME_MS as f32))
                .min(FLAME_START_MAX_SIZE);
        }
        age <= FLAME_FREE_AGE_MS
    }

    /// `takedamage` for flames: living or wounded bodies still in the world.
    fn flame_can_touch(p: &crate::vehicles::player::NativePlayer) -> bool {
        !p.spectator && p.health > GIB_HEALTH && !p.pm_ps.pm_flags.contains(PmFlags::LIMBO)
    }

    /// `G_FlameDamage`: `G_BurnTarget` every body whose box meets the chunk's
    /// `radius * sqrt(2)` cube, except the one it just hit directly.
    #[allow(clippy::too_many_arguments)]
    fn flame_damage(
        &mut self,
        chunk: &FlameChunk,
        ignore: Option<i32>,
        now: i32,
        world: &dyn CollisionWorld,
        touchable: &[FlamePlayerBox],
        union_bounds: Option<(Vec3, Vec3)>,
        bodies_scratch: &mut Vec<i32>,
    ) {
        let Some((union_mins, union_maxs)) = union_bounds else {
            return;
        };
        let reach = Vec3::splat(std::f32::consts::SQRT_2 * chunk.size);
        let (bmin, bmax) = (chunk.origin - reach, chunk.origin + reach);
        if !crate::vehicles::aabb_overlaps(bmin, bmax, union_mins, union_maxs) {
            return;
        }
        bodies_scratch.clear();
        for b in touchable {
            if Some(b.client) != ignore
                && crate::vehicles::aabb_overlaps(bmin, bmax, b.mins, b.maxs)
            {
                bodies_scratch.push(b.client);
            }
        }
        for &cid in bodies_scratch.iter() {
            self.burn_target(chunk, cid, false, now, world);
        }
    }

    /// `G_BurnTarget` for a client: invulnerable and submerged bodies are put out, teammates
    /// (and the owner) are spared (`g_friendlyFire 0`), and the eye must be within the chunk's
    /// radius (any distance for a direct hit) with no wall in between.
    fn burn_target(
        &mut self,
        chunk: &FlameChunk,
        body: i32,
        direct: bool,
        now: i32,
        world: &dyn CollisionWorld,
    ) {
        let Some(p) = self.players.get_mut(&body) else {
            return;
        };
        if !Self::flame_can_touch(p) {
            return;
        }
        // "don't catch fire if invulnerable or same team in no FF"
        if p.wire_ps.powerups[PW_INVULNERABLE] > now {
            p.burn.quota = 0;
            p.burn.on_fire_end = now.saturating_sub(1);
            return;
        }
        if chunk.owner_team != EntityTeam::Neutral && p.team == chunk.owner_team {
            return;
        }
        // "don't catch fire if under water"
        if p.pm_ps.water_level >= 3 {
            p.burn.quota = 0;
            p.burn.on_fire_end = now.saturating_sub(1);
            return;
        }
        let point = p.wire_ps.origin + Vec3::new(0.0, 0.0, p.wire_ps.viewheight as f32);
        let dist = point.distance(chunk.origin);
        // "The person who shot the flame only burns when within 1/2 the radius".
        if body == chunk.owner && dist >= chunk.size * 0.5 {
            return;
        }
        if !direct && dist >= chunk.size {
            return;
        }
        // "prevents damage through walls"
        let tr = world.trace_world_and_entities(
            chunk.origin,
            point,
            Vec3::ZERO,
            Vec3::ZERO,
            ENTITYNUM_NONE,
            MASK_SHOT,
            false,
        );
        if tr.fraction < 1.0 {
            return;
        }
        let Some(p) = self.players.get_mut(&body) else {
            return;
        };
        // The damage quota cools off at 2.5 per second.
        if p.burn.quota_time != 0 && p.burn.quota > 0 {
            let cooled = (now.saturating_sub(p.burn.quota_time) as f32 / 1000.0 * 2.5) as i32;
            p.burn.quota = (p.burn.quota - cooled).max(0);
        }
        self.burn_me_good(chunk.owner, body, Some(chunk.origin), direct, now, world);
    }

    /// `G_BurnMeGood`: 5 `MOD_FLAMETHROWER` damage, at most every 50 ms for direct hits and
    /// 100 ms otherwise, and keep the body alight for `FIRE_FLASH_TIME`. `chunk_origin` is the
    /// flame's position (`None` for the self-burn, which uses the shooter's origin).
    pub(in crate::vehicles) fn burn_me_good(
        &mut self,
        attacker: i32,
        body: i32,
        chunk_origin: Option<Vec3>,
        direct: bool,
        now: i32,
        world: &dyn CollisionWorld,
    ) {
        let attacker_origin = self.players.get(&attacker).map(|a| a.wire_ps.origin);
        let Some(p) = self.players.get_mut(&body) else {
            return;
        };
        let gate = if direct {
            SV_FRAMETIME_MS
        } else {
            FRAMETIME_MS
        };
        if now < p.burn.last_burned_ms.saturating_add(gate) {
            return;
        }
        let frame = now - now.rem_euclid(SV_FRAMETIME_MS);
        p.burn.quota = p.burn.quota.saturating_add(5);
        p.burn.quota_time = frame;
        p.burn.last_burned_ms = frame;
        let from = chunk_origin.or(attacker_origin);
        // `G_Damage(..., vec3_origin, ...)`: no push, but the knockback timer still runs.
        let knockback = Knockback {
            dir: Vec3::ZERO,
            take: FLAMETHROWER_DAMAGE,
            half: false,
        };
        let _ = self.damage_player_ext(
            body,
            attacker,
            FLAMETHROWER_DAMAGE,
            DamageCause::new(MOD_FLAMETHROWER, WP_FLAMETHROWER),
            from,
            Some(knockback),
            now,
            world,
        );
        // "make em burn"
        if let Some(p) = self.players.get_mut(&body)
            && !p.spectator
            && !p.pm_ps.pm_flags.contains(PmFlags::LIMBO)
            && (p.health <= 0 || p.burn.quota > 0)
        {
            if p.burn.on_fire_end < now {
                p.burn.on_fire_start = now;
            }
            p.burn.on_fire_end = now.saturating_add(FIRE_FLASH_TIME_MS);
            p.burn.attacker = attacker;
            p.wire_ps.on_fire_start = now;
        }
    }

    /// `P_WorldEffects` burn block: every `MIN_BURN_INTERVAL` a living player still alight takes
    /// 5 `MOD_FLAMETHROWER` damage (no knockback) credited to whoever set them on fire.
    fn run_afterburn(&mut self, now: i32, world: &dyn CollisionWorld) {
        let mut burning: Vec<(i32, i32)> = Vec::new();
        for (&cid, p) in &mut self.players {
            if p.burn.on_fire_end == 0
                || p.spectator
                || p.pm_ps.pm_flags.contains(PmFlags::LIMBO)
                || now.saturating_sub(p.burn.last_burn_tick_ms) < MIN_BURN_INTERVAL_MS
            {
                continue;
            }
            p.burn.last_burn_tick_ms = now;
            if p.burn.on_fire_end > now && p.health > 0 {
                burning.push((cid, p.burn.attacker));
            }
        }
        burning.sort_unstable();
        for (cid, attacker) in burning {
            let cause = DamageCause::new(MOD_FLAMETHROWER, WP_FLAMETHROWER);
            let _ = self.damage_player(cid, attacker, FLAMETHROWER_DAMAGE, cause, None, now, world);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flame_lifetime_matches_et_constants() {
        // `(int)((2500 + 50) / 1200 * 1000)`.
        assert_eq!(
            FLAME_LIFETIME_MS,
            ((2_500.0_f32 + 50.0) / FLAME_START_SPEED * 1000.0) as i32
        );
        assert_eq!(FLAME_FREE_AGE_MS, 1_975);
    }

    #[test]
    fn head_on_bounce_loses_most_speed_and_reverses() {
        let out = bounce_flame(Vec3::X, 1_000.0, -Vec3::X);
        // dot = -1: speed * 0.5 * 0.25 = 125.
        assert!((out.x + 125.0).abs() < 1e-3, "{out:?}");
        // Grazing hits keep half the speed; the floor is FLAME_MIN_SPEED.
        let graze = bounce_flame(Vec3::X, 100.0, -Vec3::X);
        assert!((graze.length() - FLAME_MIN_SPEED).abs() < 1e-3);
    }

    #[test]
    fn ray_box_reports_entry_face_and_inside_starts() {
        let (mins, maxs) = (Vec3::splat(-10.0), Vec3::splat(10.0));
        let (t, n) = ray_box(Vec3::new(-30.0, 0.0, 0.0), Vec3::X, mins, maxs, 100.0).expect("hit");
        assert!((t - 20.0).abs() < 1e-4);
        assert_eq!(n, -Vec3::X);
        let (t, _) = ray_box(Vec3::ZERO, Vec3::X, mins, maxs, 100.0).expect("inside");
        assert_eq!(t, 0.0);
        assert!(ray_box(Vec3::new(-30.0, 0.0, 0.0), Vec3::X, mins, maxs, 5.0).is_none());
    }
}
