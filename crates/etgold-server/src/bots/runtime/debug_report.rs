//! Per-bot diagnostic flags (`bot debugbot`) and structured debug/status report formatting.

use std::fmt::Write as _;

use glam::Vec3;

use super::{BotBrainState, BotRuntime, vfs_load};
use crate::bots::lifecycle::BotClass;

/// Per-bot diagnostic introspection bitmask controlled by `bot debugbot <target> <mode>`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct BotDebugFlags(u8);

impl BotDebugFlags {
    pub const NONE: Self = Self(0);
    pub const INFO: Self = Self(1 << 0);
    pub const AIM: Self = Self(1 << 1);
    pub const PATH: Self = Self(1 << 2);
    pub const GOALS: Self = Self(1 << 3);
    pub const FPINFO: Self = Self(1 << 4);
    pub const ALL: Self = Self(0x1F);

    /// Raw underlying bits.
    #[inline]
    #[must_use]
    pub const fn bits(self) -> u8 {
        self.0
    }

    /// Returns `true` when no debug flags are enabled.
    #[inline]
    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// Returns `true` when every bit in `other` is set on `self`.
    #[inline]
    #[must_use]
    pub const fn contains(self, other: Self) -> bool {
        (self.0 & other.0) == other.0
    }

    /// Enable all bits in `other`.
    #[inline]
    pub fn insert(&mut self, other: Self) {
        self.0 |= other.0;
    }

    /// Parse a `bot debugbot` mode token (`info`, `aim`, `path`, `goals`, `fpinfo`, `all`, `off`).
    #[must_use]
    pub fn parse(token: &str) -> Option<Self> {
        match token.trim().to_ascii_lowercase().as_str() {
            "off" | "none" | "0" => Some(Self::NONE),
            "info" => Some(Self::INFO),
            "aim" => Some(Self::AIM),
            "path" => Some(Self::PATH),
            "goals" | "goal" => Some(Self::GOALS),
            "fpinfo" | "fp" => Some(Self::FPINFO),
            "all" => Some(Self::ALL),
            _ => None,
        }
    }

    /// Human-readable comma-separated label of active flags.
    #[must_use]
    pub fn label(self) -> String {
        if self.is_empty() {
            return "off".to_owned();
        }
        let mut parts = Vec::with_capacity(5);
        if self.contains(Self::INFO) {
            parts.push("info");
        }
        if self.contains(Self::AIM) {
            parts.push("aim");
        }
        if self.contains(Self::PATH) {
            parts.push("path");
        }
        if self.contains(Self::GOALS) {
            parts.push("goals");
        }
        if self.contains(Self::FPINFO) {
            parts.push("fpinfo");
        }
        parts.join("|")
    }
}

