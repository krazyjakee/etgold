//! Uniform CSR spatial hash grid and tracked entity descriptors.

use std::collections::HashMap;
use std::collections::hash_map::Entry;

use etgold_net::EntityState;
use glam::Vec3;

/// Default uniform spatial hash grid cell edge length in Quake units.
pub const DEFAULT_CELL_SIZE: f32 = 512.0;

/// Default estimated wire footprint (bytes) for a single delta-compressed `entityState_t`.
const DEFAULT_ENTITY_WIRE_BYTES: usize = 32;

/// Minimum supported cell size for [`SpatialGrid`] to guard against degenerate inputs.
const MIN_CELL_SIZE: f32 = 16.0;

/// Maximum per-axis cell span before falling back to scanning populated grid cells directly.
const MAX_QUERY_CELL_SPAN: i32 = 32;

/// Clamp bound for spatial cell integer coordinates so extreme floats cannot saturate/wrap.
const MAX_CELL_COORD: f32 = 1_000_000.0;

/// Dense `O(1)` entity-number lookup table bound (`NATIVE_MAX_GENTITIES`).
const DENSE_ENTITY_LOOKUP_LIMIT: usize = 8192;

/// Team affiliation used to decide whether enemy line-of-sight occlusion hiding applies.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum EntityTeam {
    /// World props, objectives, spectators, or unassigned entities.
    #[default]
    Neutral,
    /// Axis team.
    Axis,
    /// Allied team.
    Allies,
}

impl EntityTeam {
    /// Returns `true` when `self` and `other` belong to opposing active teams (`Axis` vs `Allies`).
    #[must_use]
    pub const fn is_enemy_of(self, other: Self) -> bool {
        matches!(
            (self, other),
            (Self::Axis, Self::Allies) | (Self::Allies, Self::Axis)
        )
    }

    /// Convert [`EntityTeam`] into the shared Protocol 84 / territory wire team integer (`0/1/2`).
    #[must_use]
    pub const fn wire_id(self) -> u8 {
        match self {
            Self::Neutral => 0,
            Self::Axis => 1,
            Self::Allies => 2,
        }
    }
}

/// Server-tracked entity snapshot candidate with team, player/vehicle flags, local bounds, and
/// wire cost.
#[derive(Debug, Clone)]
pub struct TrackedEntity {
    /// Networked Protocol 84 entity state.
    pub state: EntityState,
    /// Team affiliation for enemy visibility filtering.
    pub team: EntityTeam,
    /// `true` if this entity represents a player client.
    pub is_player: bool,
    /// `true` if this entity represents a Native drivable vehicle (padded-bounds LOS filtering).
    pub is_vehicle: bool,
    /// Client entity numbers of externally exposed occupants seated in this vehicle (e.g. tank top
    /// MG gunner, transport truck rear-bed passengers) who must be replicated whenever this
    /// vehicle is visible to an observer. Stored inline (`([i32; 8], len)`) to avoid per-vehicle
    /// heap allocations on every tick.
    pub vehicle_exposed_occupants: ([i32; 8], u8),
    /// Local bounding box minimum in native Z-up Quake units.
    pub mins: Vec3,
    /// Local bounding box maximum in native Z-up Quake units.
    pub maxs: Vec3,
    /// Estimated delta-encoded byte size on the wire (defaults to ~32 bytes).
    pub estimated_wire_bytes: usize,
    /// When `Some(client_num)`, replicate this entity only to `client_num` (`SVF_SINGLECLIENT`,
    /// e.g. HQ voice-over events `EV_ARTYMESSAGE` / `EV_AIRSTRIKEMESSAGE`).
    pub single_client: Option<i32>,
    /// Always relevant regardless of distance (`SVF_BROADCAST`-like), e.g. the few static
    /// landmark models of map objectives (a radar dish seen across the valley). Enemy LOS
    /// filtering still applies to players and vehicles; this only bypasses the view radius.
    pub broadcast: bool,
    /// Keep short, synchronized mover trajectories eligible each snapshot.
    /// View distance, visibility and the packet budget still apply.
    pub full_rate: bool,
    /// `r.snapshotCallback` team secret (e.g. an unspotted armed landmine,
    /// `G_LandmineSnapshotCallback`): when `Some`, observers on the opposing team receive this
    /// entity only if their client number is listed.
    pub enemy_reveal: Option<Vec<i32>>,
}

impl TrackedEntity {
    /// Construct a [`TrackedEntity`] with the default estimated delta wire size (`32` bytes).
    #[must_use]
    pub const fn new(
        state: EntityState,
        team: EntityTeam,
        is_player: bool,
        mins: Vec3,
        maxs: Vec3,
    ) -> Self {
        Self {
            state,
            team,
            is_player,
            is_vehicle: false,
            vehicle_exposed_occupants: ([0; 8], 0),
            mins,
            maxs,
            estimated_wire_bytes: DEFAULT_ENTITY_WIRE_BYTES,
            single_client: None,
            broadcast: false,
            full_rate: false,
            enemy_reveal: None,
        }
    }

