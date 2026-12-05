//! `func_explosive`, `func_static`, trigger graph (`trigger_multiple`, `trigger_once`,
//! `trigger_push`, `target_relay`, `target_delay`), and `misc_commandmap_marker` OID publishing.

use std::collections::VecDeque;

use etgold_net::EntityState;
use etgold_physics::{
    CONTENTS_SOLID, CollisionWorld, ENTITYNUM_NONE, ENTITYNUM_WORLD, LinkedEntity, MASK_SOLID,
    PmFlags, STAND_MAXS, STAND_MINS,
};
use glam::Vec3;

use super::parse::{
    CommandMapMarkerDef, EXPLOSIVE_DYNAMITE_ONLY, EXPLOSIVE_START_INVIS, EXPLOSIVE_TANK,
    ExplosiveDef, HURT_ONCE, MARKER_START_OFF, PushTriggerDef, RELAY_RANDOM, SPEAKER_LOOPED_OFF,
    SPEAKER_LOOPED_ON, STATIC_START_INVIS, StaticBrushDef, TRIGGER_ALLIED_ONLY, TRIGGER_AXIS_ONLY,
    TriggerVolumeDef, compute_jump_pad_velocity,
};
use super::{
    CS_OID_DATA, CS_OID_TRIGGERS, CS_SHADERS, ET_EXPLOSIVE, ET_MOVER, ET_OID_TRIGGER, FRAMETIME_MS,
    MAX_OID_TRIGGERS, MAX_SHADERS, SOLID_BMODEL, speaker_broadcast, stationary,
};
use crate::game_abi::GameEngineBridge;
use crate::interest::EntityTeam;
use crate::vehicles::aabb_overlaps;
use crate::vehicles::combat::{Blast, DamageCause};
use crate::vehicles::host::NativeVehicleGameHost;
use crate::vehicles::ordnance::means_of_death::{
    MOD_AIRSTRIKE, MOD_ARTY, MOD_BAZOOKA, MOD_DYNAMITE, MOD_EXPLOSIVE, MOD_MORTAR, MOD_MORTAR2,
    MOD_PANZERFAUST, MOD_SATCHEL,
};
use crate::vehicles::ordnance::{
    EV_GENERAL_SOUND, EV_MISSILE_MISS_LARGE, dir_to_byte, temp_event_state,
};

/// Maximum chained trigger activations per dispatch (prevents infinite relay cycles).
const MAX_TRIGGER_STEPS: usize = 64;
/// Maximum queued `target_delay` entries kept concurrently.
const MAX_PENDING_DELAYS: usize = 256;
/// Cooldown (ms) between consecutive `trigger_push` applications to the same player.
const PUSH_COOLDOWN_MS: i32 = 200;
/// `CS_OID_DATA` spawnflag bits matching `etgold-cgame::objectives::config_state`.
const OID_AXIS_OBJECTIVE: i32 = 1;
const OID_ALLIED_OBJECTIVE: i32 = 2;
const OID_IS_OBJECTIVE: i32 = 16;

/// Live runtime state of one `func_explosive`.
#[derive(Debug, Clone)]
pub(super) struct Explosive {
    pub entity_num: i32,
    pub def: ExplosiveDef,
    pub mins: Vec3,
    pub maxs: Vec3,
    pub health: i32,
    pub alive: bool,
    pub visible: bool,
    pub link_dirty: bool,
}

impl Explosive {
    pub(super) fn new(entity_num: i32, def: ExplosiveDef, raw_mins: Vec3, raw_maxs: Vec3) -> Self {
        let visible = def.spawnflags & EXPLOSIVE_START_INVIS == 0;
        let health = def.health;
        Self {
            entity_num,
            def,
            mins: raw_mins.min(raw_maxs),
            maxs: raw_mins.max(raw_maxs),
            health,
            alive: true,
            visible,
            link_dirty: visible,
        }
    }

    #[must_use]
    pub(super) fn world_center(&self) -> Vec3 {
        self.def.origin + (self.mins + self.maxs) * 0.5
    }

    #[must_use]
    pub(super) fn is_solid_and_drawn(&self) -> bool {
        self.alive && self.visible
    }

