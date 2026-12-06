//! Protocol 84 / `EtGoldNative` reserved configstring wire encoding and `.egw` conversion.

use etgold_bsp::{EgwTerritoryRegion, MAX_EGW_TERRITORIES};
use etgold_net::territory::REGION_EXT_FLAG_INACTIVE;
use glam::Vec3;

use super::engine::TerritoryEngine;
use super::types::{TerritoryRegionDef, TerritoryRegionState};
use super::{
    CS_TERRITORY_CAPPOINTS_BASE, CS_TERRITORY_LINKS_BASE, CS_TERRITORY_META,
    CS_TERRITORY_REGIONS_BASE, MAX_TERRITORY_CAPPOINT_SLOTS, MAX_TERRITORY_CONFIGSTRING_BYTES,
    MAX_TERRITORY_LINK_SLOTS, MAX_TERRITORY_REGION_SLOTS, REGION_FLAG_ATTACKABLE_ALLIES,
    REGION_FLAG_ATTACKABLE_AXIS, REGION_FLAG_CONTESTED, REGION_FLAG_CUT_OFF,
    REGION_FLAG_FORWARD_SPAWN, REGION_FLAG_HQ_ALLIES, REGION_FLAG_HQ_AXIS, REGION_FLAG_RALLY_POINT,
    TERRITORY_WIRE_VERSION, TerritoryMode,
};
use crate::interest::EntityTeam;

/// Default minimum interval (ms) between smooth capture-progress / ticket-bleed configstring
/// flushes (~4 Hz) when no discrete territory event occurred.
pub const DEFAULT_TERRITORY_SMOOTH_CONFIGSTRING_INTERVAL_MS: i32 = 250;

impl TerritoryEngine {
    /// Mark the current [`Self::revision`] as already encoded at `server_time_ms` (e.g. after an
    /// explicit map-load call to [`Self::encode_configstrings`]).
    pub fn mark_configstrings_encoded(&mut self, server_time_ms: i32) {
        self.last_encoded_revision = self.revision;
        self.last_encoded_ms = Some(server_time_ms);
        self.discrete_dirty = false;
        self.smooth_dirty = false;
    }

    /// Encode territory configstrings only when territory state changed since the previous encode:
    /// - Discrete transitions (ownership flips, contested/supply/forward-spawn/rally/win changes,
    ///   capture-rate changes) flush **immediately**.
    /// - Smooth ticks (capture progress percentage, Conquest ticket bleed, dominance hold %) are
    ///   throttled to `min_smooth_interval_ms`.
    /// - Steady idle ticks return `None` with zero `String` allocations.
    #[must_use]
    pub fn encode_configstrings_if_dirty(
        &mut self,
        server_time_ms: i32,
        min_smooth_interval_ms: i32,
    ) -> Option<Vec<(u16, String)>> {
        if self.last_encoded_revision == self.revision && !self.discrete_dirty && !self.smooth_dirty
        {
            return None;
        }
        let force_immediate = self.last_encoded_revision == 0 || self.discrete_dirty;
        if !force_immediate {
            let min_interval = min_smooth_interval_ms.max(0);
            if let Some(prev_ms) = self.last_encoded_ms
                && server_time_ms.saturating_sub(prev_ms) < min_interval
            {
                return None;
            }
        }
        let encoded = self.encode_configstrings(server_time_ms);
        self.mark_configstrings_encoded(server_time_ms);
        Some(encoded)
    }

