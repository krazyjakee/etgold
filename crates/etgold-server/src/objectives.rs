//! Native-mode map objectives (`egw_objective`) and supply cabinets
//! (`misc_cabinet_health` / `misc_cabinet_supply`).
//!
//! Pure, Bevy-free state machine shared by [`crate::vehicles::NativeVehicleGameHost`]:
//!
//! - **`egw_objective`**: a generic constructible / destructible map objective. Engineers of the
//!   building team construct or rebuild it with pliers (`build_time_ms` for one engineer, more
//!   engineers are faster); the other team destroys it with dynamite (or satchels when
//!   `satchel "1"`). Each state draws its own model (`model_built` / `model_unbuilt` /
//!   `model_destroyed`, `.glb` or `.md3`). `solid_boxes` collide while it stands; the optional
//!   `solid_boxes_unbuilt` / `solid_boxes_destroyed` give the unbuilt construction site (marker
//!   crates, sandbags, plank stacks: solid in stock ET) and the wreck their own collision. The
//!   under-construction blueprint stays non-solid, as in `CG_Constructible` / `G_Constructible`.
//!   Effects: `radar_intel`, `command_post`, `vehicle_depot` and `bridge`.
//! - **`misc_cabinet_health` / `misc_cabinet_supply`**: health / ammo supply stands
//!   (`SP_misc_cabinet_*` + `trigger_heal` / `trigger_ammo`). Each is networked as an
//!   `ET_CABINET_H` / `ET_CABINET_A` entity whose `onFireStart` / `onFireEnd` carry the remaining
//!   / full pool, so clients draw the stock stand with as many packs as the charge allows
//!   (`CG_Cabinet`). `healrate` / `ammorate` (default 20 HP / 1 clip per second) and the optional
//!   `healtotal` / `ammototal` pool (unlimited by default, regenerating one point every 10 s /
//!   60 s) follow stock. `static_stand "1"` means the stand model is baked into the static world
//!   (with its own collision): only the packs are networked and the cabinet is not solid.
//!
//! Region ownership comes from the territory configstrings (`CS_TERRITORY_REGIONS_BASE..`,
//! `CS_TERRITORY_LINKS_BASE..`), so the host needs no extra channel to the territory engine.
//!
//! Everything is parsed from untrusted map data: bad values fall back to defaults with a warning,
//! and counts / sizes are capped.

mod carryables;

use std::collections::HashMap;

use etgold_net::EntityState;
use glam::{Vec2, Vec3};

pub use carryables::{
    Carryable, CarryableDef, CarryableState, CarryableTouchResult, DEFAULT_CARRYABLE_RADIUS,
    DEFAULT_CARRYABLE_RETURN_MS, DEFAULT_DROPOFF_RADIUS, DROP_REPICKUP_COOLDOWN_MS, DeliveryResult,
    DropoffZone, DropoffZoneDef, ET_ITEM, ITEM_BLUE_FLAG, ITEM_RED_FLAG, MAX_CARRYABLES,
    MAX_DROPOFF_ZONES, MAX_EVENT_TARGETS, MAX_REQUIREMENTS, PW_BLUEFLAG, PW_REDFLAG,
    parse_objective_id_list,
};
use carryables::{
    parse_carryable, parse_dropoff_zone, parse_target_list, sanitize_announce, sanitize_vo_key,
};

use crate::interest::EntityTeam;
use crate::territory::{
    CS_TERRITORY_LINKS_BASE, CS_TERRITORY_REGIONS_BASE, MAX_TERRITORY_LINK_SLOTS,
    MAX_TERRITORY_REGION_SLOTS, REGION_FLAG_CUT_OFF, decode_wire_regions,
};
use crate::world::tokenize_entity_string;

/// First entity slot used by objective render / collider entities: right after the `0..128`
/// client slots and below the `misc_mg42` slots at `416..512`. (`128..` inline brush models are
/// only linked by the classic `BuiltinClassicGameHost`, never by the Native vehicle host that
/// runs objectives.) Each objective takes two render entities plus one collider per solid box of
/// its largest state (the states share collider slots), so a map like Iron Valley with six
/// 12-box command posts needs well over 80 slots. Each cabinet then takes one `ET_CABINET_*`.
pub const OBJECTIVE_ENTITY_BASE: i32 = 128;
/// One past the last objective entity slot (`MG42_ENTITY_BASE`).
pub const OBJECTIVE_ENTITY_END: i32 = 416;

/// Most `egw_objective` entities parsed from one map.
pub const MAX_OBJECTIVES: usize = 64;
/// Most `solid_boxes` per objective.
pub const MAX_SOLID_BOXES: usize = 16;
/// Most cabinets parsed from one map.
pub const MAX_CABINETS: usize = 128;

/// Default interaction radius (Quake units).
pub const DEFAULT_OBJECTIVE_RADIUS: f32 = 160.0;
/// Default single-engineer build time.
pub const DEFAULT_BUILD_TIME_MS: i32 = 15_000;
/// Default cabinet radius.
pub const DEFAULT_CABINET_RADIUS: f32 = 96.0;
/// `onFireStart` / `onFireEnd` (and pool) value of an unlimited cabinet (`trigger_heal` /
/// `trigger_ammo` `health = -9999`).
pub const CABINET_INFINITE_STOCK: i32 = -9999;
/// g_trigger.c:SP_trigger_heal `healrate` default: health given per second.
pub const DEFAULT_HEAL_RATE: i32 = 20;
/// g_trigger.c:SP_trigger_ammo `ammorate` default: magic-ammo clips given per second.
pub const DEFAULT_AMMO_RATE: i32 = 1;
/// g_trigger.c `HEALTH_REGENTIME`: a finite health pool regains one point this often.
pub const HEALTH_REGEN_MS: i32 = 10_000;
/// g_trigger.c `AMMO_REGENTIME`: a finite ammo pool regains one clip this often.
pub const AMMO_REGEN_MS: i32 = 60_000;
/// Largest accepted `healrate` / `ammorate`.
const MAX_CABINET_RATE: i32 = 1_000;
/// Largest accepted `healtotal` / `ammototal`.
const MAX_CABINET_TOTAL: i32 = 1_000_000;
/// `SP_misc_cabinet_health` / `SP_misc_cabinet_supply` solid box.
pub const CABINET_MINS: Vec3 = Vec3::new(-20.0, -20.0, 0.0);
/// See [`CABINET_MINS`].
pub const CABINET_MAXS: Vec3 = Vec3::new(20.0, 20.0, 60.0);
/// Native-only `entityState_t.density` marker on an `ET_CABINET_H` / `ET_CABINET_A` entity: the
/// stand model is part of the static `.egw` world, so the client draws only the supply packs on
/// the stand's tags (mirrored by the client's `NATIVE_CABINET_STATIC_STAND_DENSITY`).
pub const NATIVE_CABINET_STATIC_STAND_DENSITY: i32 = 0x2B6;
/// `constructible_chargebarreq` default (g_mover.c:SP_func_constructible): one full engineer
/// charge bar per complete build.
pub const DEFAULT_CHARGE_BAR_REQ: f32 = 1.0;
/// g_mover.c `CONSTRUCT_PREDECAY_TIME`: a partly built objective nobody worked on for this long
/// decays to nothing (`func_constructible_underconstructionthink`).
pub const CONSTRUCT_PREDECAY_TIME_MS: i32 = 30_000;

/// `entityState_t.density` marker on `ET_GENERAL` + `EF_FAKEBMODEL` collider entities: the box
/// `origin2..angles2` is rotated by the entity yaw (oriented box), for client prediction.
pub const ORIENTED_FAKEBMODEL_DENSITY: i32 = etgold_net::NATIVE_ORIENTED_BOX_DENSITY;

/// `entityType_t::ET_GENERAL`.
const ET_GENERAL: i32 = 0;
/// `EF_FAKEBMODEL`.
const EF_FAKEBMODEL: i32 = 0x0001_0000;
/// `STATE_UNDERCONSTRUCTION` (networked in `powerups`): blueprint construction shader.
const STATE_UNDERCONSTRUCTION: i32 = 2;
/// `entityType_t::ET_CABINET_H`: health supply stand.
const ET_CABINET_H: i32 = 51;
/// `entityType_t::ET_CABINET_A`: ammo supply stand.
const ET_CABINET_A: i32 = 52;

/// Construction / destruction rule of an objective.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ObjectiveKind {
    /// Starts intact; destroyed with explosives.
    Destructible,
    /// Starts unbuilt; built by engineers.
    Constructible,
}

/// Which team builds / repairs the objective.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ObjectiveTeamRule {
    /// A fixed team.
    Fixed(EntityTeam),
    /// The current owner of `region_id` (neutral region = nobody).
    RegionOwner,
}

/// Gameplay effect of an operational objective.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ObjectiveEffect {
    /// No extra rule.
    None,
    /// Reveals enemy players in regions adjacent to the owner's regions on the command map.
    RadarIntel,
    /// `vehicle_spawn` pads with a matching `objective_id` only (re)spawn while operational.
    VehicleDepot,
    /// Forward spawns in `region_id` are usable only while built for the region owner.
    CommandPost,
    /// A bridge (the solid boxes do the work); announced loudly.
    Bridge,
}

/// Live state of an objective.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ObjectiveState {
    /// Intact / constructed.
    Built,
    /// Never built, or a destroyed constructible.
    Unbuilt,
    /// A destroyed destructible.
    Destroyed,
}

/// Static `egw_objective` definition.
#[derive(Debug, Clone, PartialEq)]
pub struct ObjectiveDef {
    /// Unique `objective_id`.
    pub id: String,
    /// Display name (`objective_name`, else the id).
    pub name: String,
    /// World origin (Z-up).
    pub origin: Vec3,
    /// Yaw in degrees.
    pub yaw_deg: f32,
    /// Construction rule.
    pub kind: ObjectiveKind,
    /// Building team.
    pub team: ObjectiveTeamRule,
    /// Destroyed destructibles can be rebuilt; built constructibles can be destroyed.
    pub rebuildable: bool,
    /// Satchels destroy it as well as dynamite.
    pub satchel: bool,
    /// Owning territory region.
    pub region_id: Option<String>,
    /// Interaction radius.
    pub radius: f32,
    /// Single-engineer build time.
    pub build_time_ms: i32,
    /// `chargebarreq`: engineer charge bars one complete build costs (`ReadyToConstruct`).
    pub charge_bar_req: f32,
    /// Model drawn while built / intact.
    pub model_built: String,
    /// Model drawn while unbuilt.
    pub model_unbuilt: String,
    /// Model drawn while destroyed (destructible).
    pub model_destroyed: String,
    /// Local-space solid boxes `(mins, maxs)` of the built / intact state, rotated by `yaw_deg`.
    pub solid_boxes: Vec<(Vec3, Vec3)>,
    /// Local-space solid boxes of the unbuilt state (`model_unbuilt`: the construction site).
    pub solid_boxes_unbuilt: Vec<(Vec3, Vec3)>,
    /// Local-space solid boxes of the destroyed state (`model_destroyed`: the wreck).
    pub solid_boxes_destroyed: Vec<(Vec3, Vec3)>,
    /// Gameplay effect.
    pub effect: ObjectiveEffect,
    /// `objective_id`s that must be complete before this objective can be built or destroyed.
    pub requires_objectives: Vec<String>,
    /// Named world entities fired when this objective is built or repaired.
    pub on_built_target: Vec<String>,
    /// Named world entities fired when this objective is destroyed.
    pub on_destroyed_target: Vec<String>,
    /// Optional custom announcement broadcast on build/repair.
    pub announce_built: Option<String>,
    /// Optional custom announcement broadcast on destruction.
    pub announce_destroyed: Option<String>,
    /// Optional custom team notice when engineers start building.
    pub announce_construction_started: Option<String>,
    /// Optional Axis VO script or sound path on build.
    pub vo_built_axis: Option<String>,
    /// Optional Allies VO script or sound path on build.
    pub vo_built_allies: Option<String>,
    /// Optional Axis VO script or sound path on destruction.
    pub vo_destroyed_axis: Option<String>,
    /// Optional Allies VO script or sound path on destruction.
    pub vo_destroyed_allies: Option<String>,
}

impl ObjectiveDef {
    /// Local-space solid boxes of the model drawn in `state` (the blueprint is never solid).
    #[must_use]
    pub fn boxes_for(&self, state: ObjectiveState) -> &[(Vec3, Vec3)] {
        match state {
            ObjectiveState::Built => &self.solid_boxes,
            ObjectiveState::Unbuilt => &self.solid_boxes_unbuilt,
            ObjectiveState::Destroyed => &self.solid_boxes_destroyed,
        }
    }

    /// Rotate a local offset by the objective yaw.
    #[must_use]
    pub fn local_to_world(&self, local: Vec3) -> Vec3 {
        let (s, c) = self.yaw_deg.to_radians().sin_cos();
        self.origin
            + Vec3::new(
                local.x * c - local.y * s,
                local.x * s + local.y * c,
                local.z,
            )
    }