    #[must_use]
    pub(super) fn to_linked_entity(&self) -> LinkedEntity {
        LinkedEntity::with_world_bounds(
            self.entity_num,
            self.def.origin,
            Vec3::ZERO,
            self.mins,
            self.maxs,
            CONTENTS_SOLID,
            Some(self.def.model),
            ENTITYNUM_NONE,
        )
    }

    #[must_use]
    pub(super) fn to_entity_state(&self) -> EntityState {
        EntityState {
            number: self.entity_num,
            e_type: ET_EXPLOSIVE,
            solid: SOLID_BMODEL,
            modelindex: self.def.model as i32,
            origin: self.def.origin,
            pos: stationary(self.def.origin),
            apos: stationary(Vec3::ZERO),
            density: self.def.mass,
            ..Default::default()
        }
    }

    /// Whether `mod_id` is allowed to damage this `func_explosive`.
    #[must_use]
    pub(super) fn accepts_damage_mod(&self, mod_id: i32) -> bool {
        if self.def.health == 0 || self.def.spawnflags & EXPLOSIVE_DYNAMITE_ONLY != 0 {
            return matches!(mod_id, MOD_DYNAMITE | MOD_SATCHEL);
        }
        if self.def.spawnflags & EXPLOSIVE_TANK != 0 {
            return matches!(
                mod_id,
                MOD_DYNAMITE
                    | MOD_SATCHEL
                    | MOD_PANZERFAUST
                    | MOD_BAZOOKA
                    | MOD_ARTY
                    | MOD_AIRSTRIKE
                    | MOD_MORTAR
                    | MOD_MORTAR2
                    | MOD_EXPLOSIVE
            );
        }
        true
    }
}

/// Live runtime state of one `func_static` inline brush model.
#[derive(Debug, Clone)]
pub(super) struct StaticBrush {
    pub entity_num: i32,
    pub def: StaticBrushDef,
    pub mins: Vec3,
    pub maxs: Vec3,
    pub visible: bool,
    pub link_dirty: bool,
}

impl StaticBrush {
    pub(super) fn new(
        entity_num: i32,
        def: StaticBrushDef,
        raw_mins: Vec3,
        raw_maxs: Vec3,
    ) -> Self {
        let visible = def.spawnflags & STATIC_START_INVIS == 0;
        Self {
            entity_num,
            def,
            mins: raw_mins.min(raw_maxs),
            maxs: raw_mins.max(raw_maxs),
            visible,
            link_dirty: visible,
        }
    }

    #[must_use]
    pub(super) fn to_linked_entity(&self) -> LinkedEntity {
        LinkedEntity::with_world_bounds(
            self.entity_num,
            self.def.origin,
            Vec3::ZERO,
            self.mins,
            self.maxs,
            CONTENTS_SOLID,
            Some(self.def.model),
            ENTITYNUM_NONE,
        )
    }

    #[must_use]
    pub(super) fn to_entity_state(&self) -> EntityState {
        EntityState {
            number: self.entity_num,
            e_type: ET_MOVER,
            solid: SOLID_BMODEL,
            modelindex: self.def.model as i32,
            origin: self.def.origin,
            pos: stationary(self.def.origin),
            apos: stationary(Vec3::ZERO),
            ..Default::default()
        }
    }
}

/// Live runtime state of `trigger_multiple` or `trigger_once`.
#[derive(Debug, Clone)]
pub(super) struct TriggerVolume {
    pub def: TriggerVolumeDef,
    pub mins: Vec3,
    pub maxs: Vec3,
    pub next_fire_ms: i32,
    pub spent: bool,
}

/// Live runtime state of `trigger_push`.
#[derive(Debug, Clone)]
pub(super) struct PushTrigger {
    pub def: PushTriggerDef,
    pub mins: Vec3,
    pub maxs: Vec3,
    pub launch_velocity: Vec3,
    pub active: bool,
    pub last_push_ms: i32,
}