    /// Encode the full territory state into deterministic Protocol 84 / `EtGoldNative` reserved
    /// configstrings (`943..960`).
    ///
    /// Unused slots in the reserved range are emitted as empty strings `""` so incremental
    /// configstring updates cleanly clear stale chunks on map transitions or shrinking lists.
    #[must_use]
    pub fn encode_configstrings(&self, _server_time_ms: i32) -> Vec<(u16, String)> {
        let mut out = Vec::with_capacity(
            1 + MAX_TERRITORY_REGION_SLOTS
                + MAX_TERRITORY_LINK_SLOTS
                + MAX_TERRITORY_CAPPOINT_SLOTS,
        );

        let active_front = self
            .active_front_index()
            .and_then(|idx| i32::try_from(idx).ok())
            .unwrap_or(-1);
        let winner_code = self
            .outcome
            .and_then(|o| o.winner)
            .map(EntityTeam::wire_id)
            .unwrap_or(0);
        let hold_pct = self.dominance_hold_pct();
        let (hold_duration_ms, hold_needed) = self.dominance_hold_wire();

        // `hd` (hold duration ms) and `hn` (non-HQ regions needed) drive the client's dominance
        // countdown and announcer; older clients ignore unknown keys.
        let meta = format!(
            "v={};m={};rc={};lc={};at={};lt={};as={};ls={};af={};w={};wh={}:{};hd={};hn={}",
            TERRITORY_WIRE_VERSION,
            self.mode.wire_id(),
            self.regions.len(),
            self.links.len(),
            self.axis_tickets(),
            self.allies_tickets(),
            self.axis_score,
            self.allies_score,
            active_front,
            winner_code,
            self.dominance_hold_team.wire_id(),
            hold_pct,
            hold_duration_ms,
            hold_needed,
        );
        out.push((CS_TERRITORY_META, meta));

        let region_records: Vec<String> = self
            .regions
            .iter()
            .map(|r| self.encode_region_record(r))
            .collect();
        let region_chunks = pack_delimited_chunks(
            &region_records,
            '|',
            MAX_TERRITORY_REGION_SLOTS,
            MAX_TERRITORY_CONFIGSTRING_BYTES,
        );
        for (slot, payload) in region_chunks.into_iter().enumerate() {
            out.push((CS_TERRITORY_REGIONS_BASE + slot as u16, payload));
        }

        let link_records: Vec<String> = self
            .links
            .iter()
            .map(|&(a, b)| format!("{a}-{b}"))
            .collect();
        let link_chunks = pack_delimited_chunks(
            &link_records,
            ',',
            MAX_TERRITORY_LINK_SLOTS,
            MAX_TERRITORY_CONFIGSTRING_BYTES,
        );
        for (slot, payload) in link_chunks.into_iter().enumerate() {
            out.push((CS_TERRITORY_LINKS_BASE + slot as u16, payload));
        }

        let mut cap_records = Vec::new();
        for region in &self.regions {
            for pt in &region.capture_points {
                let rate10 = encode_rate10(pt.rate_pct_per_sec);
                let stamp = pt.last_update_ms;
                cap_records.push(format!(
                    "{},{},{},{},{},{},{},{},{},{},{},{}",
                    region.index,
                    pt.point_index,
                    sanitize_wire_field(&pt.name, 16),
                    pt.owner.wire_id(),
                    pt.capturing_team.wire_id(),
                    pt.progress_pct(),
                    rate10,
                    stamp,
                    pt.origin.x.round() as i32,
                    pt.origin.y.round() as i32,
                    pt.origin.z.round() as i32,
                    pt.capture_radius.round().clamp(1.0, f32::from(u16::MAX)) as u16,
                ));
            }
        }
        let cap_chunks = pack_delimited_chunks(
            &cap_records,
            '|',
            MAX_TERRITORY_CAPPOINT_SLOTS,
            MAX_TERRITORY_CONFIGSTRING_BYTES,
        );
        for (slot, payload) in cap_chunks.into_iter().enumerate() {
            out.push((CS_TERRITORY_CAPPOINTS_BASE + slot as u16, payload));
        }

        out
    }

    fn encode_region_record(&self, region: &TerritoryRegionState) -> String {
        let mut flags = 0u8;
        if region.hq_team == Some(EntityTeam::Axis) {
            flags |= REGION_FLAG_HQ_AXIS;
        }
        if region.hq_team == Some(EntityTeam::Allies) {
            flags |= REGION_FLAG_HQ_ALLIES;
        }
        if region.owner != EntityTeam::Neutral && !region.supplied {
            flags |= REGION_FLAG_CUT_OFF;
        }
        if region.contested {
            flags |= REGION_FLAG_CONTESTED;
        }
        if self
            .forward_spawns
            .values()
            .any(|fs| fs.constructed && fs.region_idx == region.index)
        {
            flags |= REGION_FLAG_FORWARD_SPAWN;
        }
        if self
            .rally_points
            .values()
            .any(|r| !r.enemy_blocked && r.region_idx == Some(region.index))
        {
            flags |= REGION_FLAG_RALLY_POINT;
        }
        if self.can_team_capture_region(EntityTeam::Axis, region.index) {
            flags |= REGION_FLAG_ATTACKABLE_AXIS;
        }
        if self.can_team_capture_region(EntityTeam::Allies, region.index) {
            flags |= REGION_FLAG_ATTACKABLE_ALLIES;
        }

        let (cap_team, progress_pct) = region.summary_progress();
        let center = region.center();
        let half = region.half_extents_xy();
        let (pa, pl, pt) = region.point_ownership_counts();
        let ext_flags = if region.active {
            0
        } else {
            REGION_EXT_FLAG_INACTIVE
        };

        format!(
            "{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{}",
            region.index,
            sanitize_wire_field(&region.id, 32),
            sanitize_wire_field(&region.name, 40),
            region.owner.wire_id(),
            cap_team.wire_id(),
            progress_pct,
            flags,
            center.x.round() as i32,
            center.y.round() as i32,
            center.z.round() as i32,
            half[0].round() as i32,
            half[1].round() as i32,
            pa,
            pl,
            pt,
            ext_flags,
        )
    }
}

