use glam::Vec3;

use super::types::{CapturePointView, FireteamRallyStatus, TerritoryLinkView, TerritoryRegionView};
use super::{
    REGION_EXT_FLAG_INACTIVE, REGION_FLAG_ATTACKABLE_ALLIES, REGION_FLAG_ATTACKABLE_AXIS,
    REGION_FLAG_CONTESTED, REGION_FLAG_CUT_OFF, REGION_FLAG_FORWARD_SPAWN, REGION_FLAG_HQ_ALLIES,
    REGION_FLAG_HQ_AXIS, REGION_FLAG_RALLY_POINT, TERRITORY_WIRE_VERSION, TerritoryPreset,
};
use crate::classes::Team;

/// Hard upper bound on decoded regions to protect the client against untrusted server payloads.
pub(super) const MAX_DECODED_REGIONS: usize = 128;
/// Hard upper bound on decoded adjacency links.
pub(super) const MAX_DECODED_LINKS: usize = 1024;
/// Hard upper bound on decoded capture points.
pub(super) const MAX_DECODED_CAPPOINTS: usize = 256;
/// Upper bound on a decoded dominance hold duration (1 hour).
const MAX_DECODED_HOLD_DURATION_MS: i32 = 3_600_000;

pub(super) struct ParsedTerritoryMeta {
    pub(super) mode: TerritoryPreset,
    pub(super) declared_region_count: usize,
    pub(super) declared_link_count: usize,
    pub(super) axis_tickets: u32,
    pub(super) allies_tickets: u32,
    pub(super) axis_score: u32,
    pub(super) allies_score: u32,
    pub(super) active_front_index: Option<usize>,
    pub(super) winner: Option<Team>,
    pub(super) hold_team: Option<Team>,
    pub(super) hold_progress_pct: u8,
    /// Dominance hold duration (`hd`, ms; `0` = unknown / disabled).
    pub(super) hold_duration_ms: i32,
    /// Non-HQ regions needed to start the dominance hold (`hn`; `0` = unknown / disabled).
    pub(super) hold_regions_needed: usize,
    pub(super) rally_status: Option<FireteamRallyStatus>,
}

pub(super) fn parse_meta_configstring(
    value: &str,
    prev_rally_status: Option<FireteamRallyStatus>,
) -> Option<ParsedTerritoryMeta> {
    let mut version = 0u8;
    let mut mode = None;
    let mut rc = 0usize;
    let mut lc = 0usize;
    let mut at = 0u32;
    let mut lt = 0u32;
    let mut a_score = 0u32;
    let mut l_score = 0u32;
    let mut af = None;
    let mut winner = None;
    let mut hold_team = None;
    let mut hold_pct = 0u8;
    let mut hold_duration_ms = 0i32;
    let mut hold_needed = 0usize;
    let mut rally_status = prev_rally_status;

    for pair in value.split(';') {
        let Some((k, v)) = pair.split_once('=') else {
            continue;
        };
        match k {
            "v" => version = v.parse().unwrap_or(0),
            "m" => mode = v.parse::<u8>().ok().and_then(TerritoryPreset::from_wire_id),
            "rc" => rc = v.parse::<usize>().unwrap_or(0).min(MAX_DECODED_REGIONS),
            "lc" => lc = v.parse::<usize>().unwrap_or(0).min(MAX_DECODED_LINKS),
            "at" => at = v.parse().unwrap_or(0),
            "lt" => lt = v.parse().unwrap_or(0),
            "as" => a_score = v.parse().unwrap_or(0),
            "ls" => l_score = v.parse().unwrap_or(0),
            "af" => {
                if let Ok(idx) = v.parse::<i32>() {
                    af = usize::try_from(idx)
                        .ok()
                        .filter(|&i| i < MAX_DECODED_REGIONS);
                }
            }
            "w" => {
                winner = v.parse::<u8>().ok().and_then(wire_to_active_team);
            }
            "wh" => {
                if let Some((t_str, p_str)) = v.split_once(':') {
                    hold_team = t_str.parse::<u8>().ok().and_then(wire_to_active_team);
                    hold_pct = p_str.parse::<u8>().unwrap_or(0).min(100);
                }
            }
            "hd" => {
                hold_duration_ms = v
                    .parse::<i32>()
                    .unwrap_or(0)
                    .clamp(0, MAX_DECODED_HOLD_DURATION_MS);
            }
            "hn" => hold_needed = v.parse::<usize>().unwrap_or(0).min(MAX_DECODED_REGIONS),
            "rl" => {
                rally_status = parse_rally_status_token(v);
            }
            _ => {}
        }
    }

    if version != TERRITORY_WIRE_VERSION {
        return None;
    }
    let mode = mode?;
    Some(ParsedTerritoryMeta {
        mode,
        declared_region_count: rc,
        declared_link_count: lc,
        axis_tickets: at,
        allies_tickets: lt,
        axis_score: a_score,
        allies_score: l_score,
        active_front_index: af,
        winner,
        hold_team,
        hold_progress_pct: hold_pct,
        hold_duration_ms,
        hold_regions_needed: hold_needed,
        rally_status,
    })
}