    /// Distance from `pos` to the objective: the origin or the closest point of any solid box.
    #[must_use]
    pub fn distance_to(&self, pos: Vec3) -> f32 {
        let mut best = pos.distance(self.origin);
        let (s, c) = self.yaw_deg.to_radians().sin_cos();
        let rel = pos - self.origin;
        // World -> local: rotate by -yaw.
        let local = Vec3::new(rel.x * c + rel.y * s, -rel.x * s + rel.y * c, rel.z);
        for &(mins, maxs) in &self.solid_boxes {
            let closest = local.clamp(mins, maxs);
            best = best.min(closest.distance(local));
        }
        best
    }

    /// `true` when `pos` is within the interaction radius.
    #[must_use]
    pub fn in_reach(&self, pos: Vec3) -> bool {
        pos.is_finite() && self.distance_to(pos) <= self.radius
    }

    /// Conservative world-space AABB of the local box `(mins, maxs)`.
    #[must_use]
    pub fn box_world_aabb(&self, (mins, maxs): (Vec3, Vec3)) -> (Vec3, Vec3) {
        let mut lo = Vec3::splat(f32::INFINITY);
        let mut hi = Vec3::splat(f32::NEG_INFINITY);
        for corner in 0..8 {
            let p = Vec3::new(
                if corner & 1 == 0 { mins.x } else { maxs.x },
                if corner & 2 == 0 { mins.y } else { maxs.y },
                if corner & 4 == 0 { mins.z } else { maxs.z },
            );
            let w = self.local_to_world(p);
            lo = lo.min(w);
            hi = hi.max(w);
        }
        (lo, hi)
    }

    /// `true` when a world-space AABB overlaps any (oriented) solid box.
    #[must_use]
    pub fn overlaps_aabb(&self, mins: Vec3, maxs: Vec3) -> bool {
        // Separating-axis test in 2D (yaw only) plus Z overlap.
        let (s, c) = self.yaw_deg.to_radians().sin_cos();
        let center = (mins + maxs) * 0.5;
        let half = (maxs - mins) * 0.5;
        for &(bmins, bmaxs) in &self.solid_boxes {
            let bcenter_local = (bmins + bmaxs) * 0.5;
            let bhalf = (bmaxs - bmins) * 0.5;
            let bcenter = self.local_to_world(bcenter_local);
            if (bcenter.z - center.z).abs() > bhalf.z + half.z {
                continue;
            }
            let d = Vec2::new(bcenter.x - center.x, bcenter.y - center.y);
            let ax = Vec2::new(c, s);
            let ay = Vec2::new(-s, c);
            let axes = [Vec2::X, Vec2::Y, ax, ay];
            let separated = axes.iter().any(|&axis| {
                let ra = half.x * axis.x.abs() + half.y * axis.y.abs();
                let rb = bhalf.x * ax.dot(axis).abs() + bhalf.y * ay.dot(axis).abs();
                d.dot(axis).abs() > ra + rb
            });
            if !separated {
                return true;
            }
        }
        false
    }
}

/// Runtime state of one objective.
#[derive(Debug, Clone, PartialEq)]
pub struct Objective {
    /// Static definition.
    pub def: ObjectiveDef,
    /// Current state.
    pub state: ObjectiveState,
    /// Build progress `0.0..=1.0` towards [`ObjectiveState::Built`].
    pub progress: f32,
    /// Team the objective was last built for (`Neutral` for the initial intact state of a
    /// region-owned destructible).
    pub built_for: EntityTeam,
    /// Entity number of the base model (unbuilt / destroyed state).
    pub base_entity: Option<i32>,
    /// Entity number of the built model (blueprint while under construction).
    pub built_entity: Option<i32>,
    /// Entity numbers of the solid box colliders, shared by every state: box `i` of
    /// [`ObjectiveDef::boxes_for`] the current state uses slot `i`.
    pub collider_entities: Vec<i32>,
    /// Model slots of `[built, unbuilt, destroyed]`: `1 +` index into the distinct model list
    /// (`0` = none), mapped to `CS_MODELS` indices by [`MapObjectives::set_model_cs_indices`].
    pub model_indices: [i32; 3],
    /// Last time an engineer worked on it.
    pub last_work_ms: i32,
    /// Last "engineers are building" broadcast.
    pub last_build_notice_ms: i32,
}

impl Objective {
    /// `true` while built / intact.
    #[must_use]
    pub const fn is_built(&self) -> bool {
        matches!(self.state, ObjectiveState::Built)
    }

    /// Local-space solid boxes of the current state.
    #[must_use]
    pub fn active_boxes(&self) -> &[(Vec3, Vec3)] {
        self.def.boxes_for(self.state)
    }

    /// `true` while partially constructed.
    #[must_use]
    pub fn under_construction(&self) -> bool {
        !self.is_built() && self.progress > 0.0
    }
}

/// `misc_cabinet_health` / `misc_cabinet_supply`.
#[derive(Debug, Clone, PartialEq)]
pub struct Cabinet {
    /// `true` = health, `false` = ammo.
    pub health: bool,
    /// World origin.
    pub origin: Vec3,
    /// Use radius.
    pub radius: f32,
    /// Team rule (`None` = any team).
    pub team: Option<ObjectiveTeamRule>,
    /// Region (needed for `owner`).
    pub region_id: Option<String>,
    /// Stand yaw (`angle`), degrees.
    pub yaw_deg: f32,
    /// `static_stand "1"`: the stand model is baked into the static world, so only the packs are
    /// networked and the cabinet entity is not solid.
    pub static_stand: bool,
    /// `healrate` (health) / `ammorate` (magic-ammo clips) handed out per second.
    pub rate: i32,
    /// `healtotal` / `ammototal`: full pool, [`CABINET_INFINITE_STOCK`] when unlimited.
    pub total: i32,
    /// Remaining pool (`trigger_heal` / `trigger_ammo` `health`), [`CABINET_INFINITE_STOCK`]
    /// when unlimited.
    pub stock: i32,
    /// Next pool regeneration (`trigger_heal_think` / `trigger_ammo_think`).
    pub next_regen_ms: i32,
    /// Networked `ET_CABINET_H` / `ET_CABINET_A` entity number (`None` = out of slots).
    pub entity: Option<i32>,
}

impl Cabinet {
    /// `true` when the pool is unlimited.
    #[must_use]
    pub const fn infinite(&self) -> bool {
        self.stock == CABINET_INFINITE_STOCK
    }

    /// Pool left to hand out (`i32::MAX` when unlimited).
    #[must_use]
    pub fn available(&self) -> i32 {
        if self.infinite() {
            i32::MAX
        } else {
            self.stock.max(0)
        }
    }
}

/// One territory region as decoded from the configstrings.
#[derive(Debug, Clone, PartialEq)]
pub struct RegionInfo {
    /// Region id.
    pub id: String,
    /// Display name.
    pub name: String,
    /// Owner.
    pub owner: EntityTeam,
    /// Cut off from HQ.
    pub cut_off: bool,
    /// Disabled this round (`min_players`).
    pub inactive: bool,
    /// XY centre.
    pub center: Vec2,
    /// XY half extents.
    pub half: Vec2,
}

impl RegionInfo {
    /// `true` when `pos` lies inside the region footprint.
    #[must_use]
    pub fn contains(&self, pos: Vec3) -> bool {
        (pos.x - self.center.x).abs() <= self.half.x && (pos.y - self.center.y).abs() <= self.half.y
    }
}

/// Territory regions decoded from `CS_TERRITORY_*` configstrings, keyed by wire index.
#[derive(Debug, Clone, Default)]
pub struct RegionView {
    regions: Vec<Option<RegionInfo>>,
    links: Vec<(usize, usize)>,
    raw: Vec<String>,
}

impl RegionView {
    /// Re-read the territory configstrings; returns `true` when anything changed.
    pub fn refresh(&mut self, mut get_cs: impl FnMut(u16) -> String) -> bool {
        let slots = MAX_TERRITORY_REGION_SLOTS + MAX_TERRITORY_LINK_SLOTS;
        let mut raw = Vec::with_capacity(slots);
        for i in 0..MAX_TERRITORY_REGION_SLOTS {
            raw.push(get_cs(CS_TERRITORY_REGIONS_BASE + i as u16));
        }
        for i in 0..MAX_TERRITORY_LINK_SLOTS {
            raw.push(get_cs(CS_TERRITORY_LINKS_BASE + i as u16));
        }
        if raw == self.raw {
            return false;
        }
        self.regions.clear();
        self.links.clear();
        // Ids, owners and active flags come from the shared territory decoder; this view only
        // adds what `radar_intel` needs on top: the wire index, the XY footprint and the links.
        let mut wire = Vec::new();
        decode_wire_regions(
            // `raw` starts with the region slots, in configstring order.
            |i| {
                raw.get(usize::from(i.wrapping_sub(CS_TERRITORY_REGIONS_BASE)))
                    .filter(|_| i >= CS_TERRITORY_REGIONS_BASE)
                    .cloned()
                    .unwrap_or_default()
            },
            &mut wire,
        );
        for chunk in &raw[..MAX_TERRITORY_REGION_SLOTS] {
            for record in chunk.split('|').filter(|r| !r.trim().is_empty()) {
                let f: Vec<&str> = record.split(',').collect();
                if f.len() < 12 {
                    continue;
                }
                let num = |i: usize| f.get(i).and_then(|s| s.trim().parse::<f32>().ok());
                let Some(idx) = f[0].trim().parse::<usize>().ok().filter(|&i| i < 256) else {
                    continue;
                };
                let id = f[1].trim();
                let Some(decoded) = wire.iter().find(|r| r.id == id) else {
                    continue;
                };
                let flags = f[6].trim().parse::<u8>().unwrap_or(0);
                let (Some(cx), Some(cy), Some(hx), Some(hy)) = (num(7), num(8), num(10), num(11))
                else {
                    continue;
                };
                if self.regions.len() <= idx {
                    self.regions.resize(idx + 1, None);
                }
                self.regions[idx] = Some(RegionInfo {
                    id: decoded.id.clone(),
                    name: f[2].trim().to_owned(),
                    owner: decoded.owner,
                    cut_off: flags & REGION_FLAG_CUT_OFF != 0,
                    inactive: !decoded.active,
                    center: Vec2::new(cx, cy),
                    half: Vec2::new(hx.abs(), hy.abs()),
                });
            }
        }
        for chunk in &raw[MAX_TERRITORY_REGION_SLOTS..] {
            for pair in chunk.split(',') {
                if let Some((a, b)) = pair.split_once('-')
                    && let (Ok(a), Ok(b)) = (a.trim().parse::<usize>(), b.trim().parse::<usize>())
                    && a < 256
                    && b < 256
                {
                    self.links.push((a, b));
                }
            }
        }
        self.raw = raw;
        true
    }

    /// Region by id.
    #[must_use]
    pub fn by_id(&self, id: &str) -> Option<(usize, &RegionInfo)> {
        self.regions
            .iter()
            .enumerate()
            .find_map(|(i, r)| r.as_ref().filter(|r| r.id == id).map(|r| (i, r)))
    }

    /// Owner of region `id` (`None` when unknown).
    #[must_use]
    pub fn owner_of(&self, id: &str) -> Option<EntityTeam> {
        self.by_id(id).map(|(_, r)| r.owner)
    }

    /// Region index containing `pos`.
    #[must_use]
    pub fn region_at(&self, pos: Vec3) -> Option<usize> {
        self.regions
            .iter()
            .position(|r| r.as_ref().is_some_and(|r| r.contains(pos)))
    }

    /// All regions (sparse by wire index).
    #[must_use]
    pub fn regions(&self) -> &[Option<RegionInfo>] {
        &self.regions
    }

    /// Undirected region links.
    #[must_use]
    pub fn links(&self) -> &[(usize, usize)] {
        &self.links
    }

    /// `true` when no territory data is present.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.regions.is_empty()
    }
}