#[inline]
pub(super) fn encode_rate10(rate_pct_per_sec: f32) -> i16 {
    (rate_pct_per_sec * 10.0)
        .round()
        .clamp(f32::from(i16::MIN), f32::from(i16::MAX)) as i16
}

/// Convert [`EntityTeam`] into the shared Protocol 84 / territory wire team integer (`0/1/2`).
#[must_use]
pub const fn team_to_wire(team: EntityTeam) -> u8 {
    team.wire_id()
}

/// Decode a wire team integer (`0/1/2`) back into [`EntityTeam`].
#[must_use]
pub const fn team_from_wire(code: u8) -> EntityTeam {
    match code {
        1 => EntityTeam::Axis,
        2 => EntityTeam::Allies,
        _ => EntityTeam::Neutral,
    }
}

/// Region ownership as seen on the territory wire (decoded from [`CS_TERRITORY_REGIONS_BASE`]),
/// for game hosts that only see configstrings (vehicle pads, objectives).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TerritoryWireRegion {
    /// Region identifier (`region_id`, sanitized to 32 chars).
    pub id: String,
    /// Current owner.
    pub owner: EntityTeam,
    /// `false` when disabled by the small-population layout ([`REGION_EXT_FLAG_INACTIVE`]).
    pub active: bool,
}

/// Decode region ids, owners and active flags from the territory region configstrings.
///
/// `get_configstring` is queried for `CS_TERRITORY_REGIONS_BASE..+MAX_TERRITORY_REGION_SLOTS`.
/// Malformed records are skipped; `out` is cleared first and holds at most
/// [`MAX_EGW_TERRITORIES`] entries.
pub fn decode_wire_regions(
    mut get_configstring: impl FnMut(u16) -> String,
    out: &mut Vec<TerritoryWireRegion>,
) {
    out.clear();
    for slot in 0..MAX_TERRITORY_REGION_SLOTS {
        let raw = get_configstring(CS_TERRITORY_REGIONS_BASE + slot as u16);
        for record in raw.split('|') {
            if out.len() >= MAX_EGW_TERRITORIES {
                return;
            }
            let mut parts = record.split(',');
            let (Some(_index), Some(id), Some(_name), Some(owner)) =
                (parts.next(), parts.next(), parts.next(), parts.next())
            else {
                continue;
            };
            let id = id.trim();
            let Ok(owner) = owner.trim().parse::<u8>() else {
                continue;
            };
            if id.is_empty() {
                continue;
            }
            // Fields 5..=15 are legacy; field 16 (optional) carries the extended flags.
            let ext = parts
                .nth(11)
                .and_then(|s| s.trim().parse::<u8>().ok())
                .unwrap_or(0);
            out.push(TerritoryWireRegion {
                id: id.to_owned(),
                owner: team_from_wire(owner),
                active: ext & REGION_EXT_FLAG_INACTIVE == 0,
            });
        }
    }
}

fn sanitize_wire_field(raw: &str, max_chars: usize) -> String {
    raw.chars()
        .filter(|c| !matches!(c, ',' | '|' | ';' | '"' | '\\' | '\r' | '\n') && !c.is_control())
        .take(max_chars)
        .collect()
}

fn pack_delimited_chunks(
    records: &[String],
    sep: char,
    slot_count: usize,
    max_bytes_per_slot: usize,
) -> Vec<String> {
    let mut slots = vec![String::new(); slot_count];
    if slot_count == 0 {
        return slots;
    }
    let mut slot_idx = 0usize;
    for rec in records {
        if rec.len() > max_bytes_per_slot {
            continue;
        }
        let needed = if slots[slot_idx].is_empty() {
            rec.len()
        } else {
            rec.len() + 1
        };
        if slots[slot_idx].len() + needed > max_bytes_per_slot {
            slot_idx += 1;
            if slot_idx >= slot_count {
                break;
            }
        }
        if !slots[slot_idx].is_empty() {
            slots[slot_idx].push(sep);
        }
        slots[slot_idx].push_str(rec);
    }
    slots
}

pub(super) fn parse_hq_team_opt(raw: Option<&str>) -> Option<EntityTeam> {
    let s = raw?.trim();
    if s.eq_ignore_ascii_case("axis") {
        Some(EntityTeam::Axis)
    } else if s.eq_ignore_ascii_case("allies") {
        Some(EntityTeam::Allies)
    } else {
        None
    }
}