pub(super) const fn is_active_team(team: Team) -> bool {
    matches!(team, Team::Axis | Team::Allies)
}

const fn wire_to_team(code: u8) -> Team {
    match code {
        1 => Team::Axis,
        2 => Team::Allies,
        _ => Team::Free,
    }
}

const fn wire_to_active_team(code: u8) -> Option<Team> {
    match code {
        1 => Some(Team::Axis),
        2 => Some(Team::Allies),
        _ => None,
    }
}

/// Parses optional `rl=<rem>/<max>:<ttl_secs>:<cd_secs>:<blocked>` rally telemetry token.
fn parse_rally_status_token(raw: &str) -> Option<FireteamRallyStatus> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed == "0" || trimmed == "none" {
        return None;
    }
    let mut parts = trimmed.split(':');
    let spawns = parts.next()?;
    let (rem_str, max_str) = spawns.split_once('/')?;
    let remaining_spawns: u16 = rem_str.parse().ok()?;
    let max_spawns: u16 = max_str.parse().ok()?;
    let time_left_secs: u32 = parts.next()?.parse().ok()?;
    let cooldown_secs: u32 = parts.next()?.parse().ok()?;
    let blocked_flag: u8 = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
    let active = remaining_spawns > 0 && time_left_secs > 0;
    Some(FireteamRallyStatus {
        active,
        remaining_spawns,
        max_spawns,
        time_left_secs,
        cooldown_secs,
        enemy_blocked: blocked_flag != 0,
    })
}

pub(super) fn parse_region_chunk(raw: &str) -> Vec<TerritoryRegionView> {
    if raw.trim().is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    for record in raw.split('|') {
        if out.len() >= MAX_DECODED_REGIONS {
            break;
        }
        if let Some(region) = parse_region_record(record) {
            out.push(region);
        }
    }
    out
}