impl PushTrigger {
    pub(super) fn new(def: PushTriggerDef, raw_mins: Vec3, raw_maxs: Vec3) -> Self {
        let mins = raw_mins.min(raw_maxs);
        let maxs = raw_mins.max(raw_maxs);
        let center = (mins + maxs) * 0.5;
        let launch_velocity = match def.target_origin {
            Some(dest) => compute_jump_pad_velocity(center, dest, 800.0),
            None => def.fallback_velocity,
        };
        Self {
            def,
            mins,
            maxs,
            launch_velocity,
            active: true,
            last_push_ms: i32::MIN,
        }
    }
}

/// Scheduled `target_delay` activation waiting for `fire_at_ms`.
#[derive(Debug, Clone)]
pub(super) struct PendingDelay {
    pub target: String,
    pub activator: Option<i32>,
    pub fire_at_ms: i32,
}

/// Live runtime state of one `misc_commandmap_marker`.
#[derive(Debug, Clone)]
pub(super) struct CommandMapMarker {
    pub def: CommandMapMarkerDef,
    pub entity_num: i32,
    pub oid_slot: u16,
    pub active: bool,
    pub dirty: bool,
    pub custom_shader_axis: Option<i32>,
    pub custom_shader_allies: Option<i32>,
}

impl CommandMapMarker {
    pub(super) fn new(
        def: CommandMapMarkerDef,
        entity_num: i32,
        oid_slot: u16,
        custom_shader_axis: Option<i32>,
        custom_shader_allies: Option<i32>,
    ) -> Self {
        let active = def.spawnflags & MARKER_START_OFF == 0;
        Self {
            def,
            entity_num,
            oid_slot,
            active,
            dirty: true,
            custom_shader_axis,
            custom_shader_allies,
        }
    }

    #[must_use]
    pub(super) fn oid_configstrings(&self) -> (String, String) {
        if !self.active {
            return (String::new(), String::new());
        }
        let mut flags = OID_IS_OBJECTIVE;
        match self.def.team {
            EntityTeam::Axis => flags |= OID_AXIS_OBJECTIVE,
            EntityTeam::Allies => flags |= OID_ALLIED_OBJECTIVE,
            EntityTeam::Neutral => {}
        }
        let o = self.def.origin;
        let mut data = format!(
            "\\e\\{}\\s\\{flags}\\n\\{}\\x\\{}\\y\\{}\\z\\{}",
            self.entity_num, self.def.name, o.x as i32, o.y as i32, o.z as i32
        );
        if let Some(cix) = self.custom_shader_axis {
            data.push_str(&format!("\\cix\\{cix}"));
        }
        if let Some(cia) = self.custom_shader_allies {
            data.push_str(&format!("\\cia\\{cia}"));
        }
        (self.def.name.clone(), data)
    }

    #[must_use]
    pub(super) fn to_entity_state(&self) -> EntityState {
        EntityState {
            number: self.entity_num,
            e_type: ET_OID_TRIGGER,
            team_num: i32::from(self.oid_slot),
            origin: self.def.origin,
            pos: stationary(self.def.origin),
            ..Default::default()
        }
    }
}

/// Register a shader name in `CS_SHADERS`, returning its 1-based slot index.
pub(super) fn shader_index(engine: &mut dyn GameEngineBridge, path: &str) -> Option<i32> {
    for i in 1..MAX_SHADERS {
        let cs = engine.get_configstring(CS_SHADERS + i);
        let cs = cs.trim();
        if cs.is_empty() {
            engine.set_configstring(CS_SHADERS + i, path);
            return Some(i32::from(i));
        }
        if cs.eq_ignore_ascii_case(path) {
            return Some(i32::from(i));
        }
    }
    tracing::warn!(
        path,
        "CS_SHADERS full; commandmap marker icon not registered"
    );
    None
}

/// Find the first unused `CS_OID_DATA` slot starting at `start_slot`.
pub(super) fn alloc_oid_slot(engine: &dyn GameEngineBridge, start_slot: usize) -> Option<u16> {
    for idx in start_slot..MAX_OID_TRIGGERS {
        let Ok(slot) = u16::try_from(idx) else {
            break;
        };
        if engine
            .get_configstring(CS_OID_DATA + slot)
            .trim()
            .is_empty()
            && engine
                .get_configstring(CS_OID_TRIGGERS + slot)
                .trim()
                .is_empty()
        {
            return Some(slot);
        }
    }
    None
}