/// Decoded header metadata from [`CS_TERRITORY_META`] for server/tool verification and tests.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TerritoryWireMeta {
    /// Wire schema version (must equal [`TERRITORY_WIRE_VERSION`]).
    pub version: u8,
    /// Active territory mode preset.
    pub mode: TerritoryMode,
    /// Declared region count.
    pub region_count: usize,
    /// Declared undirected link count.
    pub link_count: usize,
    /// Axis Conquest tickets.
    pub axis_tickets: u32,
    /// Allies Conquest tickets.
    pub allies_tickets: u32,
    /// Axis match score.
    pub axis_score: u32,
    /// Allies match score.
    pub allies_score: u32,
    /// Active Frontline sector index (`None` when `-1`).
    pub active_front: Option<usize>,
    /// Winning team (`None` while match is active or tied).
    pub winner: Option<EntityTeam>,
    /// Dominance hold team (`EntityTeam::Neutral` if none).
    pub hold_team: EntityTeam,
    /// Dominance hold progress (`0..=100`).
    pub hold_pct: u8,
    /// Dominance hold duration (`hd`, ms; `0` = unknown / disabled).
    pub hold_duration_ms: i32,
    /// Non-HQ regions needed to start the dominance hold (`hn`; `0` = unknown / disabled).
    pub hold_regions_needed: usize,
}

/// Parse a [`CS_TERRITORY_META`] payload string back into [`TerritoryWireMeta`].
#[must_use]
pub fn parse_territory_meta_wire(raw: &str) -> Option<TerritoryWireMeta> {
    let mut version = 0u8;
    let mut mode = None;
    let mut region_count = 0usize;
    let mut link_count = 0usize;
    let mut axis_tickets = 0u32;
    let mut allies_tickets = 0u32;
    let mut axis_score = 0u32;
    let mut allies_score = 0u32;
    let mut active_front = None;
    let mut winner = None;
    let mut hold_team = EntityTeam::Neutral;
    let mut hold_pct = 0u8;
    let mut hold_duration_ms = 0i32;
    let mut hold_regions_needed = 0usize;

    for pair in raw.split(';') {
        let Some((k, v)) = pair.split_once('=') else {
            continue;
        };
        match k {
            "v" => version = v.parse().ok()?,
            "m" => mode = TerritoryMode::from_wire_id(v.parse().ok()?),
            "rc" => region_count = v.parse().ok()?,
            "lc" => link_count = v.parse().ok()?,
            "at" => axis_tickets = v.parse().ok()?,
            "lt" => allies_tickets = v.parse().ok()?,
            "as" => axis_score = v.parse().ok()?,
            "ls" => allies_score = v.parse().ok()?,
            "af" => {
                let idx: i32 = v.parse().ok()?;
                active_front = usize::try_from(idx).ok();
            }
            "w" => {
                let team = team_from_wire(v.parse().ok()?);
                winner = (team != EntityTeam::Neutral).then_some(team);
            }
            "wh" => {
                if let Some((t_str, p_str)) = v.split_once(':') {
                    hold_team = team_from_wire(t_str.parse().ok()?);
                    hold_pct = p_str.parse::<u8>().ok()?.min(100);
                }
            }
            "hd" => hold_duration_ms = v.parse::<i32>().ok()?.max(0),
            "hn" => hold_regions_needed = v.parse().ok()?,
            _ => {}
        }
    }

    if version != TERRITORY_WIRE_VERSION {
        return None;
    }

    Some(TerritoryWireMeta {
        version,
        mode: mode?,
        region_count,
        link_count,
        axis_tickets,
        allies_tickets,
        axis_score,
        allies_score,
        active_front,
        winner,
        hold_team,
        hold_pct,
        hold_duration_ms,
        hold_regions_needed,
    })
}

/// Helper to build a [`TerritoryRegionDef`] directly from an [`EgwTerritoryRegion`].
#[must_use]
pub fn region_def_from_egw(region: &EgwTerritoryRegion) -> TerritoryRegionDef {
    let hq_team = parse_hq_team_opt(region.is_hq_team.as_deref());
    TerritoryRegionDef {
        id: region.id.clone(),
        name: region.name.clone(),
        mins: Vec3::from_array(region.mins),
        maxs: Vec3::from_array(region.maxs),
        hq_team,
        initial_owner: hq_team.unwrap_or(EntityTeam::Neutral),
        capture_points: Vec::new(),
        spawns: Vec::new(),
    }
}
