//! Recapturable forward capture flags (`egw_capture_flag` / `team_WOLF_checkpoint`) with
//! optional permanent stage-lock (`lock_on_objectives`) for `.egw` assault maps.
//!
//! Pure, Bevy-free definitions and runtime operations shared by [`super::MapObjectives`].

use std::collections::HashMap;

use etgold_bsp::parse_vec3;
use glam::Vec3;

use super::MapObjectives;
use super::carryables::{parse_objective_id_list, parse_target_list, sanitize_announce};
use super::parse::{sanitize_model_path, sanitize_text};
use super::types::ObjectiveEvent;
use crate::interest::EntityTeam;

pub(super) const STOCK_POLE: &str = "models/multiplayer/flagpole/flagpole.md3";

/// Most `egw_capture_flag` / `team_WOLF_checkpoint` entities parsed from one map.
pub const MAX_CAPTURE_FLAGS: usize = 32;
/// Default touch / capture radius of a forward capture flag (Quake units).
pub const DEFAULT_CAPTURE_FLAG_RADIUS: f32 = 96.0;
/// `team_WOLF_checkpoint` spawnflag: starts owned by Allies (`SPAWNFLAG_CHECKPOINT_ALLIES`).
const CHECKPOINT_START_ALLIES: i32 = 2;

fn parse_flag_team(raw: Option<&String>) -> Option<EntityTeam> {
    let t = raw.map(|s| s.trim())?;
    if t.is_empty() {
        return None;
    }
    if t.eq_ignore_ascii_case("axis") || t.eq_ignore_ascii_case("red") || t == "1" {
        Some(EntityTeam::Axis)
    } else if t.eq_ignore_ascii_case("allies") || t.eq_ignore_ascii_case("blue") || t == "2" {
        Some(EntityTeam::Allies)
    } else if t.eq_ignore_ascii_case("neutral") || t.eq_ignore_ascii_case("none") || t == "0" {
        Some(EntityTeam::Neutral)
    } else {
        None
    }
}

const fn opposing_team(team: EntityTeam) -> EntityTeam {
    match team {
        EntityTeam::Axis => EntityTeam::Allies,
        EntityTeam::Allies => EntityTeam::Axis,
        EntityTeam::Neutral => EntityTeam::Allies,
    }
}

/// Static `egw_capture_flag` / `team_WOLF_checkpoint` forward spawn flag definition.
#[derive(Debug, Clone, PartialEq)]
pub struct CaptureFlagDef {
    /// Optional native objective guidance.
    pub hud: super::ObjectiveHud,
    /// Unique `flag_id` (or `objective_id` / `targetname`) referenced by spawns and vehicle pads.
    pub id: String,
    /// Display name (`flag_name`, `objective_name`, `message`, else [`Self::id`]).
    pub name: String,
    /// World origin (Z-up).
    pub origin: Vec3,
    /// Yaw in degrees.
    pub yaw_deg: f32,
    /// Starting owning team (`Axis`, `Allies`, or `Neutral`).
    pub initial_team: EntityTeam,
    /// Team that receives permanent ownership when [`Self::lock_on_objectives`] complete.
    pub lock_team: EntityTeam,
    /// Touch capture radius (Quake units).
    pub radius: f32,
    /// Optional VFS model drawn while Axis own the flag.
    pub model_axis: String,
    /// Optional VFS model drawn while Allies own the flag.
    pub model_allies: String,
    /// Optional VFS model drawn while the flag is neutral.
    pub model_neutral: String,
    /// `objective_id`s that must be complete before the flag becomes capturable.
    pub requires_objectives: Vec<String>,
    /// `objective_id`s whose completion permanently locks this flag to [`Self::lock_team`].
    pub lock_on_objectives: Vec<String>,
    /// Named world entities fired whenever either team captures the flag.
    pub on_capture_target: Vec<String>,
    /// Named world entities fired when Axis capture the flag.
    pub on_capture_axis_target: Vec<String>,
    /// Named world entities fired when Allies capture the flag.
    pub on_capture_allies_target: Vec<String>,
    /// Named world entities fired when the flag locks permanently.
    pub on_lock_target: Vec<String>,
    /// Optional custom announcement when Axis capture the flag.
    pub announce_captured_axis: Option<String>,
    /// Optional custom announcement when Allies capture the flag.
    pub announce_captured_allies: Option<String>,
    /// Optional custom announcement when the flag permanently locks.
    pub announce_locked: Option<String>,
}