    /// Replicate this entity to every observer regardless of view distance.
    #[must_use]
    pub const fn with_broadcast(mut self) -> Self {
        self.broadcast = true;
        self
    }

    /// Restrict replication of this entity to `client_num` (`SVF_SINGLECLIENT`).
    #[must_use]
    pub const fn with_single_client(mut self, client_num: i32) -> Self {
        self.single_client = Some(client_num);
        self
    }

    /// Hide this entity from the opposing team except for the `reveal_to` client numbers
    /// (`G_LandmineSnapshotCallback`).
    #[must_use]
    pub fn with_enemy_secret(mut self, reveal_to: Vec<i32>) -> Self {
        self.enemy_reveal = Some(reveal_to);
        self
    }

    /// Mark this entity as a drivable vehicle with the list of currently exposed occupant client
    /// entity numbers (replicated whenever the vehicle passes LOS filtering).
    #[must_use]
    pub fn with_vehicle(mut self, exposed_occupants: impl IntoIterator<Item = i32>) -> Self {
        self.is_vehicle = true;
        let mut buf = [0i32; 8];
        let mut len = 0u8;
        for occ in exposed_occupants {
            if (len as usize) >= buf.len() {
                break;
            }
            buf[len as usize] = occ;
            len += 1;
        }
        self.vehicle_exposed_occupants = (buf, len);
        self
    }

    /// Active slice of externally exposed vehicle occupant client entity numbers.
    #[inline]
    #[must_use]
    pub fn exposed_occupants(&self) -> &[i32] {
        let len = usize::from(self.vehicle_exposed_occupants.1).min(8);
        &self.vehicle_exposed_occupants.0[..len]
    }

    /// Canonical world-space Z-up origin for this entity (`pos.tr_base`, falling back to `origin`).
    #[must_use]
    pub fn world_origin(&self) -> Vec3 {
        let base = self.state.pos.tr_base;
        if base != Vec3::ZERO {
            base
        } else {
            self.state.origin
        }
    }

    /// Linear world velocity from `pos.tr_delta` (zero if non-finite).
    #[inline]
    pub(super) fn world_velocity(&self) -> Vec3 {
        let vel = self.state.pos.tr_delta;
        if vel.is_finite() { vel } else { Vec3::ZERO }
    }
}

/// Optional third-person chase camera viewpoint for an observer (e.g. a tank driver).
///
/// Evaluated alongside [`ObserverView::eye_origin`] without feeding into the symmetric eye-to-eye
/// cache so third-person drivers see enemies visible over walls/crests while enemies on foot
/// never gain reverse sightlines through the elevated camera.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ObserverChaseCamera {
    /// Wall-clamped world-space Z-up chase camera eye origin.
    pub eye_origin: Vec3,
    /// Optional wall-clamped pivot anchor above the hull (`pivot` of the chase arm) so arm
    /// pull-in/ease-out and rapid mouse orbits over low cover avoid pop-in.
    pub pivot_origin: Option<Vec3>,
}

/// Per-client observer parameters used to cull, filter, and budget snapshot entities.
#[derive(Debug, Clone, Copy)]
pub struct ObserverView {
    /// Observer client/entity slot number (excluded from its own packet entities).
    pub client_num: i32,
    /// Primary observer eye position in native Z-up Quake units (character eye or 1P seat eye).
    pub eye_origin: Vec3,
    /// Optional third-person chase camera viewpoint (e.g. tank driver chase cam).
    pub chase_camera: Option<ObserverChaseCamera>,
    /// Observer linear velocity in native Z-up Quake units/second.
    pub velocity: Vec3,
    /// Observer team affiliation.
    pub team: EntityTeam,
    /// Maximum view/interest radius in Quake units.
    pub view_distance: f32,
    /// Maximum aggregate entity payload budget in bytes (aiming for a single MTU packet).
    pub byte_budget: usize,
}

/// Uniform 3D spatial grid storing entities in a flat CSR (Compressed Sparse Row) layout with
/// reusable backing storage (zero per-tick cell `Vec` allocations) and an `O(1)`
/// `entity_num -> slice_index` lookup table.
#[derive(Debug, Clone)]
pub struct SpatialGrid {
    cell_size: f32,
    inv_cell_size: f32,
    cell_lookup: HashMap<(i32, i32, i32), u32>,
    active_cells: Vec<((i32, i32, i32), u32, u32)>,
    entity_cell_slots: Vec<u32>,
    cell_cursors: Vec<u32>,
    entries: Vec<(usize, Vec3)>,
    entity_num_to_idx: Vec<u32>,
    touched_dense_slots: Vec<u16>,
    overflow_entity_num_to_idx: HashMap<i32, usize>,
    broadcast_indices: Vec<usize>,
    entity_count: usize,
}

