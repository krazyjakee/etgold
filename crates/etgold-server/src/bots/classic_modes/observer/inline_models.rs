use std::collections::{HashMap, HashSet};

use etgold_bsp::{BspEntity, EgwNavMesh};
use glam::Vec3;

use super::{
    BspInlineEntityKind, BspInlineModelEntry, CachedClassicGatePolys, ClassicWorldObserver,
    EF_DEAD, ObservedSharedEntity, TrackedBrushEntity,
};
use crate::bots::path::{BotTeam, DynamicGateKind, DynamicNavState};

const GATE_POLY_QUERY_PAD: Vec3 = Vec3::new(16.0, 16.0, 32.0);

impl ClassicWorldObserver {
    /// Correlate live [`ObservedSharedEntity`] records against the BSP `*N` index and update
    /// [`DynamicNavState`] gates for bridges, barriers, destructible walls, and team doors.
    pub fn correlate_inline_models(
        &mut self,
        level_time_ms: i32,
        shared: &[ObservedSharedEntity],
        navmesh: Option<&EgwNavMesh>,
        dynamic_nav: &mut DynamicNavState,
    ) {
        let mut seen_models: HashSet<i32> = HashSet::with_capacity(self.inline_models.len());

        for obs in shared {
            let model_idx = obs.entity.modelindex;
            if model_idx <= 0 || (!obs.bmodel && !self.inline_models.contains_key(&model_idx)) {
                continue;
            }
            let Some(entry) = self.inline_models.get(&model_idx) else {
                continue;
            };
            seen_models.insert(model_idx);
            let solid_now = obs.is_solid_brush();
            let center = obs.world_center();
            let moved_open = entry.kind == BspInlineEntityKind::Door
                && (!solid_now
                    || obs.current_origin.distance(entry.initial_origin) > 16.0
                    || obs.current_angles.length_squared() > 25.0);
            let damaged_now = (obs.entity.e_flags & EF_DEAD) != 0 || obs.entity.frame == 2;

            if let Some(tracked) = self.tracked_brushes.get_mut(&model_idx) {
                tracked.entity_num = Some(obs.entity.number);
                tracked.linked = obs.linked;
                tracked.solid = solid_now;
                tracked.contents = obs.contents;
                tracked.sv_flags = obs.sv_flags;
                tracked.origin = center;
                if obs.absmin.x < obs.absmax.x
                    && obs.absmin.y < obs.absmax.y
                    && obs.absmin.z < obs.absmax.z
                {
                    tracked.absmin = obs.absmin;
                    tracked.absmax = obs.absmax;
                }
                tracked.damaged = damaged_now;
                tracked.open = moved_open;
                tracked.ever_seen = true;
                tracked.last_seen_ms = level_time_ms;
            }
        }

        // Handle previously-seen explosives / breakables / constructibles that qagame unlinked or
        // freed from the snapshot entity list after destruction.
        for (&model_idx, entry) in &self.inline_models {
            if seen_models.contains(&model_idx) {
                continue;
            }
            if let Some(tracked) = self.tracked_brushes.get_mut(&model_idx)
                && tracked.ever_seen
                && matches!(
                    entry.kind,
                    BspInlineEntityKind::Explosive
                        | BspInlineEntityKind::Breakable
                        | BspInlineEntityKind::Constructible
                )
            {
                tracked.linked = false;
                tracked.solid = false;
                tracked.contents = 0;
            }
        }

        let Some(nav) = navmesh else {
            return;
        };
        let nav_ptr = std::ptr::from_ref(nav) as usize;
        let tile_count = nav.tiles.len();
        let cache_stale = self
            .gate_poly_cache
            .as_ref()
            .is_none_or(|c| c.nav_ptr != nav_ptr || c.tile_count != tile_count);
        if cache_stale {
            self.gate_poly_cache = Some(CachedClassicGatePolys {
                nav_ptr,
                tile_count,
                polys_by_model: HashMap::new(),
                empty_bounds_by_model: HashMap::new(),
            });
        }

        let Some(cache) = self.gate_poly_cache.as_mut() else {
            return;
        };

        for (&model_idx, entry) in &self.inline_models {
            let Some(tracked) = self.tracked_brushes.get(&model_idx) else {
                continue;
            };
            let Some(gate) = compute_dynamic_gate(entry, tracked) else {
                continue;
            };
            let has_valid_bounds = tracked.absmin.x < tracked.absmax.x
                && tracked.absmin.y < tracked.absmax.y
                && tracked.absmin.z < tracked.absmax.z;
            let bounds = (tracked.absmin, tracked.absmax);
            let needs_query = has_valid_bounds
                && match cache.polys_by_model.get(&model_idx) {
                    None => true,
                    Some(polys) if polys.is_empty() => {
                        cache.empty_bounds_by_model.get(&model_idx) != Some(&bounds)
                    }
                    Some(_) => false,
                };
            if needs_query {
                let qmins = tracked.absmin.min(tracked.absmax) - GATE_POLY_QUERY_PAD;
                let qmaxs = tracked.absmin.max(tracked.absmax) + GATE_POLY_QUERY_PAD;
                let polys = nav.query_polys_in_aabb(qmins, qmaxs);
                if polys.is_empty() {
                    cache.empty_bounds_by_model.insert(model_idx, bounds);
                } else {
                    cache.empty_bounds_by_model.remove(&model_idx);
                }
                cache.polys_by_model.insert(model_idx, polys);
            }
            if let Some(polys) = cache.polys_by_model.get(&model_idx) {
                for &poly_ref in polys {
                    dynamic_nav.set_poly_gate(poly_ref, gate);
                }
            }
        }
    }
}