impl BotRuntime {
    /// Format a structured per-bot diagnostic report for `bot debugbot <slot|name|all> <mode>`.
    #[must_use]
    pub fn format_debug_bot_report(
        &self,
        slot: usize,
        requested_flags: BotDebugFlags,
        origin: Vec3,
        view_angles: Vec3,
        health: i32,
        weapon: u8,
    ) -> Option<String> {
        let agent = self.manager.agent(slot)?;
        let active_flags = self
            .debug_bot_flags
            .get(&slot)
            .copied()
            .unwrap_or(BotDebugFlags::NONE);
        let show = if requested_flags.is_empty() {
            BotDebugFlags::INFO
        } else {
            requested_flags
        };
        let brain = self.brains.get(&slot);

        let mut out = String::new();
        let _ = writeln!(
            out,
            "[debugbot slot={slot} name=\"{}\" team={:?} class={:?} vital={:?} flags={}]",
            agent.name,
            agent.team,
            agent.class,
            agent.vital,
            active_flags.label(),
        );

        let goal_summary = self.format_bot_goal_summary(slot, brain);
        let class_brain_state = format_class_brain_state(agent.class, brain);

        if show.contains(BotDebugFlags::INFO) || show.contains(BotDebugFlags::FPINFO) {
            let _ = writeln!(
                out,
                "  info: hp={health} weapon={weapon} pos=({:.0},{:.0},{:.0}) \
                 angles=({:.1},{:.1},{:.1}) move_skill={}({:?}) paused={}",
                origin.x,
                origin.y,
                origin.z,
                view_angles.x,
                view_angles.y,
                view_angles.z,
                self.manager.config.move_skill.as_i32(),
                self.manager.config.move_skill,
                u8::from(self.bots_paused),
            );
            let _ = writeln!(out, "  goal: {goal_summary}");
            let _ = writeln!(out, "  class_brain: {class_brain_state}");
        }

        if show.contains(BotDebugFlags::GOALS) || show.contains(BotDebugFlags::INFO) {
            let role = self
                .classic_goals
                .as_ref()
                .map_or(0, |g| g.roles.role_of(slot).bits());
            let reservation = match brain.and_then(|b| b.reserved_goal_id) {
                Some(gid) => {
                    let gname = self
                        .classic_goals
                        .as_ref()
                        .and_then(|g| g.goals.iter().find(|goal| goal.id == gid))
                        .map_or("unknown", |goal| goal.name.as_str());
                    let ip = self.blackboard.users_in_progress(agent.team, gid);
                    let iu = self.blackboard.users_in_use(agent.team, gid);
                    let caps = self.blackboard.goal_caps(agent.team, gid);
                    format!(
                        "id=0x{gid:016x} ({gname}) in_progress={ip}/{} in_use={iu}/{}",
                        caps.max_in_progress, caps.max_in_use
                    )
                }
                None => "none".to_owned(),
            };
            let _ = writeln!(out, "  blackboard: {reservation} role_bits=0x{role:x}");
            if show.contains(BotDebugFlags::GOALS) {
                let _ = writeln!(out, "  active_goal: {goal_summary}");
                if let Some(goals) = self.classic_goals.as_ref() {
                    let eligible: Vec<&str> = goals
                        .goals
                        .iter()
                        .filter(|g| g.active && g.props.is_available_for(agent.team))
                        .take(6)
                        .map(|g| g.name.as_str())
                        .collect();
                    let _ = writeln!(
                        out,
                        "  team_goals({}): [{}]",
                        goals.goals.len(),
                        eligible.join(", ")
                    );
                }
            }
        }

        if show.contains(BotDebugFlags::AIM)
            || show.contains(BotDebugFlags::INFO)
            || show.contains(BotDebugFlags::FPINFO)
        {
            if let Some(b) = brain {
                let aa = b.aim.aim_angles();
                let adj = b.aim.adjust_aim();
                let best = b.perception.best_target().map_or_else(
                    || "none".to_owned(),
                    |t| {
                        format!(
                            "ent={} vis={} dist={:.0} threat={:.2} pos=({:.0},{:.0},{:.0})",
                            t.entity_id,
                            u8::from(t.currently_visible),
                            t.distance,
                            t.threat_score,
                            t.last_known_pos.x,
                            t.last_known_pos.y,
                            t.last_known_pos.z
                        )
                    },
                );
                let _ = writeln!(
                    out,
                    "  aim: angles=({:.1},{:.1}) cooling={} adjust_aim={}({:+.2}) \
                     targets={} best=[{best}]",
                    aa.x,
                    aa.y,
                    u8::from(b.aim.is_overheat_cooling()),
                    u8::from(adj.enabled),
                    adj.offset_tiers(),
                    b.perception.targets().len(),
                );
                if show.contains(BotDebugFlags::AIM) && !b.perception.targets().is_empty() {
                    let mut tracked: Vec<_> = b.perception.targets().values().copied().collect();
                    tracked.sort_by_key(|t| t.entity_id);
                    for t in tracked.iter().take(6) {
                        let _ = writeln!(
                            out,
                            "    target ent={} vis={} dist={:.0} threat={:.2} \
                             pos=({:.0},{:.0},{:.0})",
                            t.entity_id,
                            u8::from(t.currently_visible),
                            t.distance,
                            t.threat_score,
                            t.last_known_pos.x,
                            t.last_known_pos.y,
                            t.last_known_pos.z
                        );
                    }
                }
            } else {
                let _ = writeln!(out, "  aim: brain=uninitialized");
            }
        }

        if show.contains(BotDebugFlags::PATH) || show.contains(BotDebugFlags::FPINFO) {
            let dest = agent.goal.map_or_else(
                || "none".to_owned(),
                |g| format!("({:.0},{:.0},{:.0})", g.x, g.y, g.z),
            );
            match agent.locomotion.path() {
                Some(path) => {
                    let cur_wp = agent.locomotion.current_waypoint().map_or_else(
                        || "none".to_owned(),
                        |w| {
                            format!(
                                "({:.0},{:.0},{:.0}) dist={:.0}",
                                w.pos.x,
                                w.pos.y,
                                w.pos.z,
                                w.pos.distance(origin)
                            )
                        },
                    );
                    let _ = writeln!(
                        out,
                        "  path: dest={dest} partial={} wps={} cost={:.0} exp={} stalled={} \
                         next={cur_wp}",
                        u8::from(path.partial),
                        path.waypoints.len(),
                        path.total_cost,
                        path.expansions,
                        u8::from(agent.locomotion.is_stalled()),
                    );
                    if show.contains(BotDebugFlags::PATH) {
                        for (idx, wp) in path.waypoints.iter().take(8).enumerate() {
                            let _ = writeln!(
                                out,
                                "    wp[{idx}]: ({:.0},{:.0},{:.0}) flags=0x{:x} offmesh={:?}",
                                wp.pos.x, wp.pos.y, wp.pos.z, wp.area_flags, wp.offmesh_link
                            );
                        }
                    }
                }
                None => {
                    let _ = writeln!(
                        out,
                        "  path: dest={dest} active=none stalled={}",
                        u8::from(agent.locomotion.is_stalled()),
                    );
                }
            }
        }

        if show.contains(BotDebugFlags::FPINFO) {
            let ft = brain.map_or_else(
                || "none".to_owned(),
                |b| {
                    format!(
                        "ft={:?} order={:?} vehicle_imm={}",
                        b.fireteam.fireteam_id, b.fireteam.active_order, b.immobilized_ms
                    )
                },
            );
            let _ = writeln!(out, "  fpinfo: job={} {ft}", self.debug_job_label(slot));
        }

        Some(out)
    }

