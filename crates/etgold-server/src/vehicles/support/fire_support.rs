//! Per-team fire-support rate limits (#54, #60): g_weapon.c `G_AvailableAirstrike` /
//! `G_AvailableArtillery`, `G_AddAirstrikeToCounters` / `G_AddArtilleryToCounters` and
//! `G_MaxAvailableAirstrikes` / `G_MaxAvailableArtillery`, the g_main.c `G_RunFrame` counter decay,
//! the `team_maxAirstrikes` / `team_maxArtillery` / `g_heavyWeaponRestriction` cvars, and the
//! `NO_AIRSTRIKE` / `NO_ARTILLERY` bits g_active.c `ClientThink_real` publishes in
//! `ps.ammo[WP_ARTY]` for the HUD charge bar.

use etgold_physics::bg_classes::PC_FIELDOPS;

use super::super::NativeVehicleGameHost;
use super::super::ordnance::WP_ARTY;
use crate::game_abi::GameEngineBridge;
use crate::interest::EntityTeam;

/// A team whose counter is above one minute of budget is refused further fire missions.
const COUNTER_BUDGET_MS: i32 = 60_000;
/// bg_public.h `NO_AIRSTRIKE` / `NO_ARTILLERY` (`ps.ammo[WP_ARTY]` bits).
pub(in crate::vehicles) const NO_AIRSTRIKE: i32 = 1;
pub(in crate::vehicles) const NO_ARTILLERY: i32 = 2;
/// g_cvars.c default of `g_heavyWeaponRestriction`.
const DEFAULT_HEAVY_WEAPON_RESTRICTION: i32 = 100;

/// Which fire-support budget a mission draws on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::vehicles) enum FireSupport {
    Airstrike,
    Artillery,
}

/// `level.{axis,allied}{Airstrike,Artillery}Counter` and the cvars that size them.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(in crate::vehicles) struct FireSupportState {
    pub axis_airstrike: i32,
    pub allied_airstrike: i32,
    pub axis_artillery: i32,
    pub allied_artillery: i32,
    /// `team_maxAirstrikes` (strikes per team per minute, `0` = use the restriction).
    pub team_max_airstrikes: f32,
    /// `team_maxArtillery`.
    pub team_max_artillery: f32,
    /// `g_heavyWeaponRestriction` (percent).
    pub heavy_weapon_restriction: i32,
    /// Level time of the last decay step (`level.frameTime`).
    pub last_frame_ms: Option<i32>,
}

impl Default for FireSupportState {
    fn default() -> Self {
        Self {
            axis_airstrike: 0,
            allied_airstrike: 0,
            axis_artillery: 0,
            allied_artillery: 0,
            team_max_airstrikes: 0.0,
            team_max_artillery: 0.0,
            heavy_weapon_restriction: DEFAULT_HEAVY_WEAPON_RESTRICTION,
            last_frame_ms: None,
        }
    }
}

impl FireSupportState {
    /// Axis uses the axis counter, everyone else the allied one (the `else` branch in ET).
    fn counter_mut(&mut self, team: EntityTeam, kind: FireSupport) -> &mut i32 {
        match (team, kind) {
            (EntityTeam::Axis, FireSupport::Airstrike) => &mut self.axis_airstrike,
            (EntityTeam::Axis, FireSupport::Artillery) => &mut self.axis_artillery,
            (_, FireSupport::Airstrike) => &mut self.allied_airstrike,
            (_, FireSupport::Artillery) => &mut self.allied_artillery,
        }
    }

    fn counter(&self, team: EntityTeam, kind: FireSupport) -> i32 {
        match (team, kind) {
            (EntityTeam::Axis, FireSupport::Airstrike) => self.axis_airstrike,
            (EntityTeam::Axis, FireSupport::Artillery) => self.axis_artillery,
            (_, FireSupport::Airstrike) => self.allied_airstrike,
            (_, FireSupport::Artillery) => self.allied_artillery,
        }
    }

    /// `G_AvailableAirstrike` / `G_AvailableArtillery`.
    pub(in crate::vehicles) fn available(&self, team: EntityTeam, kind: FireSupport) -> bool {
        self.counter(team, kind) <= COUNTER_BUDGET_MS
    }

