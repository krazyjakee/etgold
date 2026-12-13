//! Core objective, cabinet, and territory-region view types for [`super::MapObjectives`].

pub use etgold_net::{CABINET_INFINITE_STOCK, NATIVE_CABINET_STATIC_STAND_DENSITY};
use glam::{Vec2, Vec3};

use crate::interest::EntityTeam;
use crate::territory::{
    CS_TERRITORY_LINKS_BASE, CS_TERRITORY_REGIONS_BASE, MAX_TERRITORY_LINK_SLOTS,
    MAX_TERRITORY_REGION_SLOTS, REGION_FLAG_CUT_OFF, decode_wire_regions,
};

/// Optional presentation overrides shared by native objective entity types.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ObjectiveHud {
    /// Short map and HUD label. Announcements keep the full name.
    pub label: Option<String>,
    /// None inherits the priority for this objective and viewer.
    pub primary: Option<bool>,
    /// Suppress just the projected badge.
    pub hide_marker: bool,
}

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
/// g_trigger.c:SP_trigger_heal `healrate` default: health given per second.
pub const DEFAULT_HEAL_RATE: i32 = 20;
/// g_trigger.c:SP_trigger_ammo `ammorate` default: magic-ammo clips given per second.
pub const DEFAULT_AMMO_RATE: i32 = 1;
/// g_trigger.c `HEALTH_REGENTIME`: a finite health pool regains one point this often.
pub const HEALTH_REGEN_MS: i32 = 10_000;
/// g_trigger.c `AMMO_REGENTIME`: a finite ammo pool regains one clip this often.
pub const AMMO_REGEN_MS: i32 = 60_000;
/// Largest accepted `healrate` / `ammorate`.
pub(super) const MAX_CABINET_RATE: i32 = 1_000;
/// Largest accepted `healtotal` / `ammototal`.
pub(super) const MAX_CABINET_TOTAL: i32 = 1_000_000;
/// `SP_misc_cabinet_health` / `SP_misc_cabinet_supply` solid box.
pub const CABINET_MINS: Vec3 = Vec3::new(-20.0, -20.0, 0.0);
/// See [`CABINET_MINS`].
pub const CABINET_MAXS: Vec3 = Vec3::new(20.0, 20.0, 60.0);
/// `constructible_chargebarreq` default (g_mover.c:SP_func_constructible): one full engineer
/// charge bar per complete build.
pub const DEFAULT_CHARGE_BAR_REQ: f32 = 1.0;
/// g_mover.c `CONSTRUCT_PREDECAY_TIME`: a partly built objective nobody worked on for this long
/// decays to nothing (`func_constructible_underconstructionthink`).
pub const CONSTRUCT_PREDECAY_TIME_MS: i32 = 30_000;

/// `entityState_t.density` marker on `ET_GENERAL` + `EF_FAKEBMODEL` collider entities: the box
/// `origin2..angles2` is rotated by the entity yaw (oriented box), for client prediction.
pub const ORIENTED_FAKEBMODEL_DENSITY: i32 = etgold_net::NATIVE_ORIENTED_BOX_DENSITY;

pub(super) const ET_GENERAL: i32 = 0;
pub(super) const EF_FAKEBMODEL: i32 = 0x0001_0000;
/// `STATE_UNDERCONSTRUCTION` (networked in `powerups`): blueprint construction shader.
pub(super) const STATE_UNDERCONSTRUCTION: i32 = 2;
/// `entityType_t::ET_CABINET_H`: health supply stand.
pub(super) const ET_CABINET_H: i32 = 51;
/// `entityType_t::ET_CABINET_A`: ammo supply stand.
pub(super) const ET_CABINET_A: i32 = 52;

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
    /// Optional native objective guidance.
    pub hud: super::ObjectiveHud,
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
    /// (`0` = none), mapped to `CS_MODELS` indices by [`super::MapObjectives::set_model_cs_indices`].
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

/// State change reported by [`super::MapObjectives`] for announcements and world updates.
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
    /// A player flipped a recapturable forward capture flag (`egw_capture_flag` /
    /// `team_WOLF_checkpoint`).
    CaptureFlagCaptured {
        /// Capture flag index.
        index: usize,
        /// Capturing player client slot.
        client_num: i32,
        /// New owning team.
        team: EntityTeam,
    },
    /// A forward capture flag permanently locked via `lock_on_objectives`.
    CaptureFlagLocked {
        /// Capture flag index.
        index: usize,
        /// Permanent owning team.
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

/// Display label of a playing team.
#[must_use]
pub const fn team_label(team: EntityTeam) -> &'static str {
    match team {
        EntityTeam::Axis => "Axis",
        EntityTeam::Allies => "Allies",
        EntityTeam::Neutral => "Nobody",
    }
}