/// State change reported by [`MapObjectives`] for announcements and world updates.
#[derive(Debug, Clone, PartialEq)]
pub enum ObjectiveEvent {
    /// Construction / repair finished.
    Built {
        /// Objective index.
        index: usize,
        /// Building team.
        team: EntityTeam,
        /// `true` when rebuilding a destroyed objective.
        rebuilt: bool,
    },
    /// Destroyed by explosives.
    Destroyed {
        /// Objective index.
        index: usize,
        /// Attacking team.
        by: EntityTeam,
    },
    /// A region-owned constructible lost its owner and was dismantled.
    Abandoned {
        /// Objective index.
        index: usize,
        /// Team it was built for.
        team: EntityTeam,
    },
    /// Engineers started working on it.
    ConstructionStarted {
        /// Objective index.
        index: usize,
        /// Building team.
        team: EntityTeam,
    },
    /// A partial construction nobody worked on for [`CONSTRUCT_PREDECAY_TIME_MS`] decayed.
    Decayed {
        /// Objective index.
        index: usize,
        /// Team that was building it.
        team: EntityTeam,
    },
    /// A player picked up an `egw_carryable`.
    CarryablePickedUp {
        /// Carryable index.
        index: usize,
        /// Carrier client slot.
        client_num: i32,
        /// Carrier team.
        team: EntityTeam,
        /// `true` when stolen from home (`false` when recovered from a dropped spot).
        from_home: bool,
    },
    /// A carrier dropped an `egw_carryable` (death, disconnect, team-switch, or `dropobj`).
    CarryableDropped {
        /// Carryable index.
        index: usize,
        /// Former carrier client slot.
        client_num: i32,
        /// Former carrier team.
        team: EntityTeam,
        /// World origin where it landed.
        origin: Vec3,
    },
    /// A dropped `egw_carryable` returned to its home spawn (timeout or defender touch).
    CarryableReturned {
        /// Carryable index.
        index: usize,
        /// `true` when a defender touched it (`false` on auto-return timeout).
        by_defender: bool,
        /// Returning defender's team, if any.
        defender_team: Option<EntityTeam>,
    },
    /// A carrier delivered an `egw_carryable` into an `egw_dropoff_zone`.
    CarryableCaptured {
        /// Carryable index.
        carryable_index: usize,
        /// Dropoff zone index.
        zone_index: usize,
        /// Delivering carrier client slot.
        client_num: i32,
        /// Delivering team.
        team: EntityTeam,
        /// New cumulative delivery count on the zone.
        delivered: u32,
        /// Required count to complete the zone.
        required: u32,
    },
    /// An `egw_dropoff_zone` reached its `required_count` and completed its `objective_id`.
    DropoffCompleted {
        /// Dropoff zone index.
        zone_index: usize,
        /// Completing team.
        team: EntityTeam,
    },
}

/// Result of an engineer's pliers work on an objective.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum BuildOutcome {
    /// Progress added (new progress `0..1`).
    Progress(f32),
    /// Construction finished: the objective is built (players inside the footprint get crushed,
    /// `HandleEntsThatBlockConstructible`).
    Completed,
}

/// Runtime state of every `egw_objective`, cabinet, `egw_carryable`, and `egw_dropoff_zone` on
/// the current map.
#[derive(Debug, Clone, Default)]
pub struct MapObjectives {
    objectives: Vec<Objective>,
    by_id: HashMap<String, usize>,
    cabinets: Vec<Cabinet>,
    carryables: Vec<Carryable>,
    carryable_by_id: HashMap<String, usize>,
    dropoff_zones: Vec<DropoffZone>,
    dropoff_by_id: HashMap<String, usize>,
    regions: RegionView,
    /// Distinct model paths.
    models: Vec<String>,
    /// `CS_MODELS` index of each entry of `models` (`0` = not registered).
    model_cs: Vec<i32>,
    /// Solid colliders changed since the last [`Self::take_collision_dirty`].
    collision_dirty: bool,
    /// Effect gates changed since the last [`Self::take_effects_dirty`].
    effects_dirty: bool,
    events: Vec<ObjectiveEvent>,
}

/// `true` for keys meaning "yes".
fn parse_bool(raw: Option<&String>, default: bool, key: &str, id: &str) -> bool {
    match raw.map(|s| s.trim()) {
        None | Some("") => default,
        Some("1" | "true" | "yes") => true,
        Some("0" | "false" | "no") => false,
        Some(other) => {
            tracing::warn!(
                objective = id,
                key,
                value = other,
                "bad boolean; using default"
            );
            default
        }
    }
}

fn parse_vec3(raw: &str) -> Option<Vec3> {
    let mut it = raw.split_whitespace().map(|s| s.parse::<f32>().ok());
    let v = Vec3::new(it.next()??, it.next()??, it.next()??);
    v.is_finite().then_some(v)
}

fn parse_team_rule(raw: &str) -> Option<ObjectiveTeamRule> {
    let t = raw.trim();
    if t.eq_ignore_ascii_case("axis") || t.eq_ignore_ascii_case("red") || t == "1" {
        Some(ObjectiveTeamRule::Fixed(EntityTeam::Axis))
    } else if t.eq_ignore_ascii_case("allies") || t.eq_ignore_ascii_case("blue") || t == "2" {
        Some(ObjectiveTeamRule::Fixed(EntityTeam::Allies))
    } else if t.eq_ignore_ascii_case("owner") {
        Some(ObjectiveTeamRule::RegionOwner)
    } else {
        None
    }
}

/// Keep a display string safe inside quoted server commands.
fn sanitize_text(raw: &str, max: usize) -> String {
    raw.chars()
        .filter(|c| !c.is_control() && !matches!(c, '"' | '\\' | ';' | '%'))
        .take(max)
        .collect::<String>()
        .trim()
        .to_owned()
}

/// Accept a VFS model path: relative, no `..`, `.glb` / `.gltf` / `.md3` / `.mdc`.
fn sanitize_model_path(raw: Option<&String>, id: &str, key: &str) -> String {
    let Some(p) = raw.map(|s| s.trim().replace('\\', "/")) else {
        return String::new();
    };
    if p.is_empty() {
        return p;
    }
    let lower = p.to_ascii_lowercase();
    let ok_ext = [".glb", ".gltf", ".md3", ".mdc"]
        .iter()
        .any(|e| lower.ends_with(e));
    if p.len() > 200
        || p.starts_with('/')
        || p.split('/').any(|seg| seg == "..")
        || !ok_ext
        || p.chars().any(|c| c.is_control() || c == '"' || c == ';')
    {
        tracing::warn!(objective = id, key, path = %p, "rejected objective model path");
        return String::new();
    }
    p
}

fn parse_boxes(raw: Option<&String>, id: &str) -> Vec<(Vec3, Vec3)> {
    let mut out = Vec::new();
    let Some(raw) = raw else {
        return out;
    };
    for part in raw.split(';').map(str::trim).filter(|s| !s.is_empty()) {
        let nums: Vec<f32> = part
            .split_whitespace()
            .filter_map(|s| s.parse::<f32>().ok())
            .collect();
        if nums.len() != 6 || nums.iter().any(|v| !v.is_finite() || v.abs() > 65_536.0) {
            tracing::warn!(objective = id, box_ = part, "bad solid box; skipped");
            continue;
        }
        let a = Vec3::new(nums[0], nums[1], nums[2]);
        let b = Vec3::new(nums[3], nums[4], nums[5]);
        let (mins, maxs) = (a.min(b), a.max(b));
        if (maxs - mins).min_element() < 1.0 {
            tracing::warn!(objective = id, box_ = part, "degenerate solid box; skipped");
            continue;
        }
        if out.len() >= MAX_SOLID_BOXES {
            tracing::warn!(objective = id, "too many solid boxes; extra boxes ignored");
            break;
        }
        out.push((mins, maxs));
    }
    out
}

fn parse_entity_blocks(entity_string: &str) -> Vec<HashMap<String, String>> {
    let tokens = tokenize_entity_string(entity_string);
    let mut blocks = Vec::new();
    let mut i = 0usize;
    while i < tokens.len() {
        if tokens[i] != "{" {
            i += 1;
            continue;
        }
        i += 1;
        let mut map = HashMap::new();
        while i < tokens.len() && tokens[i] != "}" {
            let key = tokens[i].to_ascii_lowercase();
            i += 1;
            if i < tokens.len() && tokens[i] != "}" {
                map.insert(key, tokens[i].clone());
                i += 1;
            }
        }
        i += 1;
        if !map.is_empty() {
            blocks.push(map);
        }
    }
    blocks
}

fn parse_objective(ent: &HashMap<String, String>) -> Option<ObjectiveDef> {
    let Some(id) = ent
        .get("objective_id")
        .map(|s| sanitize_text(s, 48))
        .filter(|s| !s.is_empty() && !s.contains(':') && !s.contains(' '))
    else {
        tracing::warn!("egw_objective without a valid objective_id; skipped");
        return None;
    };
    let name = ent
        .get("objective_name")
        .map(|s| sanitize_text(s, 64))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| id.clone());
    let origin = match ent.get("origin").map(|s| parse_vec3(s)) {
        Some(Some(o)) => o,
        _ => {
            tracing::warn!(objective = %id, "egw_objective without a valid origin; skipped");
            return None;
        }
    };
    let yaw_deg = ent
        .get("angle")
        .and_then(|s| s.trim().parse::<f32>().ok())
        .filter(|v| v.is_finite())
        .unwrap_or(0.0);
    let kind = match ent
        .get("kind")
        .map(|s| s.trim().to_ascii_lowercase())
        .as_deref()
    {
        Some("constructible") => ObjectiveKind::Constructible,
        Some("destructible") | None | Some("") => ObjectiveKind::Destructible,
        Some(other) => {
            tracing::warn!(objective = %id, kind = other, "unknown kind; using destructible");
            ObjectiveKind::Destructible
        }
    };
    let team = match ent.get("team").map(String::as_str) {
        None | Some("") => {
            tracing::warn!(objective = %id, "egw_objective without team; using owner");
            ObjectiveTeamRule::RegionOwner
        }
        Some(raw) => parse_team_rule(raw).unwrap_or_else(|| {
            tracing::warn!(objective = %id, team = raw, "unknown team; using owner");
            ObjectiveTeamRule::RegionOwner
        }),
    };
    let region_id = ent
        .get("region_id")
        .map(|s| sanitize_text(s, 32))
        .filter(|s| !s.is_empty());
    if team == ObjectiveTeamRule::RegionOwner && region_id.is_none() {
        tracing::warn!(objective = %id, "team owner without region_id: nobody can build it");
    }
    let radius = ent
        .get("radius")
        .and_then(|s| s.trim().parse::<f32>().ok())
        .filter(|r| r.is_finite() && (16.0..=4096.0).contains(r))
        .unwrap_or(DEFAULT_OBJECTIVE_RADIUS);
    let build_time_ms = ent
        .get("build_time_ms")
        .and_then(|s| s.trim().parse::<i32>().ok())
        .filter(|t| (250..=600_000).contains(t))
        .unwrap_or(DEFAULT_BUILD_TIME_MS);
    let charge_bar_req = ent
        .get("chargebarreq")
        .or_else(|| ent.get("constructible_chargebarreq"))
        .and_then(|s| s.trim().parse::<f32>().ok())
        .filter(|v| v.is_finite() && (0.0..=10.0).contains(v))
        .unwrap_or(DEFAULT_CHARGE_BAR_REQ);
    let effect = match ent
        .get("effect")
        .map(|s| s.trim().to_ascii_lowercase())
        .as_deref()
    {
        None | Some("" | "none") => ObjectiveEffect::None,
        Some("radar_intel") => ObjectiveEffect::RadarIntel,
        Some("vehicle_depot") => ObjectiveEffect::VehicleDepot,
        Some("command_post") => ObjectiveEffect::CommandPost,
        Some("bridge") => ObjectiveEffect::Bridge,
        Some(other) => {
            tracing::warn!(objective = %id, effect = other, "unknown effect; using none");
            ObjectiveEffect::None
        }
    };
    if effect == ObjectiveEffect::CommandPost && region_id.is_none() {
        tracing::warn!(objective = %id, "command_post objective without region_id has no effect");
    }
    Some(ObjectiveDef {
        rebuildable: parse_bool(ent.get("rebuildable"), true, "rebuildable", &id),
        satchel: parse_bool(ent.get("satchel"), false, "satchel", &id),
        model_built: sanitize_model_path(ent.get("model_built"), &id, "model_built"),
        model_unbuilt: sanitize_model_path(ent.get("model_unbuilt"), &id, "model_unbuilt"),
        model_destroyed: sanitize_model_path(ent.get("model_destroyed"), &id, "model_destroyed"),
        solid_boxes: parse_boxes(ent.get("solid_boxes"), &id),
        solid_boxes_unbuilt: parse_boxes(ent.get("solid_boxes_unbuilt"), &id),
        solid_boxes_destroyed: parse_boxes(ent.get("solid_boxes_destroyed"), &id),
        requires_objectives: parse_objective_id_list(ent.get("requires_objectives")),
        on_built_target: parse_target_list(ent.get("on_built_target")),
        on_destroyed_target: parse_target_list(ent.get("on_destroyed_target")),
        announce_built: sanitize_announce(ent.get("announce_built")),
        announce_destroyed: sanitize_announce(ent.get("announce_destroyed")),
        announce_construction_started: sanitize_announce(ent.get("announce_construction_started")),
        vo_built_axis: sanitize_vo_key(ent.get("vo_built_axis"), &id, "vo_built_axis"),
        vo_built_allies: sanitize_vo_key(ent.get("vo_built_allies"), &id, "vo_built_allies"),
        vo_destroyed_axis: sanitize_vo_key(ent.get("vo_destroyed_axis"), &id, "vo_destroyed_axis"),
        vo_destroyed_allies: sanitize_vo_key(
            ent.get("vo_destroyed_allies"),
            &id,
            "vo_destroyed_allies",
        ),
        id,
        name,
        origin,
        yaw_deg,
        kind,
        team,
        region_id,
        radius,
        build_time_ms,
        charge_bar_req,
        effect,
    })
}