impl Default for SpatialGrid {
    fn default() -> Self {
        Self::new(DEFAULT_CELL_SIZE)
    }
}

impl SpatialGrid {
    /// Construct an empty [`SpatialGrid`] with the given `cell_size` (sanitized against invalid
    /// values).
    #[must_use]
    pub fn new(cell_size: f32) -> Self {
        let valid_size = if cell_size.is_finite() && cell_size > 0.0 {
            cell_size.max(MIN_CELL_SIZE)
        } else {
            DEFAULT_CELL_SIZE
        };
        Self {
            cell_size: valid_size,
            inv_cell_size: 1.0 / valid_size,
            cell_lookup: HashMap::new(),
            active_cells: Vec::new(),
            entity_cell_slots: Vec::new(),
            cell_cursors: Vec::new(),
            entries: Vec::new(),
            entity_num_to_idx: Vec::new(),
            touched_dense_slots: Vec::new(),
            overflow_entity_num_to_idx: HashMap::new(),
            broadcast_indices: Vec::new(),
            entity_count: 0,
        }
    }

    /// Effective cell size in Quake units.
    #[must_use]
    pub const fn cell_size(&self) -> f32 {
        self.cell_size
    }

    /// Number of valid entities currently indexed in the grid.
    #[must_use]
    pub const fn len(&self) -> usize {
        self.entity_count
    }