fn parse_region_record(record: &str) -> Option<TerritoryRegionView> {
    let mut parts = record.split(',');
    let index: usize = parts.next()?.parse().ok()?;
    if index >= MAX_DECODED_REGIONS {
        return None;
    }
    let id = parts.next()?.trim().to_owned();
    let name = parts.next()?.trim().to_owned();
    if id.is_empty() || name.is_empty() {
        return None;
    }
    let owner = wire_to_team(parts.next()?.parse().ok()?);
    let capturing_team = wire_to_team(parts.next()?.parse().ok()?);
    let progress_pct = parts.next()?.parse::<u8>().ok()?.min(100);
    let flags: u8 = parts.next()?.parse().ok()?;
    let cx: i32 = parts.next()?.parse().ok()?;
    let cy: i32 = parts.next()?.parse().ok()?;
    let cz: i32 = parts.next()?.parse().ok()?;
    let rx: i32 = parts.next()?.parse().ok()?;
    let ry: i32 = parts.next()?.parse().ok()?;
    let points_axis: u8 = parts.next()?.parse().ok()?;
    let points_allies: u8 = parts.next()?.parse().ok()?;
    let points_total: u8 = parts.next()?.parse().ok()?;
    // Optional 16th field (extended flags); absent or malformed on older servers -> active.
    let ext_flags: u8 = parts
        .next()
        .and_then(|s| s.trim().parse().ok())
        .unwrap_or(0);
    let inactive = ext_flags & REGION_EXT_FLAG_INACTIVE != 0;

    let is_hq_team = if flags & REGION_FLAG_HQ_AXIS != 0 {
        Some(Team::Axis)
    } else if flags & REGION_FLAG_HQ_ALLIES != 0 {
        Some(Team::Allies)
    } else {
        None
    };

    Some(TerritoryRegionView {
        index,
        id,
        name,
        owner,
        capturing_team,
        progress_pct,
        is_hq_team,
        cut_off: !inactive && flags & REGION_FLAG_CUT_OFF != 0,
        contested: !inactive && flags & REGION_FLAG_CONTESTED != 0,
        has_forward_spawn: !inactive && flags & REGION_FLAG_FORWARD_SPAWN != 0,
        has_rally_point: !inactive && flags & REGION_FLAG_RALLY_POINT != 0,
        attackable_by_axis: !inactive && flags & REGION_FLAG_ATTACKABLE_AXIS != 0,
        attackable_by_allies: !inactive && flags & REGION_FLAG_ATTACKABLE_ALLIES != 0,
        center: Vec3::new(cx as f32, cy as f32, cz as f32),
        half_extents_xy: [rx.max(0) as f32, ry.max(0) as f32],
        points_axis,
        points_allies,
        points_total,
        inactive,
    })
}

pub(super) fn parse_link_chunk(raw: &str) -> Vec<TerritoryLinkView> {
    if raw.trim().is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    for tok in raw.split(',') {
        if out.len() >= MAX_DECODED_LINKS {
            break;
        }
        let Some((a_str, b_str)) = tok.trim().split_once('-') else {
            continue;
        };
        let (Ok(a), Ok(b)) = (a_str.parse::<usize>(), b_str.parse::<usize>()) else {
            continue;
        };
        if a == b || a >= MAX_DECODED_REGIONS || b >= MAX_DECODED_REGIONS {
            continue;
        }
        let (from, to) = if a < b { (a, b) } else { (b, a) };
        out.push(TerritoryLinkView { from, to });
    }
    out
}

pub(super) fn parse_cappoint_chunk(raw: &str) -> Vec<CapturePointView> {
    if raw.trim().is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    for record in raw.split('|') {
        if out.len() >= MAX_DECODED_CAPPOINTS {
            break;
        }
        if let Some(pt) = parse_cappoint_record(record) {
            out.push(pt);
        }
    }
    out
}

fn parse_cappoint_record(record: &str) -> Option<CapturePointView> {
    let mut parts = record.split(',');
    let region_index: usize = parts.next()?.parse().ok()?;
    if region_index >= MAX_DECODED_REGIONS {
        return None;
    }
    let point_index: usize = parts.next()?.parse().ok()?;
    let name = parts.next()?.trim().to_owned();
    if name.is_empty() {
        return None;
    }
    let owner = wire_to_team(parts.next()?.parse().ok()?);
    let capturing_team = wire_to_team(parts.next()?.parse().ok()?);
    let pct = parts.next()?.parse::<u8>().ok()?.min(100);
    let rate10: i16 = parts.next()?.parse().ok()?;
    let stamp_ms: i32 = parts.next()?.parse().ok()?;
    let cx: i32 = parts.next()?.parse().ok()?;
    let cy: i32 = parts.next()?.parse().ok()?;
    let cz: i32 = parts.next()?.parse().ok()?;
    let rad: u16 = parts.next()?.parse().ok()?;
    if rad == 0 {
        return None;
    }

    Some(CapturePointView {
        region_index,
        point_index,
        name,
        owner,
        capturing_team,
        base_progress_pct: f32::from(pct),
        rate_pct_per_sec: f32::from(rate10) * 0.1,
        stamp_ms,
        origin: Vec3::new(cx as f32, cy as f32, cz as f32),
        radius: f32::from(rad),
    })
}