fn parse_cabinet(ent: &HashMap<String, String>, health: bool) -> Option<Cabinet> {
    let Some(origin) = ent.get("origin").and_then(|s| parse_vec3(s)) else {
        tracing::warn!(health, "cabinet without a valid origin; skipped");
        return None;
    };
    let radius = ent
        .get("radius")
        .and_then(|s| s.trim().parse::<f32>().ok())
        .filter(|r| r.is_finite() && (8.0..=2048.0).contains(r))
        .unwrap_or(DEFAULT_CABINET_RADIUS);
    let team = match ent.get("team").map(|s| s.trim()) {
        None | Some("") => None,
        Some(t) if t.eq_ignore_ascii_case("any") => None,
        Some(t) => {
            let rule = parse_team_rule(t);
            if rule.is_none() {
                tracing::warn!(team = t, "unknown cabinet team; using any");
            }
            rule
        }
    };
    let yaw_deg = ent
        .get("angle")
        .and_then(|s| s.trim().parse::<f32>().ok())
        .filter(|v| v.is_finite())
        .unwrap_or(0.0);
    let (rate_key, total_key, default_rate) = if health {
        ("healrate", "healtotal", DEFAULT_HEAL_RATE)
    } else {
        ("ammorate", "ammototal", DEFAULT_AMMO_RATE)
    };
    let rate = ent
        .get(rate_key)
        .and_then(|s| s.trim().parse::<i32>().ok())
        .map_or(default_rate, |r| r.clamp(0, MAX_CABINET_RATE));
    // `atoi(healtotal) <= 0` means unlimited.
    let total = ent
        .get(total_key)
        .and_then(|s| s.trim().parse::<i32>().ok())
        .filter(|&t| t > 0)
        .map_or(CABINET_INFINITE_STOCK, |t| t.min(MAX_CABINET_TOTAL));
    Some(Cabinet {
        health,
        origin,
        radius,
        team,
        region_id: ent
            .get("region_id")
            .map(|s| sanitize_text(s, 32))
            .filter(|s| !s.is_empty()),
        yaw_deg,
        static_stand: parse_bool(ent.get("static_stand"), false, "static_stand", "cabinet"),
        rate,
        total,
        stock: total,
        next_regen_ms: 0,
        entity: None,
    })
}

/// Display label of a playing team.
#[must_use]
pub const fn team_label(team: EntityTeam) -> &'static str {
    match team {
        EntityTeam::Axis => "Axis",
        EntityTeam::Allies => "Allies",
        EntityTeam::Neutral => "Nobody",
    }
}

impl MapObjectives {
    /// Parse every `egw_objective` and cabinet in `entity_string`.
    #[must_use]
    pub fn from_entity_string(entity_string: &str) -> Self {
        let mut out = Self::default();
        for ent in parse_entity_blocks(entity_string) {
            let Some(classname) = ent.get("classname").map(|s| s.trim()) else {
                continue;
            };
            if classname.eq_ignore_ascii_case("egw_objective") {
                if out.objectives.len() >= MAX_OBJECTIVES {
                    tracing::warn!("too many egw_objective entities; extra ones ignored");
                    continue;
                }
                let Some(def) = parse_objective(&ent) else {
                    continue;
                };
                if out.by_id.contains_key(&def.id) {
                    tracing::warn!(objective = %def.id, "duplicate objective_id; skipped");
                    continue;
                }
                let state = match def.kind {
                    ObjectiveKind::Destructible => ObjectiveState::Built,
                    ObjectiveKind::Constructible => ObjectiveState::Unbuilt,
                };
                out.by_id.insert(def.id.clone(), out.objectives.len());
                out.objectives.push(Objective {
                    def,
                    state,
                    progress: 0.0,
                    built_for: EntityTeam::Neutral,
                    base_entity: None,
                    built_entity: None,
                    collider_entities: Vec::new(),
                    model_indices: [0; 3],
                    last_work_ms: i32::MIN / 2,
                    last_build_notice_ms: i32::MIN / 2,
                });
            } else if classname.eq_ignore_ascii_case("misc_cabinet_health")
                || classname.eq_ignore_ascii_case("misc_cabinet_supply")
            {
                if out.cabinets.len() >= MAX_CABINETS {
                    tracing::warn!("too many cabinets; extra ones ignored");
                    continue;
                }
                let health = classname.eq_ignore_ascii_case("misc_cabinet_health");
                if let Some(cab) = parse_cabinet(&ent, health) {
                    out.cabinets.push(cab);
                }
            } else if classname.eq_ignore_ascii_case("egw_carryable") {
                if out.carryables.len() >= MAX_CARRYABLES {
                    tracing::warn!("too many egw_carryable entities; extra ones ignored");
                    continue;
                }
                let Some(def) = parse_carryable(&ent) else {
                    continue;
                };
                if out.carryable_by_id.contains_key(&def.id) {
                    tracing::warn!(objective = %def.id, "duplicate egw_carryable id; skipped");
                    continue;
                }
                let origin = def.origin;
                out.carryable_by_id
                    .insert(def.id.clone(), out.carryables.len());
                out.carryables.push(Carryable {
                    def,
                    state: CarryableState::AtHome,
                    last_carrier_pos: origin,
                    captured_by: None,
                    entity: None,
                    model_slot: 0,
                });
            } else if classname.eq_ignore_ascii_case("egw_dropoff_zone") {
                if out.dropoff_zones.len() >= MAX_DROPOFF_ZONES {
                    tracing::warn!("too many egw_dropoff_zone entities; extra ones ignored");
                    continue;
                }
                let Some(def) = parse_dropoff_zone(&ent) else {
                    continue;
                };
                if out.dropoff_by_id.contains_key(&def.id) {
                    tracing::warn!(objective = %def.id, "duplicate egw_dropoff_zone id; skipped");
                    continue;
                }
                out.dropoff_by_id
                    .insert(def.id.clone(), out.dropoff_zones.len());
                out.dropoff_zones.push(DropoffZone {
                    def,
                    delivered: 0,
                    completed_by: None,
                });
            }
        }
        out.assign_slots();
        out.collision_dirty = true;
        out.effects_dirty = true;
        out
    }

    /// Allocate entity numbers and `CS_MODELS` indices.
    fn assign_slots(&mut self) {
        let mut next_ent = OBJECTIVE_ENTITY_BASE;
        let mut models: Vec<String> = Vec::new();
        let model_index = |path: &str, models: &mut Vec<String>| -> i32 {
            if path.is_empty() {
                return 0;
            }
            if let Some(i) = models.iter().position(|m| m.eq_ignore_ascii_case(path)) {
                return i as i32 + 1;
            }
            models.push(path.to_owned());
            models.len() as i32
        };
        for o in &mut self.objectives {
            let colliders = [
                ObjectiveState::Built,
                ObjectiveState::Unbuilt,
                ObjectiveState::Destroyed,
            ]
            .map(|s| o.def.boxes_for(s).len())
            .into_iter()
            .max()
            .unwrap_or(0) as i32;
            let needed = 2 + colliders;
            if next_ent + needed > OBJECTIVE_ENTITY_END {
                tracing::warn!(
                    objective = %o.def.id,
                    "out of objective entity slots; objective is logic-only"
                );
                continue;
            }
            o.base_entity = Some(next_ent);
            o.built_entity = Some(next_ent + 1);
            o.collider_entities = (0..colliders).map(|i| next_ent + 2 + i).collect();
            next_ent += needed;
            o.model_indices = [
                model_index(&o.def.model_built, &mut models),
                model_index(&o.def.model_unbuilt, &mut models),
                model_index(&o.def.model_destroyed, &mut models),
            ];
        }
        for c in &mut self.cabinets {
            if next_ent >= OBJECTIVE_ENTITY_END {
                tracing::warn!("out of objective entity slots; remaining cabinets are invisible");
                break;
            }
            c.entity = Some(next_ent);
            next_ent += 1;
        }
        for c in &mut self.carryables {
            c.model_slot = model_index(&c.def.model, &mut models);
            if next_ent >= OBJECTIVE_ENTITY_END {
                tracing::warn!(
                    objective = %c.def.id,
                    "out of objective entity slots; remaining carryables are invisible"
                );
                continue;
            }
            c.entity = Some(next_ent);
            next_ent += 1;
        }
        self.models = models;
    }

    /// Distinct model paths the host registers in `CS_MODELS` (`G_ModelIndex`).
    #[must_use]
    pub fn model_paths(&self) -> &[String] {
        &self.models
    }

    /// `CS_MODELS` index of every [`Self::model_paths`] entry (`0` = not registered).
    pub fn set_model_cs_indices(&mut self, indices: Vec<i32>) {
        self.model_cs = indices;
    }

    /// `CS_MODELS` index of a model slot from [`Objective::model_indices`].
    fn model_cs(&self, slot: i32) -> i32 {
        usize::try_from(slot - 1)
            .ok()
            .and_then(|i| self.model_cs.get(i).copied())
            .unwrap_or(0)
    }

    /// `true` when the objective is built / intact. Unknown ids are always operational.
    #[must_use]
    pub fn is_operational(&self, objective_id: &str) -> bool {
        self.by_id
            .get(objective_id)
            .and_then(|&i| self.objectives.get(i))
            .is_none_or(Objective::is_built)
    }

    /// All objectives.
    #[must_use]
    pub fn objectives(&self) -> &[Objective] {
        &self.objectives
    }

    /// Objective by id.
    #[must_use]
    pub fn get(&self, objective_id: &str) -> Option<&Objective> {
        self.by_id
            .get(objective_id)
            .and_then(|&i| self.objectives.get(i))
    }

    /// All cabinets.
    #[must_use]
    pub fn cabinets(&self) -> &[Cabinet] {
        &self.cabinets
    }

    /// `true` when `cabinet` belongs to a territory region currently cut off from HQ supply.
    #[must_use]
    pub fn cabinet_cut_off(&self, cabinet: &Cabinet) -> bool {
        cabinet
            .region_id
            .as_deref()
            .and_then(|id| self.regions.by_id(id))
            .is_some_and(|(_, r)| r.cut_off)
    }

    /// Take up to `amount` from cabinet `index`'s pool (`self->health -= ..` in `heal_touch` /
    /// `ammo_touch`); returns how much was taken. Unlimited cabinets always give `amount`.
    pub fn draw_cabinet(&mut self, index: usize, amount: i32) -> i32 {
        let Some(c) = self.cabinets.get_mut(index) else {
            return 0;
        };
        let amount = amount.max(0);
        if c.infinite() {
            return amount;
        }
        let taken = amount.min(c.stock.max(0));
        c.stock -= taken;
        taken
    }

    /// `trigger_heal_think` / `trigger_ammo_think`: every `HEALTH_REGENTIME` / `AMMO_REGENTIME`
    /// a finite pool regains one point, up to its total.
    pub fn regen_cabinets(&mut self, now_ms: i32) {
        for c in &mut self.cabinets {
            if c.infinite() || now_ms < c.next_regen_ms {
                continue;
            }
            let period = if c.health {
                HEALTH_REGEN_MS
            } else {
                AMMO_REGEN_MS
            };
            c.next_regen_ms = now_ms.saturating_add(period);
            if c.stock < c.total {
                c.stock += 1;
            }
        }
    }

    /// Decoded territory regions.
    #[must_use]
    pub fn regions(&self) -> &RegionView {
        &self.regions
    }