    fn format_bot_goal_summary(&self, slot: usize, brain: Option<&BotBrainState>) -> String {
        if let Some(gun) = self.mg42.job_gun(slot) {
            return format!("Mg42Job@{gun}");
        }
        let Some(b) = brain else {
            return "none".to_owned();
        };
        if let Some(ref d) = b.classic_decision {
            let name = self
                .classic_goals
                .as_ref()
                .and_then(|g| g.goals.iter().find(|goal| goal.id == d.goal_id))
                .map_or("classic", |goal| goal.name.as_str());
            return format!(
                "{:?}({name}) score={:.2} phase={:?} pos=({:.0},{:.0},{:.0})",
                d.action,
                d.score,
                d.reservation_phase,
                d.target_pos.x,
                d.target_pos.y,
                d.target_pos.z
            );
        }
        if let Some(ref a) = b.objective_assignment {
            let pos = a.directive.target_pos();
            return format!(
                "{}@{} role={:?} score={:.2} pos=({:.0},{:.0},{:.0})",
                a.directive.label_prefix(),
                a.directive.target_label(),
                a.role,
                a.priority,
                pos.x,
                pos.y,
                pos.z
            );
        }
        if let Some(ref a) = b.territory_assignment {
            let pos = vfs_load::directive_target_pos(&a.directive);
            return format!(
                "Territory@r{} role={:?} score={:.2} pos=({:.0},{:.0},{:.0})",
                a.region_index, a.role, a.priority, pos.x, pos.y, pos.z
            );
        }
        "none".to_owned()
    }

    /// Short `bot_status` label for a seated bot's vehicle-driving state: immobilized timer,
    /// driver stall / reverse-unstuck timers, and the last vehicle anchor position.
    #[must_use]
    pub fn debug_vehicle_label(&self, slot: usize) -> String {
        let Some(brain) = self.brains.get(&slot) else {
            return String::new();
        };
        let anchor = brain
            .prev_vehicle_pos
            .map_or_else(|| "-".to_owned(), |p| format!("({:.0},{:.0})", p.x, p.y));
        format!(
            " imm={} stall={} rev={} anchor={anchor}",
            brain.immobilized_ms,
            brain.vehicle_driver.stalled_ms(),
            brain.vehicle_driver.reverse_remaining_ms()
        )
    }

    /// Short `bot_status` label for a bot's current tactical job (MG42 gunner job, territory
    /// directive + region, objective-mode directive, or classic goal), e.g. `CapturePoint@r4`.
    #[must_use]
    pub fn debug_job_label(&self, slot: usize) -> String {
        if let Some(gun) = self.mg42.job_gun(slot) {
            return format!("Mg42Job@{gun}");
        }
        let Some(brain) = self.brains.get(&slot) else {
            return "-".to_owned();
        };
        if let Some(assign) = brain.territory_assignment.as_ref() {
            let kind = format!("{:?}", assign.directive);
            let kind = kind.split([' ', '{', '(']).next().unwrap_or("?").to_owned();
            return format!("{kind}@r{}", assign.region_index);
        }
        if let Some(assign) = brain.objective_assignment.as_ref() {
            return format!(
                "{}@{}",
                assign.directive.label_prefix(),
                assign.directive.target_label()
            );
        }
        brain
            .classic_decision
            .map_or_else(|| "-".to_owned(), |d| format!("{:?}", d.action))
    }
}

fn format_class_brain_state(class: BotClass, brain: Option<&BotBrainState>) -> String {
    let Some(b) = brain else {
        return "uninitialized".to_owned();
    };
    match class {
        BotClass::Medic => format!("{:?}", b.medic),
        BotClass::FieldOps => format!("{:?}", b.field_ops),
        BotClass::Engineer => format!("{:?}", b.engineer),
        BotClass::Soldier => format!("{:?}", b.soldier),
        BotClass::CovertOps => format!("{:?}", b.covert_ops),
    }
}