fn team_allowed_by_flags(spawnflags: i32, team: Option<EntityTeam>) -> bool {
    let axis_only = spawnflags & TRIGGER_AXIS_ONLY != 0;
    let allied_only = spawnflags & TRIGGER_ALLIED_ONLY != 0;
    if !axis_only && !allied_only {
        return true;
    }
    match team {
        Some(EntityTeam::Axis) => axis_only,
        Some(EntityTeam::Allies) => allied_only,
        _ => false,
    }
}

fn closest_point_on_aabb(point: Vec3, mins: Vec3, maxs: Vec3) -> Vec3 {
    Vec3::new(
        point.x.clamp(mins.x, maxs.x),
        point.y.clamp(mins.y, maxs.y),
        point.z.clamp(mins.z, maxs.z),
    )
}

impl NativeVehicleGameHost {
    /// Deterministic uniform `[0.0, 1.0)` sample from `self.rng_state` (xorshift32).
    fn next_world_ent_unit_f32(&mut self) -> f32 {
        let mut x = self.rng_state | 1;
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        self.rng_state = x | 1;
        ((x >> 8) as f32) / ((1u32 << 24) as f32)
    }

    fn random_wait_ms(&mut self, wait_s: f32, random_s: f32) -> i32 {
        let jitter = if random_s > 0.0 {
            (self.next_world_ent_unit_f32() * 2.0 - 1.0) * random_s
        } else {
            0.0
        };
        ((wait_s + jitter).max(0.0) * 1_000.0).round() as i32
    }