    /// `true` when the map has no objectives, cabinets, carryables, or dropoff zones.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.objectives.is_empty()
            && self.cabinets.is_empty()
            && self.carryables.is_empty()
            && self.dropoff_zones.is_empty()
    }

    /// `true` when the map has any `egw_carryable` entities.
    #[must_use]
    pub fn has_carryables(&self) -> bool {
        !self.carryables.is_empty()
    }

    /// `true` when the map has any `egw_objective`, `egw_carryable`, or `egw_dropoff_zone`
    /// entities (drives `CS_OID_*` publication).
    #[must_use]
    pub fn has_objectives_or_carryables(&self) -> bool {
        !self.objectives.is_empty() || !self.carryables.is_empty() || !self.dropoff_zones.is_empty()
    }

    /// All carryables.
    #[must_use]
    pub fn carryables(&self) -> &[Carryable] {
        &self.carryables
    }

    /// All dropoff zones.
    #[must_use]
    pub fn dropoff_zones(&self) -> &[DropoffZone] {
        &self.dropoff_zones
    }

    /// Resolve `model "*N"` inline brush bounds on `egw_dropoff_zone` entities from the collision
    /// world during map initialization.
    pub fn resolve_dropoff_inline_bounds(
        &mut self,
        mut get_bounds: impl FnMut(usize) -> Option<(Vec3, Vec3)>,
    ) {
        for zone in &mut self.dropoff_zones {
            let Some(model) = zone.def.inline_model else {
                continue;
            };
            if let Some((a, b)) = get_bounds(model)
                && a.is_finite()
                && b.is_finite()
            {
                let (lo, hi) = (a.min(b), a.max(b));
                zone.def.bounds = Some((lo, hi));
                if zone.def.origin == Vec3::ZERO {
                    zone.def.origin = (lo + hi) * 0.5;
                }
            }
        }
    }

    /// `true` when `objective_id` is complete:
    /// - `egw_objective`: `Destroyed` for a `destructible`, `Built` for a `constructible`;
    /// - `egw_dropoff_zone`: `delivered >= required_count`;
    /// - `egw_carryable`: permanently captured.
    ///
    /// Unknown IDs return `false` (fail-closed for stage gating and win conditions).
    #[must_use]
    pub fn is_objective_complete(&self, objective_id: &str) -> bool {
        if let Some(&idx) = self.by_id.get(objective_id)
            && let Some(o) = self.objectives.get(idx)
        {
            return match o.def.kind {
                ObjectiveKind::Destructible => o.state == ObjectiveState::Destroyed,
                ObjectiveKind::Constructible => o.state == ObjectiveState::Built,
            };
        }
        if let Some(&idx) = self.dropoff_by_id.get(objective_id)
            && let Some(zone) = self.dropoff_zones.get(idx)
        {
            return zone.is_complete();
        }
        if let Some(&idx) = self.carryable_by_id.get(objective_id)
            && let Some(c) = self.carryables.get(idx)
        {
            return c.is_captured();
        }
        false
    }

    /// `true` when every id in `required` is currently complete (empty slice is always satisfied).
    #[must_use]
    pub fn are_objectives_complete(&self, required: &[String]) -> bool {
        required.iter().all(|id| self.is_objective_complete(id))
    }

    /// `true` when `egw_objective` `index` has all of its `requires_objectives` satisfied.
    #[must_use]
    pub fn objective_unlocked(&self, index: usize) -> bool {
        self.objectives
            .get(index)
            .is_some_and(|o| self.are_objectives_complete(&o.def.requires_objectives))
    }

    /// `true` when `egw_carryable` `index` has all of its `requires_objectives` satisfied.
    #[must_use]
    pub fn carryable_unlocked(&self, index: usize) -> bool {
        self.carryables
            .get(index)
            .is_some_and(|c| self.are_objectives_complete(&c.def.requires_objectives))
    }

    /// `true` when `egw_dropoff_zone` `index` has all of its `requires_objectives` satisfied.
    #[must_use]
    pub fn dropoff_unlocked(&self, index: usize) -> bool {
        self.dropoff_zones
            .get(index)
            .is_some_and(|z| self.are_objectives_complete(&z.def.requires_objectives))
    }

    /// Evaluate `worldspawn.egw_win_objectives` across `egw_objective`, `egw_dropoff_zone`, and
    /// `egw_carryable` entities. Returns the winning attacking team once every listed objective is
    /// complete and all attackers agree (`None` otherwise).
    #[must_use]
    pub fn win_objective_winner(
        &self,
        win_objectives: &[String],
        defending: Option<EntityTeam>,
    ) -> Option<EntityTeam> {
        if win_objectives.is_empty() {
            return None;
        }
        let enemy_of = |t: EntityTeam| match t {
            EntityTeam::Axis => EntityTeam::Allies,
            EntityTeam::Allies => EntityTeam::Axis,
            EntityTeam::Neutral => EntityTeam::Neutral,
        };
        let mut winner: Option<EntityTeam> = None;
        for id in win_objectives {
            if !self.is_objective_complete(id) {
                return None;
            }
            let attacker = if let Some(def) = defending {
                enemy_of(def)
            } else if let Some(&idx) = self.by_id.get(id) {
                let o = self.objectives.get(idx)?;
                match (o.def.kind, o.def.team) {
                    (ObjectiveKind::Constructible, _) => o.built_for,
                    (ObjectiveKind::Destructible, ObjectiveTeamRule::Fixed(owner)) => {
                        enemy_of(owner)
                    }
                    (ObjectiveKind::Destructible, ObjectiveTeamRule::RegionOwner) => {
                        EntityTeam::Neutral
                    }
                }
            } else if let Some(&idx) = self.dropoff_by_id.get(id) {
                let zone = self.dropoff_zones.get(idx)?;
                zone.completed_by
                    .or(zone.def.team)
                    .unwrap_or(EntityTeam::Neutral)
            } else if let Some(&idx) = self.carryable_by_id.get(id) {
                let c = self.carryables.get(idx)?;
                c.captured_by.or(c.def.team).unwrap_or(EntityTeam::Neutral)
            } else {
                return None;
            };
            if attacker == EntityTeam::Neutral || winner.is_some_and(|w| w != attacker) {
                return None;
            }
            winner = Some(attacker);
        }
        winner
    }

    /// Index of the carryable currently carried by `client_num`, if any.
    #[must_use]
    pub fn carried_by(&self, client_num: i32) -> Option<usize> {
        self.carryables.iter().position(|c| {
            matches!(
                c.state,
                CarryableState::Carried {
                    client_num: cid,
                    ..
                } if cid == client_num
            )
        })
    }

    /// Record the latest world position of `client_num` on the carryable they hold.
    pub fn update_carrier_position(&mut self, client_num: i32, origin: Vec3) {
        if !origin.is_finite() {
            return;
        }
        if let Some(idx) = self.carried_by(client_num) {
            self.carryables[idx].last_carrier_pos = origin;
        }
    }

    /// Drop carryable `index` at `drop_origin` (if currently carried).
    pub fn drop_carryable(
        &mut self,
        index: usize,
        drop_origin: Vec3,
        now_ms: i32,
        voluntary_dropper: Option<i32>,
    ) -> bool {
        let Some(c) = self.carryables.get_mut(index) else {
            return false;
        };
        let CarryableState::Carried { client_num, team } = c.state else {
            return false;
        };
        let origin = if drop_origin.is_finite() {
            drop_origin
        } else {
            c.def.origin
        };
        c.state = CarryableState::Dropped {
            origin,
            dropped_at_ms: now_ms,
            dropper: voluntary_dropper,
        };
        c.last_carrier_pos = origin;
        self.events.push(ObjectiveEvent::CarryableDropped {
            index,
            client_num,
            team,
            origin,
        });
        true
    }

    /// Drop whatever carryable `client_num` is holding (if any), returning its index.
    pub fn drop_carried_by(
        &mut self,
        client_num: i32,
        drop_origin: Option<Vec3>,
        now_ms: i32,
        voluntary: bool,
    ) -> Option<usize> {
        let idx = self.carried_by(client_num)?;
        let origin = drop_origin.unwrap_or(self.carryables[idx].last_carrier_pos);
        let dropper = voluntary.then_some(client_num);
        self.drop_carryable(idx, origin, now_ms, dropper)
            .then_some(idx)
    }

    /// Return any dropped carryables whose `return_time_ms` timeout has elapsed.
    pub fn tick_carryable_timeouts(&mut self, now_ms: i32) -> Vec<usize> {
        let mut returned = Vec::new();
        for index in 0..self.carryables.len() {
            let expired = matches!(
                self.carryables[index].state,
                CarryableState::Dropped { dropped_at_ms, .. }
                    if self.carryables[index].def.return_time_ms > 0
                        && now_ms.saturating_sub(dropped_at_ms)
                            >= self.carryables[index].def.return_time_ms
            );
            if expired {
                let home = self.carryables[index].def.origin;
                self.carryables[index].state = CarryableState::AtHome;
                self.carryables[index].last_carrier_pos = home;
                self.events.push(ObjectiveEvent::CarryableReturned {
                    index,
                    by_defender: false,
                    defender_team: None,
                });
                returned.push(index);
            }
        }
        returned
    }

    /// Evaluate a living, non-carrying player `client_num` (`team`) at `pos` touching any
    /// unlocked `AtHome` / `Dropped` carryable (either picking it up or returning it as a
    /// defender).
    pub fn try_touch_carryable(
        &mut self,
        client_num: i32,
        team: EntityTeam,
        pos: Vec3,
        now_ms: i32,
    ) -> Option<CarryableTouchResult> {
        if !pos.is_finite() || team == EntityTeam::Neutral || self.carried_by(client_num).is_some()
        {
            return None;
        }
        for index in 0..self.carryables.len() {
            if !self.carryable_unlocked(index) {
                continue;
            }
            let (item_pos, from_home, blocked_by_cooldown) = match self.carryables[index].state {
                CarryableState::AtHome => (self.carryables[index].def.origin, true, false),
                CarryableState::Dropped {
                    origin,
                    dropped_at_ms,
                    dropper,
                } => {
                    let cooled = dropper == Some(client_num)
                        && now_ms.saturating_sub(dropped_at_ms) < DROP_REPICKUP_COOLDOWN_MS;
                    (origin, false, cooled)
                }
                CarryableState::Carried { .. } | CarryableState::Captured => continue,
            };
            let r = self.carryables[index].def.radius;
            if pos.distance_squared(item_pos) > r * r {
                continue;
            }
            if !blocked_by_cooldown && self.carryables[index].def.can_pickup(team) {
                let powerup_slot = self.carryables[index].def.wire_powerup_slot();
                let item_index = self.carryables[index].def.wire_item_index();
                self.carryables[index].state = CarryableState::Carried { client_num, team };
                self.carryables[index].last_carrier_pos = pos;
                self.events.push(ObjectiveEvent::CarryablePickedUp {
                    index,
                    client_num,
                    team,
                    from_home,
                });
                return Some(CarryableTouchResult::PickedUp {
                    index,
                    powerup_slot,
                    item_index,
                });
            }
            if !from_home
                && self.carryables[index].def.defender_return
                && self.carryables[index].def.is_defender(team)
            {
                let home = self.carryables[index].def.origin;
                self.carryables[index].state = CarryableState::AtHome;
                self.carryables[index].last_carrier_pos = home;
                self.events.push(ObjectiveEvent::CarryableReturned {
                    index,
                    by_defender: true,
                    defender_team: Some(team),
                });
                return Some(CarryableTouchResult::Returned { index });
            }
        }
        None
    }

    /// Evaluate a carrier `client_num` (`team`) at `pos` delivering their carried item into any
    /// matching unlocked `egw_dropoff_zone`.
    pub fn try_deliver_carryable(
        &mut self,
        client_num: i32,
        team: EntityTeam,
        pos: Vec3,
    ) -> Option<DeliveryResult> {
        let carryable_index = self.carried_by(client_num)?;
        let zone_index = (0..self.dropoff_zones.len()).find(|&z_idx| {
            self.dropoff_unlocked(z_idx)
                && self.dropoff_zones[z_idx].accepts(&self.carryables[carryable_index].def, team)
                && self.dropoff_zones[z_idx].contains(pos)
        })?;

        self.dropoff_zones[zone_index].delivered =
            self.dropoff_zones[zone_index].delivered.saturating_add(1);
        let delivered = self.dropoff_zones[zone_index].delivered;
        let required = self.dropoff_zones[zone_index].def.required_count;
        let zone_completed = delivered >= required;
        if zone_completed {
            self.dropoff_zones[zone_index].completed_by = Some(team);
            self.effects_dirty = true;
        }

        let respawn_needed = self.carryables[carryable_index].def.respawn_on_capture
            && self.dropoff_zones.iter().any(|z| {
                !z.is_complete()
                    && (self.carryables[carryable_index].def.carryable_id == z.def.carryable_id
                        || self.carryables[carryable_index].def.id == z.def.carryable_id)
            });
        let home = self.carryables[carryable_index].def.origin;
        self.carryables[carryable_index].captured_by = Some(team);
        self.carryables[carryable_index].last_carrier_pos = home;
        self.carryables[carryable_index].state = if respawn_needed {
            CarryableState::AtHome
        } else {
            CarryableState::Captured
        };

        self.events.push(ObjectiveEvent::CarryableCaptured {
            carryable_index,
            zone_index,
            client_num,
            team,
            delivered,
            required,
        });
        if zone_completed {
            self.events
                .push(ObjectiveEvent::DropoffCompleted { zone_index, team });
        }

        Some(DeliveryResult {
            carryable_index,
            zone_index,
            zone_completed,
        })
    }

    /// Resolve a team rule.
    #[must_use]
    pub fn resolve_team(&self, rule: ObjectiveTeamRule, region_id: Option<&str>) -> EntityTeam {
        match rule {
            ObjectiveTeamRule::Fixed(t) => t,
            ObjectiveTeamRule::RegionOwner => region_id
                .and_then(|id| self.regions.owner_of(id))
                .unwrap_or(EntityTeam::Neutral),
        }
    }

    /// Team that builds / repairs objective `index` right now.
    #[must_use]
    pub fn builder_team(&self, index: usize) -> EntityTeam {
        self.objectives.get(index).map_or(EntityTeam::Neutral, |o| {
            self.resolve_team(o.def.team, o.def.region_id.as_deref())
        })
    }

    /// `true` when `team` may destroy objective `index` with explosives now.
    #[must_use]
    pub fn can_destroy(&self, index: usize, team: EntityTeam, satchel: bool) -> bool {
        let Some(o) = self.objectives.get(index) else {
            return false;
        };
        if !self.objective_unlocked(index)
            || !o.is_built()
            || team == EntityTeam::Neutral
            || (satchel && !o.def.satchel)
        {
            return false;
        }
        if o.def.kind == ObjectiveKind::Constructible && !o.def.rebuildable {
            return false;
        }
        let builder = self.builder_team(index);
        builder == EntityTeam::Neutral || builder.is_enemy_of(team)
    }

    /// `true` when `team`'s engineers may work on objective `index` now.
    #[must_use]
    pub fn can_build(&self, index: usize, team: EntityTeam) -> bool {
        let Some(o) = self.objectives.get(index) else {
            return false;
        };
        if !self.objective_unlocked(index)
            || o.is_built()
            || team == EntityTeam::Neutral
            || self.builder_team(index) != team
        {
            return false;
        }
        match o.state {
            ObjectiveState::Destroyed => o.def.rebuildable,
            _ => true,
        }
    }

    /// Nearest objective (index) for which `pred` holds and `pos` is in reach.
    #[must_use]
    pub fn nearest_in_reach(&self, pos: Vec3, pred: impl Fn(usize) -> bool) -> Option<usize> {
        self.objectives
            .iter()
            .enumerate()
            .filter(|(i, o)| o.def.in_reach(pos) && pred(*i))
            .min_by(|a, b| {
                a.1.def
                    .distance_to(pos)
                    .total_cmp(&b.1.def.distance_to(pos))
            })
            .map(|(i, _)| i)
    }

    /// Engineer charge (ms of `classWeaponTime`) that `dt_ms` of one engineer's work on
    /// objective `index` costs: `ReadyToConstruct` charges `chargebarreq * engineerChargeTime /
    /// (duration / FRAMETIME)` per 50 ms build tick, i.e. `chargebarreq` full bars per build.
    #[must_use]
    pub fn build_charge_cost_ms(&self, index: usize, charge_time_ms: i32, dt_ms: i32) -> f32 {
        self.objectives.get(index).map_or(0.0, |o| {
            o.def.charge_bar_req * charge_time_ms.max(0) as f32 * dt_ms.max(0) as f32
                / o.def.build_time_ms.max(1) as f32
        })
    }

    /// Add `dt_ms` of one engineer's work by `team` on objective `index` (`TryConstructing`).
    /// Players standing in the footprint never stall it: the host crushes them on
    /// [`BuildOutcome::Completed`].
    pub fn contribute_build(
        &mut self,
        index: usize,
        team: EntityTeam,
        dt_ms: i32,
        now_ms: i32,
    ) -> Option<BuildOutcome> {
        if !self.can_build(index, team) || dt_ms <= 0 {
            return None;
        }
        let o = &mut self.objectives[index];
        let started = o.progress <= 0.0;
        let step = dt_ms as f32 / o.def.build_time_ms.max(1) as f32;
        let next = (o.progress + step).min(1.0);
        o.last_work_ms = now_ms;
        if started && now_ms.saturating_sub(o.last_build_notice_ms) >= 30_000 {
            o.last_build_notice_ms = now_ms;
            self.events
                .push(ObjectiveEvent::ConstructionStarted { index, team });
        }
        let o = &mut self.objectives[index];
        if next >= 1.0 {
            let rebuilt = o.state == ObjectiveState::Destroyed;
            o.state = ObjectiveState::Built;
            o.progress = 0.0;
            o.built_for = team;
            self.collision_dirty = true;
            self.effects_dirty = true;
            self.events.push(ObjectiveEvent::Built {
                index,
                team,
                rebuilt,
            });
            return Some(BuildOutcome::Completed);
        }
        if started {
            // The blueprint appears.
            self.collision_dirty = true;
        }
        o.progress = next;
        Some(BuildOutcome::Progress(next))
    }

    /// `func_constructible_underconstructionthink`: every partly built objective nobody worked
    /// on for [`CONSTRUCT_PREDECAY_TIME_MS`] insta-decays to nothing (the blueprint goes away).
    /// Returns the decayed objectives (the host plays `EV_BUILDDECAYED_SOUND` there).
    pub fn decay_stale(&mut self, now_ms: i32) -> Vec<usize> {
        let mut decayed = Vec::new();
        for index in 0..self.objectives.len() {
            let o = &self.objectives[index];
            if !o.under_construction()
                || now_ms.saturating_sub(o.last_work_ms) < CONSTRUCT_PREDECAY_TIME_MS
            {
                continue;
            }
            let team = self.builder_team(index);
            self.objectives[index].progress = 0.0;
            self.collision_dirty = true;
            self.events.push(ObjectiveEvent::Decayed { index, team });
            decayed.push(index);
        }
        decayed
    }

    /// Destroy objective `index` (explosives by `by`).
    pub fn destroy(&mut self, index: usize, by: EntityTeam) -> bool {
        let Some(o) = self.objectives.get_mut(index) else {
            return false;
        };
        if !o.is_built() {
            return false;
        }
        o.state = match o.def.kind {
            ObjectiveKind::Destructible => ObjectiveState::Destroyed,
            ObjectiveKind::Constructible => ObjectiveState::Unbuilt,
        };
        o.progress = 0.0;
        o.built_for = EntityTeam::Neutral;
        self.collision_dirty = true;
        self.effects_dirty = true;
        self.events.push(ObjectiveEvent::Destroyed { index, by });
        true
    }

    /// Apply an explosion of `kind` by `team` at `pos`; returns the destroyed objectives.
    pub fn apply_blast(&mut self, pos: Vec3, team: EntityTeam, satchel: bool) -> Vec<usize> {
        let targets: Vec<usize> = (0..self.objectives.len())
            .filter(|&i| self.objectives[i].def.in_reach(pos) && self.can_destroy(i, team, satchel))
            .collect();
        targets
            .into_iter()
            .filter(|&i| self.destroy(i, team))
            .collect()
    }

    /// Re-read territory ownership. Region-owned constructibles built for a team that lost the
    /// region are dismantled; partial progress for the old owner is dropped.
    pub fn refresh_regions(&mut self, get_cs: impl FnMut(u16) -> String) -> bool {
        if !self.regions.refresh(get_cs) {
            return false;
        }
        self.effects_dirty = true;
        for i in 0..self.objectives.len() {
            let builder = self.builder_team(i);
            let o = &mut self.objectives[i];
            if o.def.team != ObjectiveTeamRule::RegionOwner {
                continue;
            }
            if o.def.kind == ObjectiveKind::Constructible
                && o.is_built()
                && o.built_for != EntityTeam::Neutral
                && o.built_for != builder
            {
                let team = o.built_for;
                o.state = ObjectiveState::Unbuilt;
                o.built_for = EntityTeam::Neutral;
                o.progress = 0.0;
                self.collision_dirty = true;
                self.events
                    .push(ObjectiveEvent::Abandoned { index: i, team });
            } else if o.progress > 0.0 && builder == EntityTeam::Neutral {
                o.progress = 0.0;
                self.collision_dirty = true;
            }
        }
        true
    }

    /// Drain pending events.
    pub fn drain_events(&mut self) -> Vec<ObjectiveEvent> {
        std::mem::take(&mut self.events)
    }

    /// `true` (once) when colliders or visuals need re-linking.
    pub fn take_collision_dirty(&mut self) -> bool {
        std::mem::take(&mut self.collision_dirty)
    }

    /// `true` (once) when effect gates may have changed.
    pub fn take_effects_dirty(&mut self) -> bool {
        std::mem::take(&mut self.effects_dirty)
    }

    /// Forward-spawn gates of `command_post` regions: `(region_id, open)`; `open` when the
    /// command post is built for the current region owner.
    #[must_use]
    pub fn command_post_gates(&self) -> Vec<(String, bool)> {
        let mut gates: Vec<(String, bool)> = Vec::new();
        for o in &self.objectives {
            if o.def.effect != ObjectiveEffect::CommandPost {
                continue;
            }
            let Some(region) = o.def.region_id.as_deref() else {
                continue;
            };
            let owner = self.regions.owner_of(region).unwrap_or(EntityTeam::Neutral);
            let open = o.is_built() && owner != EntityTeam::Neutral && o.built_for == owner;
            if let Some(g) = gates.iter_mut().find(|(id, _)| id == region) {
                g.1 |= open;
            } else {
                gates.push((region.to_owned(), open));
            }
        }
        gates
    }

    /// Region indices whose enemy players `team` sees through an operational `radar_intel`
    /// objective: the regions adjacent to (and including) regions `team` owns, excluding its own.
    #[must_use]
    pub fn radar_regions(&self, team: EntityTeam) -> Vec<usize> {
        if team == EntityTeam::Neutral || self.regions.is_empty() {
            return Vec::new();
        }
        let has_radar = self.objectives.iter().any(|o| {
            o.def.effect == ObjectiveEffect::RadarIntel
                && o.is_built()
                && o.def
                    .region_id
                    .as_deref()
                    .and_then(|r| self.regions.owner_of(r))
                    == Some(team)
        });
        if !has_radar {
            return Vec::new();
        }
        let regions = self.regions.regions();
        let owned = |i: usize| {
            regions
                .get(i)
                .and_then(Option::as_ref)
                .is_some_and(|r| r.owner == team && !r.inactive)
        };
        let mut out: Vec<usize> = Vec::new();
        for &(a, b) in self.regions.links() {
            for (from, to) in [(a, b), (b, a)] {
                if owned(from)
                    && !owned(to)
                    && regions
                        .get(to)
                        .and_then(Option::as_ref)
                        .is_some_and(|r| !r.inactive)
                    && !out.contains(&to)
                {
                    out.push(to);
                }
            }
        }
        out
    }

    /// Networked render + collider entity states.
    #[must_use]
    pub fn entity_states(&self) -> Vec<(EntityState, Vec3, Vec3)> {
        let mut out = Vec::new();
        for o in &self.objectives {
            let angles = Vec3::new(0.0, o.def.yaw_deg, 0.0);
            let base = |number: i32, modelindex: i32| {
                let mut es = EntityState {
                    number,
                    e_type: ET_GENERAL,
                    modelindex,
                    ..Default::default()
                };
                es.pos.tr_base = o.def.origin;
                es.apos.tr_base = angles;
                es.origin = o.def.origin;
                es.angles = angles;
                es
            };
            // Interest bounds of the render entities: the solid boxes of every state, else the
            // reach radius.
            let (vis_mins, vis_maxs) = o
                .def
                .solid_boxes
                .iter()
                .chain(&o.def.solid_boxes_unbuilt)
                .chain(&o.def.solid_boxes_destroyed)
                .copied()
                .reduce(|a, b| (a.0.min(b.0), a.1.max(b.1)))
                .map_or_else(
                    || (Vec3::splat(-o.def.radius), Vec3::splat(o.def.radius)),
                    |(lo, hi)| {
                        let r = lo.truncate().length().max(hi.truncate().length());
                        (Vec3::new(-r, -r, lo.z), Vec3::new(r, r, hi.z))
                    },
                );
            let [built_model, unbuilt_model, destroyed_model] =
                o.model_indices.map(|m| self.model_cs(m));
            // Base stage: unbuilt / destroyed model.
            if let Some(num) = o.base_entity {
                let model = match o.state {
                    ObjectiveState::Built => 0,
                    ObjectiveState::Unbuilt => unbuilt_model,
                    ObjectiveState::Destroyed => destroyed_model,
                };
                if model > 0 {
                    out.push((base(num, model), vis_mins, vis_maxs));
                }
            }
            // Built stage (blueprint while under construction).
            if let Some(num) = o.built_entity
                && built_model > 0
                && (o.is_built() || o.under_construction())
            {
                let mut es = base(num, built_model);
                if !o.is_built() {
                    es.powerups = STATE_UNDERCONSTRUCTION;
                }
                out.push((es, vis_mins, vis_maxs));
            }
            // Colliders of the drawn base / built model; the blueprint is never solid.
            for (&num, &(mins, maxs)) in o.collider_entities.iter().zip(o.active_boxes()) {
                let mut es = base(num, 0);
                es.e_flags = EF_FAKEBMODEL;
                es.solid = encode_box_solid(mins, maxs);
                es.origin2 = mins;
                es.angles2 = maxs;
                es.density = ORIENTED_FAKEBMODEL_DENSITY;
                out.push((es, mins, maxs));
            }
        }
        // `SP_misc_cabinet_*` stands: `CG_Cabinet` draws `onFireStart / onFireEnd` of the packs.
        // A cabinet whose region is cut off from HQ supply renders empty shelves (`0`) to match
        // `tick_cabinets`.
        for c in &self.cabinets {
            let Some(number) = c.entity else {
                continue;
            };
            let cut_off = self.cabinet_cut_off(c);
            let angles = Vec3::new(0.0, c.yaw_deg, 0.0);
            let mut es = EntityState {
                number,
                e_type: if c.health { ET_CABINET_H } else { ET_CABINET_A },
                on_fire_start: if cut_off { 0 } else { c.stock },
                on_fire_end: c.total,
                ..Default::default()
            };
            es.pos.tr_base = c.origin;
            es.apos.tr_base = angles;
            es.origin = c.origin;
            es.angles = angles;
            if c.static_stand {
                es.density = NATIVE_CABINET_STATIC_STAND_DENSITY;
            } else {
                es.solid = encode_box_solid(CABINET_MINS, CABINET_MAXS);
            }
            out.push((es, CABINET_MINS, CABINET_MAXS));
        }
        // Unlocked `egw_carryable` items sitting at home or dropped in the world: networked as
        // `ET_ITEM` (`ITEM_RED_FLAG` / `ITEM_BLUE_FLAG`) with optional `CS_MODELS` override in
        // `modelindex2`.
        let item_mins = Vec3::splat(-16.0);
        let item_maxs = Vec3::splat(16.0);
        for (idx, c) in self.carryables.iter().enumerate() {
            let Some(number) = c.entity else {
                continue;
            };
            if !self.carryable_unlocked(idx)
                || !matches!(
                    c.state,
                    CarryableState::AtHome | CarryableState::Dropped { .. }
                )
            {
                continue;
            }
            let origin = c.world_origin();
            let angles = Vec3::new(0.0, c.def.yaw_deg, 0.0);
            let mut es = EntityState {
                number,
                e_type: ET_ITEM,
                modelindex: c.def.wire_item_index(),
                modelindex2: self.model_cs(c.model_slot),
                origin,
                angles,
                ..Default::default()
            };
            es.pos.tr_base = origin;
            es.apos.tr_base = angles;
            out.push((es, item_mins, item_maxs));
        }
        out
    }
}