    /// Returns `true` if no entities are currently indexed.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.entity_count == 0
    }

    /// Indices into the `entities` slice passed to the most recent [`Self::rebuild`] call for
    /// entities marked with `broadcast = true`.
    #[inline]
    #[must_use]
    pub fn broadcast_indices(&self) -> &[usize] {
        &self.broadcast_indices
    }

    /// `O(1)` lookup returning the slice index into the `entities` slice passed to the most recent
    /// [`Self::rebuild`] call for `entity_num`, or `None` if absent.
    #[inline]
    #[must_use]
    pub fn entity_index(&self, entity_num: i32) -> Option<usize> {
        if let Ok(slot) = usize::try_from(entity_num)
            && slot < DENSE_ENTITY_LOOKUP_LIMIT
        {
            let idx = self.entity_num_to_idx.get(slot).copied()?;
            return (idx != u32::MAX).then_some(idx as usize);
        }
        self.overflow_entity_num_to_idx.get(&entity_num).copied()
    }

    #[inline]
    fn cell_coord(&self, point: Vec3) -> Option<(i32, i32, i32)> {
        if !point.is_finite() {
            return None;
        }
        let cx = (point.x * self.inv_cell_size)
            .floor()
            .clamp(-MAX_CELL_COORD, MAX_CELL_COORD) as i32;
        let cy = (point.y * self.inv_cell_size)
            .floor()
            .clamp(-MAX_CELL_COORD, MAX_CELL_COORD) as i32;
        let cz = (point.z * self.inv_cell_size)
            .floor()
            .clamp(-MAX_CELL_COORD, MAX_CELL_COORD) as i32;
        Some((cx, cy, cz))
    }

    /// Clear and rebuild the flat CSR spatial grid and `O(1)` entity lookup table from `entities`
    /// in `O(n)` time, reusing all existing heap allocations across ticks.
    ///
    /// Entities with non-finite coordinates are safely skipped from spatial buckets while still
    /// keeping the grid valid.
    pub fn rebuild(&mut self, entities: &[TrackedEntity]) {
        self.cell_lookup.clear();
        self.active_cells.clear();
        self.entity_cell_slots.clear();
        self.cell_cursors.clear();
        self.entries.clear();
        for &slot in &self.touched_dense_slots {
            self.entity_num_to_idx[usize::from(slot)] = u32::MAX;
        }
        self.touched_dense_slots.clear();
        self.overflow_entity_num_to_idx.clear();
        self.broadcast_indices.clear();
        self.entity_count = 0;

        self.entity_cell_slots.reserve(entities.len());

        // Pass 1: count entities per active cell and populate O(1) entity_num -> idx lookup.
        for (idx, entity) in entities.iter().enumerate() {
            if entity.broadcast {
                self.broadcast_indices.push(idx);
            }
            let num = entity.state.number;
            if let Ok(slot) = usize::try_from(num)
                && slot < DENSE_ENTITY_LOOKUP_LIMIT
            {
                if self.entity_num_to_idx.len() <= slot {
                    self.entity_num_to_idx.resize(slot + 1, u32::MAX);
                }
                if self.entity_num_to_idx[slot] == u32::MAX {
                    self.touched_dense_slots.push(slot as u16);
                }
                self.entity_num_to_idx[slot] = idx as u32;
            } else {
                self.overflow_entity_num_to_idx.insert(num, idx);
            }

            let origin = entity.world_origin();
            if let Some(coord) = self.cell_coord(origin) {
                let cell_slot = match self.cell_lookup.entry(coord) {
                    Entry::Occupied(occ) => {
                        let s = *occ.get();
                        self.active_cells[s as usize].2 += 1;
                        s
                    }
                    Entry::Vacant(vac) => {
                        let s = self.active_cells.len() as u32;
                        vac.insert(s);
                        self.active_cells.push((coord, 0, 1));
                        s
                    }
                };
                self.entity_cell_slots.push(cell_slot);
                self.entity_count += 1;
            } else {
                self.entity_cell_slots.push(u32::MAX);
            }
        }

        // Pass 2: prefix-sum active cell counts into CSR offsets.
        let mut offset = 0u32;
        self.cell_cursors.reserve(self.active_cells.len());
        for cell in &mut self.active_cells {
            cell.1 = offset;
            self.cell_cursors.push(offset);
            offset += cell.2;
        }
        self.entries.resize(offset as usize, (0, Vec3::ZERO));

        // Pass 3: counting-sort scatter into contiguous CSR `entries`.
        for (idx, &cell_slot) in self.entity_cell_slots.iter().enumerate() {
            if cell_slot == u32::MAX {
                continue;
            }
            let cursor = &mut self.cell_cursors[cell_slot as usize];
            self.entries[*cursor as usize] = (idx, entities[idx].world_origin());
            *cursor += 1;
        }
    }

    #[inline]
    fn cell_slice(&self, start: u32, count: u32) -> &[(usize, Vec3)] {
        let s = start as usize;
        let e = s + count as usize;
        &self.entries[s..e]
    }

    /// Populate `out` with entity indices within Euclidean `radius` of `origin` in deterministic
    /// ascending index order.
    pub fn query_radius(&self, origin: Vec3, radius: f32, out: &mut Vec<usize>) {
        out.clear();
        if !origin.is_finite()
            || !radius.is_finite()
            || radius < 0.0
            || self.active_cells.is_empty()
        {
            return;
        }

        let clamped_radius = radius.min(MAX_CELL_COORD * self.cell_size);
        let radius_sq = f64::from(clamped_radius) * f64::from(clamped_radius);
        let ext = Vec3::splat(clamped_radius);
        let Some(min_cell) = self.cell_coord(origin - ext) else {
            return;
        };
        let Some(max_cell) = self.cell_coord(origin + ext) else {
            return;
        };

        let dx = i64::from(max_cell.0) - i64::from(min_cell.0) + 1;
        let dy = i64::from(max_cell.1) - i64::from(min_cell.1) + 1;
        let dz = i64::from(max_cell.2) - i64::from(min_cell.2) + 1;
        let max_span = i64::from(MAX_QUERY_CELL_SPAN);
        let cell_volume = dx.saturating_mul(dy).saturating_mul(dz);
        let scan_limit = (self.active_cells.len() as i64).saturating_mul(2).max(64);

        if dx <= max_span && dy <= max_span && dz <= max_span && cell_volume <= scan_limit {
            for cx in min_cell.0..=max_cell.0 {
                for cy in min_cell.1..=max_cell.1 {
                    for cz in min_cell.2..=max_cell.2 {
                        if let Some(&slot) = self.cell_lookup.get(&(cx, cy, cz)) {
                            let (_, start, count) = self.active_cells[slot as usize];
                            collect_within_radius(
                                self.cell_slice(start, count),
                                origin,
                                radius_sq,
                                out,
                            );
                        }
                    }
                }
            }
        } else {
            for &((cx, cy, cz), start, count) in &self.active_cells {
                if cx >= min_cell.0
                    && cx <= max_cell.0
                    && cy >= min_cell.1
                    && cy <= max_cell.1
                    && cz >= min_cell.2
                    && cz <= max_cell.2
                {
                    collect_within_radius(self.cell_slice(start, count), origin, radius_sq, out);
                }
            }
        }

        out.sort_unstable();
    }
}

fn collect_within_radius(
    bucket: &[(usize, Vec3)],
    origin: Vec3,
    radius_sq: f64,
    out: &mut Vec<usize>,
) {
    for &(idx, pos) in bucket {
        let dx = f64::from(pos.x) - f64::from(origin.x);
        let dy = f64::from(pos.y) - f64::from(origin.y);
        let dz = f64::from(pos.z) - f64::from(origin.z);
        if dx * dx + dy * dy + dz * dz <= radius_sq {
            out.push(idx);
        }
    }
}