    /// Fire `target` through the world entity trigger graph (bounded at [`MAX_TRIGGER_STEPS`]
    /// to prevent infinite cycles).
    pub(super) fn fire_target(
        &mut self,
        initial_target: &str,
        activator: Option<i32>,
        now: i32,
        world: &dyn CollisionWorld,
    ) {
        let trimmed = initial_target.trim();
        if trimmed.is_empty() {
            return;
        }
        let mut queue: VecDeque<(String, Option<i32>)> = VecDeque::new();
        queue.push_back((trimmed.to_owned(), activator));
        let mut steps = 0usize;

        while let Some((target_name, act)) = queue.pop_front() {
            if steps >= MAX_TRIGGER_STEPS {
                tracing::warn!(target = %target_name, "trigger graph step limit reached");
                break;
            }
            steps += 1;

            let act_team = act.and_then(|cid| self.players.get(&cid).map(|p| p.team));

            // 1. Doors (`func_door`, `func_door_rotating`): bypass locks when fired via target.
            let door_indices: Vec<usize> = self
                .world_ents
                .doors
                .iter()
                .enumerate()
                .filter(|(_, d)| d.def.targetname.eq_ignore_ascii_case(&target_name))
                .map(|(i, _)| i)
                .collect();
            for idx in door_indices {
                self.trigger_door_group(idx, now, act);
            }

            // 2. Explosives (`func_explosive`): reveal if START_INVIS, else detonate.
            let exp_indices: Vec<usize> = self
                .world_ents
                .explosives
                .iter()
                .enumerate()
                .filter(|(_, e)| e.alive && e.def.targetname.eq_ignore_ascii_case(&target_name))
                .map(|(i, _)| i)
                .collect();
            for idx in exp_indices {
                if !self.world_ents.explosives[idx].visible {
                    self.world_ents.explosives[idx].visible = true;
                    self.world_ents.explosives[idx].link_dirty = true;
                } else if let Some(next_target) =
                    self.destroy_explosive(idx, act.unwrap_or(ENTITYNUM_WORLD), now, world)
                {
                    queue.push_back((next_target, act));
                }
            }

            // 3. Static brushes (`func_static`): toggle visibility / solidity.
            for sb in &mut self.world_ents.statics {
                if sb.def.targetname.eq_ignore_ascii_case(&target_name) {
                    sb.visible = !sb.visible;
                    sb.link_dirty = true;
                }
            }

            // 4. Speakers (`target_speaker`): toggle looped or emit one-shot sound.
            let mut speaker_oneshots: Vec<(Vec3, i32, bool)> = Vec::new();
            for s in &mut self.world_ents.speakers {
                if !s.def.targetname.eq_ignore_ascii_case(&target_name) {
                    continue;
                }
                if s.def.spawnflags & (SPEAKER_LOOPED_ON | SPEAKER_LOOPED_OFF) != 0 {
                    s.looping = !s.looping;
                } else if s.noise_index > 0 {
                    speaker_oneshots.push((
                        s.def.origin,
                        s.noise_index,
                        speaker_broadcast(s.def.spawnflags),
                    ));
                }
            }
            for (origin, noise, broadcast) in speaker_oneshots {
                let es = temp_event_state(0, origin, EV_GENERAL_SOUND, noise);
                if broadcast {
                    let _ = self.ordnance.spawn_broadcast_event(es, now);
                } else {
                    let _ = self.ordnance.spawn_temp_event(es, now);
                }
            }

            // 5. Hurt triggers (`trigger_hurt`): toggle active (unless ONCE already spent).
            for hurt in &mut self.world_ents.hurts {
                if hurt.def.targetname.eq_ignore_ascii_case(&target_name) {
                    if hurt.def.spawnflags & HURT_ONCE != 0 && !hurt.active && hurt.timestamp > 0 {
                        continue;
                    }
                    hurt.active = !hurt.active;
                }
            }

            // 6. Trigger volumes (`trigger_multiple` / `trigger_once`) targeted directly.
            let trig_targets: Vec<String> = {
                let mut fired = Vec::new();
                for trig in &mut self.world_ents.triggers {
                    if trig.spent
                        || !trig.def.targetname.eq_ignore_ascii_case(&target_name)
                        || !team_allowed_by_flags(trig.def.spawnflags, act_team)
                    {
                        continue;
                    }
                    if trig.def.once || trig.def.wait_s < 0.0 {
                        trig.spent = true;
                    }
                    if !trig.def.target.is_empty() {
                        fired.push(trig.def.target.clone());
                    }
                }
                fired
            };
            for t in trig_targets {
                queue.push_back((t, act));
            }

            // 7. Relays (`target_relay`).
            let matching_relays: Vec<(String, i32)> = self
                .world_ents
                .relays
                .iter()
                .filter(|r| {
                    r.targetname.eq_ignore_ascii_case(&target_name)
                        && team_allowed_by_flags(r.spawnflags, act_team)
                })
                .map(|r| (r.target.clone(), r.spawnflags))
                .collect();
            for (relay_target, sf) in matching_relays {
                if sf & RELAY_RANDOM != 0 {
                    // Pick one target deterministically if multiple comma/space targets exist,
                    // otherwise fire the relay target normally.
                    let candidates: Vec<&str> = relay_target
                        .split([',', ' '])
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .collect();
                    if !candidates.is_empty() {
                        let pick =
                            (self.next_world_ent_unit_f32() * candidates.len() as f32) as usize;
                        let chosen = candidates[pick.min(candidates.len() - 1)];
                        queue.push_back((chosen.to_owned(), act));
                    }
                } else {
                    queue.push_back((relay_target, act));
                }
            }

            // 8. Delays (`target_delay`): enqueue timed firing.
            let matching_delays: Vec<(String, f32, f32)> = self
                .world_ents
                .delays
                .iter()
                .filter(|d| d.targetname.eq_ignore_ascii_case(&target_name))
                .map(|d| (d.target.clone(), d.wait_s, d.random_s))
                .collect();
            for (delay_target, wait_s, random_s) in matching_delays {
                if self.world_ents.pending_delays.len() >= MAX_PENDING_DELAYS {
                    tracing::warn!("pending target_delay queue full; extra delay dropped");
                    break;
                }
                let delay_ms = self.random_wait_ms(wait_s, random_s);
                self.world_ents.pending_delays.push(PendingDelay {
                    target: delay_target,
                    activator: act,
                    fire_at_ms: now.saturating_add(delay_ms),
                });
            }

            // 9. Push triggers (`trigger_push`): toggle active when targeted.
            for pusher in &mut self.world_ents.pushers {
                if pusher.def.targetname.eq_ignore_ascii_case(&target_name) {
                    pusher.active = !pusher.active;
                }
            }

            // 10. Command-map markers (`misc_commandmap_marker`): toggle active & mark dirty.
            for marker in &mut self.world_ents.markers {
                if marker.def.targetname.eq_ignore_ascii_case(&target_name) {
                    marker.active = !marker.active;
                    marker.dirty = true;
                }
            }
        }
    }