pub(super) fn classify_bsp_classname(classname: &str) -> BspInlineEntityKind {
    match classname {
        "func_door" | "func_door_rotating" => BspInlineEntityKind::Door,
        "func_constructible" => BspInlineEntityKind::Constructible,
        "func_explosive" => BspInlineEntityKind::Explosive,
        "func_breakable" | "func_glass" => BspInlineEntityKind::Breakable,
        "func_button" => BspInlineEntityKind::Switch,
        "trigger_heal" | "misc_cabinet_health" => BspInlineEntityKind::HealthCabinet,
        "trigger_ammo" | "misc_cabinet_supply" => BspInlineEntityKind::AmmoCabinet,
        "script_mover" | "func_train" | "func_plat" => BspInlineEntityKind::ScriptMover,
        "team_WOLF_checkpoint" => BspInlineEntityKind::Checkpoint,
        _ => BspInlineEntityKind::Other,
    }
}

pub(super) fn infer_inline_entity_team(
    ent: &BspEntity,
    kind: BspInlineEntityKind,
    spawnflags: u32,
    lower_name: &str,
) -> Option<BotTeam> {
    if let Some(team_val) = ent.get("allowteams").or_else(|| ent.get("team")) {
        let low = team_val.trim().to_ascii_lowercase();
        if low == "axis" || low == "1" || low == "r" {
            return Some(BotTeam::Axis);
        }
        if low == "allies" || low == "allied" || low == "2" || low == "b" {
            return Some(BotTeam::Allies);
        }
    }
    if kind == BspInlineEntityKind::Constructible {
        if (spawnflags & 4) != 0 {
            return Some(BotTeam::Axis);
        }
        if (spawnflags & 8) != 0 {
            return Some(BotTeam::Allies);
        }
    }
    if kind == BspInlineEntityKind::Door {
        if lower_name.contains("axis") {
            return Some(BotTeam::Axis);
        }
        if lower_name.contains("allied") || lower_name.contains("allies") {
            return Some(BotTeam::Allies);
        }
    }
    None
}

fn compute_dynamic_gate(
    entry: &BspInlineModelEntry,
    tracked: &TrackedBrushEntity,
) -> Option<DynamicGateKind> {
    match entry.kind {
        BspInlineEntityKind::Constructible => {
            if entry.is_bridge_or_ramp {
                Some(DynamicGateKind::ConstructibleBridge {
                    built: tracked.solid,
                })
            } else if entry.is_barrier_or_wall {
                Some(DynamicGateKind::ExplosiveBarricade {
                    destroyed: !tracked.solid,
                })
            } else {
                None
            }
        }
        BspInlineEntityKind::Explosive | BspInlineEntityKind::Breakable => {
            Some(DynamicGateKind::ExplosiveBarricade {
                destroyed: !tracked.solid || tracked.damaged,
            })
        }
        BspInlineEntityKind::Door => {
            if let Some(owner) = entry.team_owner {
                if tracked.open {
                    Some(DynamicGateKind::Locked { open: true })
                } else {
                    Some(DynamicGateKind::TeamDoor {
                        owner,
                        allow_disguised_covert: true,
                    })
                }
            } else if (entry.spawnflags & 16) != 0 {
                // `TOGGLE` / script-locked door.
                Some(DynamicGateKind::Locked { open: tracked.open })
            } else {
                None
            }
        }
        _ => None,
    }
}