/// Map objective work available to engineer bots.
#[derive(Debug, Clone, PartialEq)]
pub struct BotMapObjective {
    /// Objective origin (center / reference point).
    pub pos: Vec3,
    /// Interaction radius (matches [`ObjectiveDef::radius`]).
    pub radius: f32,
    /// Yaw angle in degrees (matches [`ObjectiveDef::yaw_deg`]).
    pub yaw_deg: f32,
    /// Local-space solid boxes used by [`ObjectiveDef::distance_to`] / [`ObjectiveDef::in_reach`].
    pub solid_boxes: Vec<(Vec3, Vec3)>,
    /// Team whose engineers can build / rebuild it right now (`Neutral` = nobody).
    pub buildable_by: EntityTeam,
    /// `[Axis, Allies]`: the team can destroy it with dynamite right now.
    pub destroyable_by: [bool; 2],
}

impl BotMapObjective {
    /// Distance from `pos` to this objective's origin or closest solid-box surface (matches
    /// [`ObjectiveDef::distance_to`]).
    #[must_use]
    pub fn distance_to(&self, pos: Vec3) -> f32 {
        self.closest_point(pos).distance(pos)
    }

    /// `true` when `pos` is within the server's interaction radius for this objective.
    #[must_use]
    pub fn in_reach(&self, pos: Vec3) -> bool {
        pos.is_finite() && self.distance_to(pos) <= self.radius
    }