    /// Apply hitscan / bullet / melee damage to a `func_explosive` if `entity_num` matches one.
    pub(in crate::vehicles) fn world_ents_bullet_hit(
        &mut self,
        entity_num: i32,
        attacker: i32,
        damage: i32,
        mod_id: i32,
        now: i32,
        world: &dyn CollisionWorld,
    ) {
        if damage <= 0 || self.world_ents.explosives.is_empty() {
            return;
        }
        let Some(idx) = self
            .world_ents
            .explosives
            .iter()
            .position(|e| e.entity_num == entity_num && e.is_solid_and_drawn())
        else {
            return;
        };
        self.damage_explosive(idx, attacker, damage, mod_id, now, world);
    }

    /// Apply explosion splash damage (`G_RadiusDamage`) to every `func_explosive` in reach.
    pub(in crate::vehicles) fn world_ents_radius_damage(
        &mut self,
        blast: &Blast,
        now: i32,
        world: &dyn CollisionWorld,
    ) {
        if self.world_ents.explosives.is_empty()
            || !blast.origin.is_finite()
            || blast.damage <= 0.0
            || !blast.radius.is_finite()
        {
            return;
        }
        let radius = blast.radius.max(1.0);
        let mut hits: Vec<(usize, i32)> = Vec::new();
        for (idx, exp) in self.world_ents.explosives.iter().enumerate() {
            if !exp.is_solid_and_drawn() || !exp.accepts_damage_mod(blast.cause.mod_id) {
                continue;
            }
            let abs_mins = exp.def.origin + exp.mins;
            let abs_maxs = exp.def.origin + exp.maxs;
            let closest = closest_point_on_aabb(blast.origin, abs_mins, abs_maxs);
            let dist = closest.distance(blast.origin);
            if !dist.is_finite() || dist >= radius {
                continue;
            }
            if dist > 4.0 {
                let toward = (blast.origin - closest).normalize_or_zero();
                let tr = world.trace_world_and_entities(
                    blast.origin,
                    closest + toward * 2.0,
                    Vec3::ZERO,
                    Vec3::ZERO,
                    exp.entity_num,
                    MASK_SOLID,
                    false,
                );
                if tr.start_solid || tr.fraction < 1.0 {
                    continue;
                }
            }
            let dmg = (blast.damage * (1.0 - dist / radius)).round() as i32;
            if dmg > 0 {
                hits.push((idx, dmg));
            }
        }
        for (idx, dmg) in hits {
            self.damage_explosive(idx, blast.attacker, dmg, blast.cause.mod_id, now, world);
        }
    }

    /// Deal `damage` (`mod_id`) to `explosives[idx]`, destroying and firing `target` at 0 HP.
    pub(super) fn damage_explosive(
        &mut self,
        idx: usize,
        attacker: i32,
        damage: i32,
        mod_id: i32,
        now: i32,
        world: &dyn CollisionWorld,
    ) {
        let Some(exp) = self.world_ents.explosives.get_mut(idx) else {
            return;
        };
        if !exp.is_solid_and_drawn() || !exp.accepts_damage_mod(mod_id) {
            return;
        }
        if exp.def.health == 0 {
            // Dynamite/satchel-only explosive breaks immediately on a qualifying blast.
            exp.health = 0;
        } else {
            exp.health = exp.health.saturating_sub(damage);
        }
        if exp.health <= 0
            && let Some(target) = self.destroy_explosive(idx, attacker, now, world)
        {
            self.fire_target(&target, Some(attacker), now, world);
        }
    }