    /// g_main.c `G_RunFrame`: every counter drains by the frame time, never below zero.
    pub(in crate::vehicles) fn decay(&mut self, now: i32) {
        let frame_ms = self
            .last_frame_ms
            .map_or(0, |last| now.saturating_sub(last).max(0));
        self.last_frame_ms = Some(now);
        for c in [
            &mut self.axis_airstrike,
            &mut self.allied_airstrike,
            &mut self.axis_artillery,
            &mut self.allied_artillery,
        ] {
            *c = c.saturating_sub(frame_ms).max(0);
        }
    }

    /// `G_AddAirstrikeToCounters` / `G_AddArtilleryToCounters` for a mission `team` just called;
    /// `max_per_minute` is `G_MaxAvailable*` for that team.
    pub(in crate::vehicles) fn add(
        &mut self,
        team: EntityTeam,
        kind: FireSupport,
        max_per_minute: i32,
    ) {
        let team_max = match kind {
            FireSupport::Airstrike => self.team_max_airstrikes,
            FireSupport::Artillery => self.team_max_artillery,
        };
        let restriction = self.heavy_weapon_restriction;
        let counter = self.counter_mut(team, kind);
        if team_max != 0.0 {
            // `counter += 60000 / team_maxAirstrikes.value` (float, truncated back to int).
            *counter = (*counter as f32 + COUNTER_BUDGET_MS as f32 / team_max) as i32;
        } else if restriction != 0 {
            if let Some(step) = COUNTER_BUDGET_MS.checked_div(max_per_minute) {
                *counter = counter.saturating_add(step);
            }
        } else {
            *counter = 0;
        }
    }
}

/// `G_MaxAvailableAirstrikes` / `G_MaxAvailableArtillery`: missions per team per minute,
/// `ceil(clamp(fieldops, 2, 6) * team players * g_heavyWeaponRestriction * 1%)`.
pub(in crate::vehicles) fn max_available_per_minute(
    team_players: i32,
    fieldops: i32,
    heavy_weapon_restriction: i32,
) -> i32 {
    let fieldops = fieldops.clamp(2, 6);
    (f64::from(fieldops) * f64::from(team_players) * f64::from(heavy_weapon_restriction) * 0.01)
        .ceil() as i32
}

/// `atof` of a float cvar; unset or malformed reads as `0`.
fn float_cvar(engine: &dyn GameEngineBridge, name: &str) -> f32 {
    engine
        .cvar_string(name)
        .trim()
        .parse::<f32>()
        .ok()
        .filter(|v| v.is_finite())
        .unwrap_or(0.0)
}

impl NativeVehicleGameHost {
    /// Per-frame fire-support upkeep (`G_RunFrame` counter decay, cvar refresh) and the
    /// `ClientThink_real` HUD bits in `ps.ammo[WP_ARTY]`.
    pub(in crate::vehicles) fn fire_support_frame(
        &mut self,
        level_time: i32,
        engine: &dyn GameEngineBridge,
    ) {
        let fs = &mut self.ordnance.fire_support;
        fs.team_max_airstrikes = float_cvar(engine, "team_maxAirstrikes");
        fs.team_max_artillery = float_cvar(engine, "team_maxArtillery");
        fs.heavy_weapon_restriction = engine
            .cvar_string("g_heavyWeaponRestriction")
            .trim()
            .parse::<f64>()
            .ok()
            .filter(|v| v.is_finite())
            .map_or(DEFAULT_HEAVY_WEAPON_RESTRICTION, |v| v as i32);
        fs.decay(level_time);
        let fs = *fs;
        let slot = usize::try_from(WP_ARTY).unwrap_or(0);
        for p in self.players.values_mut() {
            let mut bits = 0;
            if !fs.available(p.team, FireSupport::Airstrike) {
                bits |= NO_AIRSTRIKE;
            }
            if !fs.available(p.team, FireSupport::Artillery) {
                bits |= NO_ARTILLERY;
            }
            if let Some(a) = p.pm_ps.ammo.get_mut(slot) {
                *a = bits;
            }
            if let Some(a) = p.wire_ps.ammo.get_mut(slot) {
                *a = bits as i16;
            }
        }
    }