/// Runtime state of one forward capture flag.
#[derive(Debug, Clone, PartialEq)]
pub struct CaptureFlag {
    /// Static definition.
    pub def: CaptureFlagDef,
    /// Current owning team.
    pub owner: EntityTeam,
    /// `true` once permanently locked by `lock_on_objectives`.
    pub locked: bool,
    /// Networked `ET_GENERAL` entity slot (`None` if entity pool was full).
    pub entity: Option<i32>,
    /// 1-based model slots for `[axis, allies, neutral]` (`0` = none).
    pub model_indices: [i32; 3],
}

impl CaptureFlag {
    /// Model slot for the current [`Self::owner`] (`0` = none).
    #[must_use]
    pub const fn active_model_slot(&self) -> i32 {
        match self.owner {
            EntityTeam::Axis => self.model_indices[0],
            EntityTeam::Allies => self.model_indices[1],
            EntityTeam::Neutral => self.model_indices[2],
        }
    }
}

pub(super) fn parse_capture_flag(ent: &HashMap<String, String>) -> Option<CaptureFlagDef> {
    let Some(id) = ent
        .get("flag_id")
        .or_else(|| ent.get("objective_id"))
        .or_else(|| ent.get("targetname"))
        .map(|s| sanitize_text(s, 48))
        .filter(|s| !s.is_empty() && !s.contains(':') && !s.contains(' '))
    else {
        tracing::warn!("egw_capture_flag without a valid flag_id / targetname; skipped");
        return None;
    };
    let Some(origin) = ent.get("origin").and_then(|s| parse_vec3(s)) else {
        tracing::warn!(flag = %id, "egw_capture_flag without a valid origin; skipped");
        return None;
    };
    let name = ent
        .get("flag_name")
        .or_else(|| ent.get("objective_name"))
        .or_else(|| ent.get("message"))
        .map(|s| sanitize_text(s, 64))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| id.clone());
    let yaw_deg = ent
        .get("angle")
        .and_then(|s| s.trim().parse::<f32>().ok())
        .filter(|v| v.is_finite())
        .unwrap_or(0.0);
    let spawnflags = ent
        .get("spawnflags")
        .and_then(|s| s.trim().parse::<i32>().ok())
        .unwrap_or(0);
    let default_team = if spawnflags & CHECKPOINT_START_ALLIES != 0 {
        EntityTeam::Allies
    } else {
        EntityTeam::Axis
    };
    let initial_team = parse_flag_team(ent.get("initial_team").or_else(|| ent.get("team")))
        .unwrap_or(default_team);
    let lock_team = parse_flag_team(ent.get("lock_team"))
        .filter(|t| *t != EntityTeam::Neutral)
        .unwrap_or_else(|| opposing_team(initial_team));
    let radius = ent
        .get("radius")
        .and_then(|s| s.trim().parse::<f32>().ok())
        .filter(|r| r.is_finite() && (16.0..=1024.0).contains(r))
        .unwrap_or(DEFAULT_CAPTURE_FLAG_RADIUS);

    // Classic checkpoints normally omit all model keys. Native flags can intentionally
    // be logic-only, or supply a separate static model for each owner.
    let classic = ent
        .get("classname")
        .is_some_and(|s| s.eq_ignore_ascii_case("team_WOLF_checkpoint"));
    let model = |key| {
        let mut path = sanitize_model_path(ent.get(key), &id, key);
        if classic && path.is_empty() {
            path = sanitize_model_path(ent.get("model"), &id, "model");
            if path.is_empty() {
                path = STOCK_POLE.to_owned();
            }
        }
        path
    };
    Some(CaptureFlagDef {
        hud: super::parse::parse_hud(ent),
        model_axis: model("model_axis"),
        model_allies: model("model_allies"),
        model_neutral: model("model_neutral"),
        requires_objectives: parse_objective_id_list(ent.get("requires_objectives")),
        lock_on_objectives: parse_objective_id_list(ent.get("lock_on_objectives")),
        on_capture_target: parse_target_list(ent.get("on_capture_target")),
        on_capture_axis_target: parse_target_list(ent.get("on_capture_axis_target")),
        on_capture_allies_target: parse_target_list(ent.get("on_capture_allies_target")),
        on_lock_target: parse_target_list(ent.get("on_lock_target")),
        announce_captured_axis: sanitize_announce(ent.get("announce_captured_axis")),
        announce_captured_allies: sanitize_announce(ent.get("announce_captured_allies")),
        announce_locked: sanitize_announce(ent.get("announce_locked")),
        id,
        name,
        origin,
        yaw_deg,
        initial_team,
        lock_team,
        radius,
    })
}