    /// Break `explosives[idx]`: mark dead + dirty for unlink, emit explosion event + shake,
    /// apply optional splash damage, and return its `target` name (if non-empty).
    fn destroy_explosive(
        &mut self,
        idx: usize,
        attacker: i32,
        now: i32,
        world: &dyn CollisionWorld,
    ) -> Option<String> {
        let exp = self.world_ents.explosives.get_mut(idx)?;
        if !exp.alive {
            return None;
        }
        exp.alive = false;
        exp.visible = false;
        exp.link_dirty = true;
        let center = exp.world_center();
        let splash_dmg = exp.def.splash_dmg;
        let splash_radius = exp.def.splash_radius;
        let target = (!exp.def.target.is_empty()).then(|| exp.def.target.clone());

        let mut es = temp_event_state(0, center, EV_MISSILE_MISS_LARGE, dir_to_byte(Vec3::Z));
        es.client_num = attacker;
        let _ = self.ordnance.spawn_temp_event(es, now);
        self.explosion_shake(
            etgold_physics::weapon::WP_DYNAMITE,
            splash_dmg.max(100),
            center,
            now,
        );

        if splash_dmg > 0 {
            let attacker_team = self
                .players
                .get(&attacker)
                .map_or(EntityTeam::Neutral, |p| p.team);
            self.radius_damage(
                Blast {
                    origin: center,
                    attacker,
                    attacker_team,
                    damage: splash_dmg as f32,
                    radius: splash_radius,
                    cause: DamageCause::new(MOD_EXPLOSIVE, 0),
                    direct_vehicle: None,
                    tank_splash_scale: 1.0,
                    ignore: None,
                },
                now,
                world,
            );
        }
        target
    }

    /// Flush dirty collider link/unlink updates for explosives & statics and dirty OID
    /// configstrings for `misc_commandmap_marker`s.
    pub(super) fn sync_world_ent_links_and_markers(&mut self, engine: &mut dyn GameEngineBridge) {
        for exp in &mut self.world_ents.explosives {
            if !exp.link_dirty {
                continue;
            }
            exp.link_dirty = false;
            if exp.is_solid_and_drawn() {
                engine.link_entity(exp.to_linked_entity());
            } else {
                engine.unlink_entity(exp.entity_num);
            }
        }
        for sb in &mut self.world_ents.statics {
            if !sb.link_dirty {
                continue;
            }
            sb.link_dirty = false;
            if sb.visible {
                engine.link_entity(sb.to_linked_entity());
            } else {
                engine.unlink_entity(sb.entity_num);
            }
        }
        for marker in &mut self.world_ents.markers {
            if !marker.dirty {
                continue;
            }
            marker.dirty = false;
            let (trigger, data) = marker.oid_configstrings();
            engine.set_configstring(CS_OID_TRIGGERS + marker.oid_slot, &trigger);
            engine.set_configstring(CS_OID_DATA + marker.oid_slot, &data);
        }
    }