    /// Closest point on this objective (origin or rotated solid box surface) to `pos`, in world
    /// space. Used so engineers approach the nearest abutment/edge of wide objectives (bridges,
    /// command posts) instead of walking into the middle of a river or solid stack.
    #[must_use]
    pub fn closest_point(&self, pos: Vec3) -> Vec3 {
        let mut best_pt = self.pos;
        let mut best_dist_sq = pos.distance_squared(self.pos);
        if self.solid_boxes.is_empty() {
            return best_pt;
        }
        let (s, c) = self.yaw_deg.to_radians().sin_cos();
        let rel = pos - self.pos;
        let local = Vec3::new(rel.x * c + rel.y * s, -rel.x * s + rel.y * c, rel.z);
        for &(mins, maxs) in &self.solid_boxes {
            let closest_local = local.clamp(mins, maxs);
            let dist_sq = closest_local.distance_squared(local);
            if dist_sq < best_dist_sq {
                best_dist_sq = dist_sq;
                best_pt = self.pos
                    + Vec3::new(
                        closest_local.x * c - closest_local.y * s,
                        closest_local.x * s + closest_local.y * c,
                        closest_local.z,
                    );
            }
        }
        best_pt
    }
}

impl MapObjectives {
    /// Engineer bot targets: every objective that some team can build or destroy now.
    #[must_use]
    pub fn bot_targets(&self) -> Vec<BotMapObjective> {
        (0..self.objectives.len())
            .filter_map(|i| {
                let builder = self.builder_team(i);
                let buildable_by = if self.can_build(i, builder) {
                    builder
                } else {
                    EntityTeam::Neutral
                };
                let destroyable_by = [
                    self.can_destroy(i, EntityTeam::Axis, false),
                    self.can_destroy(i, EntityTeam::Allies, false),
                ];
                (buildable_by != EntityTeam::Neutral || destroyable_by.contains(&true)).then(|| {
                    let def = &self.objectives[i].def;
                    BotMapObjective {
                        pos: def.origin,
                        radius: def.radius,
                        yaw_deg: def.yaw_deg,
                        solid_boxes: def.solid_boxes.clone(),
                        buildable_by,
                        destroyable_by,
                    }
                })
            })
            .collect()
    }
}

/// Pack `(mins, maxs)` into `entityState_t.solid` (the axial fallback; ETGold clients use the
/// exact oriented box from `origin2` / `angles2`).
fn encode_box_solid(mins: Vec3, maxs: Vec3) -> i32 {
    let half = mins
        .x
        .abs()
        .min(maxs.x.abs())
        .min(mins.y.abs())
        .min(maxs.y.abs());
    let x = (half as i32).clamp(1, 255);
    let zd = ((-mins.z) as i32).clamp(1, 255);
    let zu = ((maxs.z + 32.0) as i32).clamp(1, 255);
    (zu << 16) | (zd << 8) | x
}

#[cfg(test)]
mod tests {
    use super::*;

    const ENTS: &str = r#"
{ "classname" "egw_objective" "objective_id" "dish" "objective_name" "Radar Hill dish"
  "origin" "100 0 0" "angle" "90" "kind" "destructible" "team" "owner" "region_id" "radar"
  "effect" "radar_intel" "solid_boxes" "-10 -20 0 10 20 64" "model_built" "models/a.glb" }
{ "classname" "egw_objective" "objective_id" "cp" "kind" "constructible" "team" "allies"
  "origin" "1000 0 0" "effect" "command_post" "region_id" "mill" "build_time_ms" "1000" }
{ "classname" "misc_cabinet_health" "origin" "0 0 0" }
"#;

    #[test]
    fn parse_build_destroy_and_gates() {
        let mut m = MapObjectives::from_entity_string(ENTS);
        assert_eq!(m.objectives().len(), 2);
        assert_eq!(m.cabinets().len(), 1);
        assert!(m.is_operational("dish"));
        assert!(!m.is_operational("cp"));
        assert!(m.is_operational("unknown"));
        // Rotated box: local y extent 20 lies along world -x.
        let dish = &m.objectives()[0].def;
        assert!(dish.distance_to(Vec3::new(100.0 - 19.0, 0.0, 10.0)) < 1e-3);
        assert!(dish.overlaps_aabb(Vec3::new(75.0, -5.0, 0.0), Vec3::new(85.0, 5.0, 10.0)));
        assert!(!dish.overlaps_aabb(Vec3::new(100.0, 15.0, 0.0), Vec3::new(110.0, 25.0, 10.0)));
        assert!(m.contribute_build(1, EntityTeam::Axis, 500, 0).is_none());
        assert_eq!(
            m.contribute_build(1, EntityTeam::Allies, 600, 0),
            Some(BuildOutcome::Progress(0.6))
        );
        assert_eq!(
            m.contribute_build(1, EntityTeam::Allies, 600, 10),
            Some(BuildOutcome::Completed)
        );
        assert!(m.is_operational("cp"));
        assert_eq!(m.command_post_gates(), vec![("mill".to_owned(), false)]);
        assert_eq!(
            m.apply_blast(Vec3::new(1000.0, 0.0, 0.0), EntityTeam::Axis, true),
            Vec::<usize>::new()
        );
        assert_eq!(
            m.apply_blast(Vec3::new(1000.0, 0.0, 0.0), EntityTeam::Axis, false),
            vec![1]
        );
        assert!(!m.is_operational("cp"));
    }

    #[test]
    fn construction_charge_cost_follows_chargebarreq() {
        let ents = r#"
{ "classname" "egw_objective" "objective_id" "a" "kind" "constructible" "team" "allies"
  "origin" "0 0 0" "build_time_ms" "10000" }
{ "classname" "egw_objective" "objective_id" "b" "kind" "constructible" "team" "allies"
  "origin" "500 0 0" "build_time_ms" "10000" "chargebarreq" "0.5" }
{ "classname" "egw_objective" "objective_id" "c" "kind" "constructible" "team" "allies"
  "origin" "900 0 0" "chargebarreq" "nan" }
"#;
        let m = MapObjectives::from_entity_string(ents);
        assert_eq!(m.objectives()[0].def.charge_bar_req, DEFAULT_CHARGE_BAR_REQ);
        assert_eq!(m.objectives()[1].def.charge_bar_req, 0.5);
        assert_eq!(m.objectives()[2].def.charge_bar_req, DEFAULT_CHARGE_BAR_REQ);
        // A full build (10 s) costs `chargebarreq` whole 30 s engineer bars, per tick.
        assert!((m.build_charge_cost_ms(0, 30_000, 10_000) - 30_000.0).abs() < 1e-2);
        assert!((m.build_charge_cost_ms(0, 30_000, 50) - 150.0).abs() < 1e-3);
        assert!((m.build_charge_cost_ms(1, 30_000, 50) - 75.0).abs() < 1e-3);
        assert_eq!(m.build_charge_cost_ms(99, 30_000, 50), 0.0);
    }

    #[test]
    fn idle_partial_construction_decays_after_30_seconds() {
        let mut m = MapObjectives::from_entity_string(ENTS);
        let _ = m.drain_events();
        assert_eq!(
            m.contribute_build(1, EntityTeam::Allies, 400, 1_000),
            Some(BuildOutcome::Progress(0.4))
        );
        assert!(m.objectives()[1].under_construction());
        // Still within CONSTRUCT_PREDECAY_TIME of the last work.
        assert!(
            m.decay_stale(1_000 + CONSTRUCT_PREDECAY_TIME_MS - 1)
                .is_empty()
        );
        assert!(m.objectives()[1].under_construction());
        // Work resets the decay clock.
        m.contribute_build(1, EntityTeam::Allies, 100, 20_000);
        assert!(m.decay_stale(1_000 + CONSTRUCT_PREDECAY_TIME_MS).is_empty());
        let _ = m.drain_events();
        assert_eq!(m.decay_stale(20_000 + CONSTRUCT_PREDECAY_TIME_MS), vec![1]);
        assert_eq!(m.objectives()[1].progress, 0.0);
        assert!(!m.objectives()[1].under_construction());
        assert!(!m.objectives()[1].is_built());
        assert_eq!(
            m.drain_events(),
            vec![ObjectiveEvent::Decayed {
                index: 1,
                team: EntityTeam::Allies
            }]
        );
        // Nothing left to decay.
        assert!(m.decay_stale(200_000).is_empty());
    }