impl MapObjectives {
    /// `true` when the map has any `egw_capture_flag` / `team_WOLF_checkpoint` entities.
    #[must_use]
    pub fn has_capture_flags(&self) -> bool {
        !self.capture_flags.is_empty()
    }

    /// All forward capture flags.
    #[must_use]
    pub fn capture_flags(&self) -> &[CaptureFlag] {
        &self.capture_flags
    }

    /// Current owner of capture flag `flag_id` (`None` when unknown).
    #[must_use]
    pub fn capture_flag_owner(&self, flag_id: &str) -> Option<EntityTeam> {
        self.capture_flag_by_id
            .get(flag_id)
            .and_then(|&idx| self.capture_flags.get(idx))
            .map(|f| f.owner)
    }

    /// `true` when capture flag `index` has all of its `requires_objectives` satisfied.
    #[must_use]
    pub fn capture_flag_unlocked(&self, index: usize) -> bool {
        self.capture_flags
            .get(index)
            .is_some_and(|f| self.are_objectives_complete(&f.def.requires_objectives))
    }

    /// Evaluate `lock_on_objectives` across all forward capture flags. Any unlocked, non-locked
    /// flag whose lock objectives are all complete locks permanently to its `lock_team`.
    pub fn tick_capture_flag_locks(&mut self) -> Vec<usize> {
        let mut newly_locked = Vec::new();
        for idx in 0..self.capture_flags.len() {
            let f = &self.capture_flags[idx];
            if f.locked || f.def.lock_on_objectives.is_empty() {
                continue;
            }
            if !self.are_objectives_complete(&f.def.lock_on_objectives) {
                continue;
            }
            let team = self.capture_flags[idx].def.lock_team;
            self.capture_flags[idx].owner = team;
            self.capture_flags[idx].locked = true;
            self.effects_dirty = true;
            self.events
                .push(ObjectiveEvent::CaptureFlagLocked { index: idx, team });
            newly_locked.push(idx);
        }
        newly_locked
    }

    /// Test a living player at `pos` of `team` touching any unlocked, non-locked forward capture
    /// flag currently owned by a different team. Flips ownership immediately and queues
    /// [`ObjectiveEvent::CaptureFlagCaptured`].
    pub fn try_touch_capture_flag(
        &mut self,
        client_num: i32,
        team: EntityTeam,
        pos: Vec3,
    ) -> Option<(usize, EntityTeam)> {
        if !pos.is_finite() || team == EntityTeam::Neutral {
            return None;
        }
        let mut best: Option<(usize, f32)> = None;
        for (idx, f) in self.capture_flags.iter().enumerate() {
            if f.locked || f.owner == team || !self.capture_flag_unlocked(idx) {
                continue;
            }
            let dist = pos.distance(f.def.origin);
            if dist <= f.def.radius && best.is_none_or(|(_, d)| dist < d) {
                best = Some((idx, dist));
            }
        }
        let (idx, _) = best?;
        self.capture_flags[idx].owner = team;
        self.effects_dirty = true;
        self.events.push(ObjectiveEvent::CaptureFlagCaptured {
            index: idx,
            client_num,
            team,
        });
        Some((idx, team))
    }
}