    /// Per-frame step for `trigger_multiple`, `trigger_once`, `trigger_push`, and due
    /// `target_delay` queue entries.
    pub(super) fn step_triggers_and_delays(&mut self, now: i32, world: &dyn CollisionWorld) {
        let mut clients: Vec<i32> = self.players.keys().copied().collect();
        clients.sort_unstable();

        // 1. Drain due `target_delay` entries.
        let mut due: Vec<(String, Option<i32>)> = Vec::new();
        let mut remaining: Vec<PendingDelay> = Vec::new();
        for entry in std::mem::take(&mut self.world_ents.pending_delays) {
            if entry.fire_at_ms <= now {
                due.push((entry.target, entry.activator));
            } else {
                remaining.push(entry);
            }
        }
        self.world_ents.pending_delays = remaining;
        for (target, act) in due {
            self.fire_target(&target, act, now, world);
        }

        // 2. Touch checks for `trigger_multiple` / `trigger_once`.
        let mut fired_volumes: Vec<(String, i32)> = Vec::new();
        for idx in 0..self.world_ents.triggers.len() {
            let (spent, next_fire_ms, mins, maxs, model, spawnflags) = {
                let t = &self.world_ents.triggers[idx];
                (
                    t.spent,
                    t.next_fire_ms,
                    t.mins,
                    t.maxs,
                    t.def.model,
                    t.def.spawnflags,
                )
            };
            if spent || next_fire_ms > now {
                continue;
            }
            let mut activator: Option<i32> = None;
            for &cid in &clients {
                let Some((origin, p_mins, p_maxs, team)) = self
                    .players
                    .get(&cid)
                    .filter(|p| {
                        !p.spectator
                            && p.health > 0
                            && p.seat.is_none()
                            && !p.pm_ps.pm_flags.contains(PmFlags::LIMBO)
                    })
                    .map(|p| {
                        let (lo, hi) = if p.pm_ps.maxs.cmpgt(p.pm_ps.mins).all() {
                            (p.pm_ps.mins, p.pm_ps.maxs)
                        } else {
                            (STAND_MINS, STAND_MAXS)
                        };
                        (p.wire_ps.origin, lo, hi, p.team)
                    })
                else {
                    continue;
                };
                if !team_allowed_by_flags(spawnflags, Some(team))
                    || !origin.is_finite()
                    || !aabb_overlaps(origin + p_mins, origin + p_maxs, mins, maxs)
                {
                    continue;
                }
                let tr = world.capsule_trace(origin, origin, p_mins, p_maxs, model, u32::MAX);
                if tr.start_solid || tr.all_solid {
                    activator = Some(cid);
                    break;
                }
            }
            if let Some(cid) = activator {
                let (wait_s, random_s, once, target) = {
                    let t = &self.world_ents.triggers[idx];
                    (
                        t.def.wait_s,
                        t.def.random_s,
                        t.def.once,
                        t.def.target.clone(),
                    )
                };
                let cooldown = self.random_wait_ms(wait_s, random_s).max(FRAMETIME_MS);
                if let Some(t) = self.world_ents.triggers.get_mut(idx) {
                    if once || wait_s < 0.0 {
                        t.spent = true;
                    } else {
                        t.next_fire_ms = now.saturating_add(cooldown);
                    }
                }
                if !target.is_empty() {
                    fired_volumes.push((target, cid));
                }
            }
        }
        for (target, cid) in fired_volumes {
            self.fire_target(&target, Some(cid), now, world);
        }

        // 3. Touch checks for `trigger_push`.
        for idx in 0..self.world_ents.pushers.len() {
            let (active, mins, maxs, model, spawnflags, vel, last_push_ms) = {
                let p = &self.world_ents.pushers[idx];
                (
                    p.active,
                    p.mins,
                    p.maxs,
                    p.def.model,
                    p.def.spawnflags,
                    p.launch_velocity,
                    p.last_push_ms,
                )
            };
            if !active || now.saturating_sub(last_push_ms) < PUSH_COOLDOWN_MS {
                continue;
            }
            let mut pushed_any = false;
            for &cid in &clients {
                let Some((origin, p_mins, p_maxs, team)) = self
                    .players
                    .get(&cid)
                    .filter(|p| {
                        !p.spectator
                            && p.health > 0
                            && p.seat.is_none()
                            && !p.pm_ps.pm_flags.contains(PmFlags::LIMBO)
                    })
                    .map(|p| {
                        let (lo, hi) = if p.pm_ps.maxs.cmpgt(p.pm_ps.mins).all() {
                            (p.pm_ps.mins, p.pm_ps.maxs)
                        } else {
                            (STAND_MINS, STAND_MAXS)
                        };
                        (p.wire_ps.origin, lo, hi, p.team)
                    })
                else {
                    continue;
                };
                if !team_allowed_by_flags(spawnflags, Some(team))
                    || !origin.is_finite()
                    || !aabb_overlaps(origin + p_mins, origin + p_maxs, mins, maxs)
                {
                    continue;
                }
                let tr = world.capsule_trace(origin, origin, p_mins, p_maxs, model, u32::MAX);
                if !(tr.start_solid || tr.all_solid) {
                    continue;
                }
                if let Some(player) = self.players.get_mut(&cid) {
                    player.pm_ps.velocity = vel;
                    player.pm_ps.ground_entity_num = ENTITYNUM_NONE;
                    player.wire_ps.velocity = vel;
                    player.wire_ps.ground_entity_num = ENTITYNUM_NONE;
                    pushed_any = true;
                }
            }
            if pushed_any && let Some(p) = self.world_ents.pushers.get_mut(idx) {
                p.last_push_ms = now;
            }
        }
    }
}