    /// `G_TeamCount(ent, -1)` and `G_CountTeamFieldops` for `team`: its connected players
    /// (counting the caller) and how many of them play field ops.
    fn fire_support_team_counts(&self, team: EntityTeam) -> (i32, i32) {
        let (mut players, mut fieldops) = (0i32, 0i32);
        for p in self.players.values() {
            if p.spectator || p.team != team {
                continue;
            }
            players += 1;
            if p.player_class == PC_FIELDOPS {
                fieldops += 1;
            }
        }
        (players.max(1), fieldops)
    }

    /// `G_AvailableAirstrike` / `G_AvailableArtillery` for `team`.
    pub(in crate::vehicles) fn fire_support_available(
        &self,
        team: EntityTeam,
        kind: FireSupport,
    ) -> bool {
        self.ordnance.fire_support.available(team, kind)
    }

    /// `G_AddAirstrikeToCounters` / `G_AddArtilleryToCounters` for a mission `team` just called.
    pub(in crate::vehicles) fn add_fire_support(&mut self, team: EntityTeam, kind: FireSupport) {
        let (players, fieldops) = self.fire_support_team_counts(team);
        let fs = &mut self.ordnance.fire_support;
        let max = max_available_per_minute(players, fieldops, fs.heavy_weapon_restriction);
        fs.add(team, kind, max);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn heavy_weapon_restriction_sizes_the_per_minute_budget() {
        // Fewer than two field ops count as two; more than six as six.
        assert_eq!(max_available_per_minute(1, 0, 100), 2);
        assert_eq!(max_available_per_minute(12, 1, 100), 24);
        assert_eq!(max_available_per_minute(12, 9, 100), 72);
        // ceil(2 * 3 * 0.1) = 1.
        assert_eq!(max_available_per_minute(3, 2, 10), 1);
        assert_eq!(max_available_per_minute(4, 2, 0), 0);
    }

    #[test]
    fn counters_refuse_past_a_minute_and_drain_with_time() {
        let mut fs = FireSupportState::default();
        fs.decay(1_000);
        // Two strikes a minute: each one costs 30 s of budget.
        for _ in 0..3 {
            assert!(fs.available(EntityTeam::Axis, FireSupport::Airstrike));
            fs.add(EntityTeam::Axis, FireSupport::Airstrike, 2);
        }
        assert_eq!(fs.axis_airstrike, 90_000);
        assert!(!fs.available(EntityTeam::Axis, FireSupport::Airstrike));
        // Separate per team and per kind.
        assert!(fs.available(EntityTeam::Allies, FireSupport::Airstrike));
        assert!(fs.available(EntityTeam::Axis, FireSupport::Artillery));
        fs.decay(31_000);
        assert_eq!(fs.axis_airstrike, 60_000);
        assert!(fs.available(EntityTeam::Axis, FireSupport::Airstrike));
        fs.decay(200_000);
        assert_eq!(fs.axis_airstrike, 0, "never below zero");
        // A zero budget (no players) cannot divide by zero.
        fs.add(EntityTeam::Allies, FireSupport::Artillery, 0);
        assert_eq!(fs.allied_artillery, 0);
    }

    #[test]
    fn team_max_overrides_and_no_restriction_disables_the_limit() {
        let mut fs = FireSupportState {
            team_max_artillery: 4.0,
            ..FireSupportState::default()
        };
        fs.add(EntityTeam::Allies, FireSupport::Artillery, 99);
        assert_eq!(fs.allied_artillery, 15_000);
        let mut free = FireSupportState {
            heavy_weapon_restriction: 0,
            axis_artillery: 90_000,
            ..FireSupportState::default()
        };
        free.add(EntityTeam::Axis, FireSupport::Artillery, 1);
        assert_eq!(free.axis_artillery, 0);
        assert!(free.available(EntityTeam::Axis, FireSupport::Artillery));
    }
}