    #[test]
    fn cabinets_network_their_pool_and_regenerate() {
        let ents = r#"
{ "classname" "misc_cabinet_health" "origin" "10 20 30" "angle" "90" "static_stand" "1" }
{ "classname" "misc_cabinet_supply" "origin" "0 0 0" "ammototal" "4" "ammorate" "2" }
{ "classname" "misc_cabinet_health" "origin" "0 0 0" "healrate" "junk" "healtotal" "-5" }
"#;
        let mut m = MapObjectives::from_entity_string(ents);
        let cabs = m.cabinets();
        assert_eq!(cabs.len(), 3);
        assert_eq!((cabs[0].rate, cabs[0].total), (20, CABINET_INFINITE_STOCK));
        assert_eq!((cabs[1].rate, cabs[1].total, cabs[1].stock), (2, 4, 4));
        assert_eq!((cabs[2].rate, cabs[2].total), (20, CABINET_INFINITE_STOCK));
        assert!(cabs[0].static_stand && !cabs[1].static_stand);

        let states = m.entity_states();
        assert_eq!(states.len(), 3);
        let (health, _, _) = &states[0];
        assert_eq!(health.e_type, ET_CABINET_H);
        assert_eq!(health.number, OBJECTIVE_ENTITY_BASE);
        assert_eq!(health.origin, Vec3::new(10.0, 20.0, 30.0));
        assert_eq!(health.angles.y, 90.0);
        assert_eq!(
            (health.on_fire_start, health.on_fire_end),
            (CABINET_INFINITE_STOCK, CABINET_INFINITE_STOCK)
        );
        // Baked stand: packs only, not solid.
        assert_eq!(health.density, NATIVE_CABINET_STATIC_STAND_DENSITY);
        assert_eq!(health.solid, 0);
        let (ammo, _, _) = &states[1];
        assert_eq!(ammo.e_type, ET_CABINET_A);
        assert_eq!((ammo.on_fire_start, ammo.on_fire_end), (4, 4));
        assert_ne!(ammo.solid, 0);

        // Unlimited cabinets always give; finite pools drain and regenerate one per period.
        assert_eq!(m.draw_cabinet(0, 20), 20);
        assert_eq!(m.draw_cabinet(1, 3), 3);
        assert_eq!(m.draw_cabinet(1, 3), 1);
        assert_eq!(m.draw_cabinet(1, 3), 0);
        assert_eq!(m.entity_states()[1].0.on_fire_start, 0);
        m.regen_cabinets(0);
        assert_eq!(m.cabinets()[1].stock, 1);
        m.regen_cabinets(AMMO_REGEN_MS - 1);
        assert_eq!(m.cabinets()[1].stock, 1);
        m.regen_cabinets(AMMO_REGEN_MS);
        assert_eq!(m.cabinets()[1].stock, 2);
        assert_eq!(m.cabinets()[0].stock, CABINET_INFINITE_STOCK);
    }

    #[test]
    fn requires_objectives_gates_stages_and_targets_parse() {
        let ents = r#"
{ "classname" "egw_objective" "objective_id" "gate" "objective_name" "Main Gate"
  "origin" "0 0 0" "kind" "destructible" "team" "axis" "rebuildable" "0"
  "on_destroyed_target" "gate_door, alarm_speaker"
  "announce_destroyed" "The Main Gate has been breached!"
  "vo_destroyed_allies" "allies_hq_objective_destroyed"
  "vo_destroyed_axis" "none" }
{ "classname" "egw_objective" "objective_id" "bridge" "objective_name" "Assault Bridge"
  "origin" "500 0 0" "kind" "constructible" "team" "allies" "build_time_ms" "1000"
  "requires_objectives" "gate"
  "on_built_target" "bridge_relay"
  "announce_built" "Allies built the Assault Bridge!" }
{ "classname" "egw_objective" "objective_id" "bunker" "objective_name" "Inner Bunker"
  "origin" "1000 0 0" "kind" "destructible" "team" "axis" "rebuildable" "0"
  "requires_objectives" "gate; bridge" }
"#;
        let mut m = MapObjectives::from_entity_string(ents);
        assert_eq!(m.objectives().len(), 3);
        assert_eq!(
            m.objectives()[0].def.on_destroyed_target,
            vec!["gate_door".to_owned(), "alarm_speaker".to_owned()]
        );
        assert_eq!(
            m.objectives()[0].def.announce_destroyed.as_deref(),
            Some("The Main Gate has been breached!")
        );
        assert_eq!(
            m.objectives()[0].def.vo_destroyed_axis.as_deref(),
            Some("none")
        );
        assert_eq!(
            m.objectives()[1].def.on_built_target,
            vec!["bridge_relay".to_owned()]
        );

        // Stage 1 (gate) is unlocked; stages 2 (bridge) and 3 (bunker) are locked.
        assert!(m.can_destroy(0, EntityTeam::Allies, false));
        assert!(!m.can_build(1, EntityTeam::Allies));
        assert!(!m.can_destroy(2, EntityTeam::Allies, false));
        assert!(
            m.contribute_build(1, EntityTeam::Allies, 1000, 100)
                .is_none()
        );
        assert!(
            m.apply_blast(Vec3::new(1000.0, 0.0, 0.0), EntityTeam::Allies, false)
                .is_empty()
        );

        // Blowing gate unlocks bridge, but bunker still requires bridge.
        assert_eq!(
            m.apply_blast(Vec3::ZERO, EntityTeam::Allies, false),
            vec![0]
        );
        assert!(m.is_objective_complete("gate"));
        assert!(m.can_build(1, EntityTeam::Allies));
        assert!(!m.can_destroy(2, EntityTeam::Allies, false));

        // Building bridge unlocks bunker.
        assert_eq!(
            m.contribute_build(1, EntityTeam::Allies, 1000, 200),
            Some(BuildOutcome::Completed)
        );
        assert!(m.is_objective_complete("bridge"));
        assert!(m.can_destroy(2, EntityTeam::Allies, false));
        assert_eq!(
            m.apply_blast(Vec3::new(1000.0, 0.0, 0.0), EntityTeam::Allies, false),
            vec![2]
        );
        assert_eq!(
            m.win_objective_winner(&["bunker".to_owned()], Some(EntityTeam::Axis)),
            Some(EntityTeam::Allies)
        );
    }

    #[test]
    fn carryable_pickup_drop_return_and_multi_count_dropoff_completion() {
        let ents = r#"
{ "classname" "egw_objective" "objective_id" "vault_door" "origin" "0 0 0"
  "kind" "destructible" "team" "axis" "rebuildable" "0" }
{ "classname" "egw_carryable" "objective_id" "gold_crate" "objective_name" "Gold Crate"
  "carryable_id" "gold" "team" "allies" "origin" "200 0 0" "radius" "48"
  "model" "models/gold_crate.glb" "return_secs" "10" "respawn_on_capture" "1"
  "requires_objectives" "vault_door"
  "on_pickup_target" "alarm_on" "on_return_target" "alarm_off"
  "on_capture_target" "truck_load" }
{ "classname" "egw_dropoff_zone" "objective_id" "gold_delivery" "objective_name" "Truck"
  "carryable_id" "gold" "team" "allies" "count_target" "2"
  "origin" "800 0 0" "radius" "96" "requires_objectives" "vault_door"
  "on_complete_target" "truck_depart" }
{ "classname" "egw_objective" "objective_id" "escape_bridge" "origin" "1200 0 0"
  "kind" "constructible" "team" "allies" "build_time_ms" "1000"
  "requires_objectives" "gold_delivery" }
"#;
        let mut m = MapObjectives::from_entity_string(ents);
        m.set_model_cs_indices(vec![7]);
        assert_eq!(m.carryables().len(), 1);
        assert_eq!(m.dropoff_zones().len(), 1);
        assert_eq!(m.carryables()[0].def.return_time_ms, 10_000);
        assert_eq!(m.model_paths(), &["models/gold_crate.glb".to_owned()]);

        // Locked before vault_door is destroyed: cannot pick up and no ET_ITEM emitted.
        assert!(
            m.try_touch_carryable(1, EntityTeam::Allies, Vec3::new(200.0, 0.0, 0.0), 1_000)
                .is_none()
        );
        assert!(
            !m.entity_states()
                .iter()
                .any(|(es, ..)| es.e_type == ET_ITEM)
        );

        // Blow vault_door -> gold crate unlocks and emits ET_ITEM with modelindex2 = 7.
        assert!(m.destroy(0, EntityTeam::Allies));
        let item = m
            .entity_states()
            .into_iter()
            .find(|(es, ..)| es.e_type == ET_ITEM)
            .expect("unlocked carryable should emit ET_ITEM")
            .0;
        assert_eq!(item.modelindex, ITEM_RED_FLAG);
        assert_eq!(item.modelindex2, 7);

        // Axis cannot steal Allied carryable.
        assert!(
            m.try_touch_carryable(2, EntityTeam::Axis, Vec3::new(200.0, 0.0, 0.0), 1_000)
                .is_none()
        );

        // Allies pick it up -> item disappears from world, carrier holds it.
        assert_eq!(
            m.try_touch_carryable(1, EntityTeam::Allies, Vec3::new(200.0, 0.0, 0.0), 1_000),
            Some(CarryableTouchResult::PickedUp {
                index: 0,
                powerup_slot: PW_REDFLAG,
                item_index: ITEM_RED_FLAG,
            })
        );
        assert_eq!(m.carried_by(1), Some(0));
        assert!(
            !m.entity_states()
                .iter()
                .any(|(es, ..)| es.e_type == ET_ITEM)
        );

        // Voluntary drop -> cannot immediately re-pickup within cooldown, Axis defender returns it.
        assert_eq!(
            m.drop_carried_by(1, Some(Vec3::new(400.0, 0.0, 0.0)), 2_000, true),
            Some(0)
        );
        assert!(
            m.try_touch_carryable(1, EntityTeam::Allies, Vec3::new(400.0, 0.0, 0.0), 2_500)
                .is_none()
        );
        assert_eq!(
            m.try_touch_carryable(2, EntityTeam::Axis, Vec3::new(400.0, 0.0, 0.0), 2_600),
            Some(CarryableTouchResult::Returned { index: 0 })
        );
        assert_eq!(m.carryables()[0].state, CarryableState::AtHome);

        // Pick up again, drop on death, and let auto-return timeout expire.
        assert!(
            m.try_touch_carryable(1, EntityTeam::Allies, Vec3::new(200.0, 0.0, 0.0), 3_000)
                .is_some()
        );
        assert!(m.drop_carryable(0, Vec3::new(500.0, 0.0, 0.0), 4_000, None));
        assert!(m.tick_carryable_timeouts(13_999).is_empty());
        assert_eq!(m.tick_carryable_timeouts(14_000), vec![0]);
        assert_eq!(m.carryables()[0].state, CarryableState::AtHome);

        // Deliver 1st crate: count = 1/2, crate respawns at home, escape_bridge stays locked.
        assert!(
            m.try_touch_carryable(1, EntityTeam::Allies, Vec3::new(200.0, 0.0, 0.0), 15_000)
                .is_some()
        );
        assert_eq!(
            m.try_deliver_carryable(1, EntityTeam::Allies, Vec3::new(800.0, 0.0, 0.0)),
            Some(DeliveryResult {
                carryable_index: 0,
                zone_index: 0,
                zone_completed: false,
            })
        );
        assert_eq!(m.dropoff_zones()[0].delivered, 1);
        assert_eq!(m.carryables()[0].state, CarryableState::AtHome);
        assert!(!m.is_objective_complete("gold_delivery"));
        assert!(!m.can_build(1, EntityTeam::Allies));
        assert_eq!(
            m.win_objective_winner(&["gold_delivery".to_owned()], None),
            None
        );

        // Deliver 2nd crate: dropoff completes, crate is Captured, escape_bridge unlocks.
        assert!(
            m.try_touch_carryable(1, EntityTeam::Allies, Vec3::new(200.0, 0.0, 0.0), 16_000)
                .is_some()
        );
        assert_eq!(
            m.try_deliver_carryable(1, EntityTeam::Allies, Vec3::new(800.0, 0.0, 0.0)),
            Some(DeliveryResult {
                carryable_index: 0,
                zone_index: 0,
                zone_completed: true,
            })
        );
        assert!(m.is_objective_complete("gold_delivery"));
        assert_eq!(m.carryables()[0].state, CarryableState::Captured);
        assert!(m.can_build(1, EntityTeam::Allies));
        assert_eq!(
            m.win_objective_winner(&["gold_delivery".to_owned()], None),
            Some(EntityTeam::Allies)
        );
    }

    #[test]
    fn dropoff_zone_supports_inline_brush_bounds() {
        let ents = r#"
{ "classname" "egw_carryable" "objective_id" "docs" "team" "allies" "origin" "0 0 0" }
{ "classname" "egw_dropoff_zone" "objective_id" "docs" "team" "allies" "model" "*3" }
"#;
        let mut m = MapObjectives::from_entity_string(ents);
        m.resolve_dropoff_inline_bounds(|model| {
            (model == 3).then_some((Vec3::new(500.0, -50.0, 0.0), Vec3::new(600.0, 50.0, 100.0)))
        });
        assert_eq!(m.dropoff_zones()[0].center(), Vec3::new(550.0, 0.0, 50.0));
        assert!(
            m.try_touch_carryable(0, EntityTeam::Allies, Vec3::ZERO, 100)
                .is_some()
        );
        assert!(
            m.try_deliver_carryable(0, EntityTeam::Allies, Vec3::new(200.0, 0.0, 0.0))
                .is_none()
        );
        assert_eq!(
            m.try_deliver_carryable(0, EntityTeam::Allies, Vec3::new(550.0, 0.0, 32.0)),
            Some(DeliveryResult {
                carryable_index: 0,
                zone_index: 0,
                zone_completed: true,
            })
        );
        assert!(m.is_objective_complete("docs"));
    }
}
