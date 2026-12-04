//! Crosshair identification (`g_active.c:ClientThink_real`, #173): `ps.identifyClient` copies
//! `usercmd_t.identClient` and `ps.identifyClientHealth` carries that player's health when he is
//! a teammate or a disguised Covert Ops, so the client's `CG_DrawCrosshairNames` health bar shows
//! real teammate health at any range.

use super::NativeVehicleGameHost;
use super::player::NativePlayer;
use crate::interest::EntityTeam;

/// `PW_OPS_DISGUISED` powerup index (W:ET `bg_public.h`).
const PW_OPS_DISGUISED: usize = 7;
/// Highest health the 8-bit `identifyClientHealth` field carries; the client reads larger
/// (wrapped negative) values as `0` (`CG_DrawCrosshairNames`).
const IDENTIFY_HEALTH_MAX: i32 = 156;

/// Health `viewer` may read for `target` under his crosshair: teammates and disguised Covert
/// Ops only; enemies, spectators and the unassigned read `None`.
pub(in crate::vehicles) fn identified_health(
    viewer: &NativePlayer,
    target: &NativePlayer,
) -> Option<i32> {
    if target.spectator || target.team == EntityTeam::Neutral {
        return None;
    }
    let teammate = !viewer.spectator && viewer.team == target.team;
    let disguised = target
        .wire_ps
        .powerups
        .get(PW_OPS_DISGUISED)
        .is_some_and(|&p| p != 0);
    (teammate || disguised).then_some(target.health.clamp(0, IDENTIFY_HEALTH_MAX))
}

impl NativeVehicleGameHost {
    /// `ClientThink_real`: latch `ident_client` (`usercmd_t.identClient`) into the client's
    /// `identifyClient` and refresh `identifyClientHealth` (`0` when the identified client is
    /// not a teammate or disguised, or is not a connected player).
    pub(in crate::vehicles) fn update_identify_client(
        &mut self,
        client_num: i32,
        ident_client: u8,
    ) {
        let ident = i32::from(ident_client);
        let health = self
            .players
            .get(&client_num)
            .zip(self.players.get(&ident))
            .and_then(|(viewer, target)| identified_health(viewer, target))
            .unwrap_or(0);
        if let Some(p) = self.players.get_mut(&client_num) {
            p.wire_ps.identify_client = ident;
            p.wire_ps.identify_client_health = health;
        }
    }
}

#[cfg(test)]
mod tests {
    use etgold_net::PlayerState;
    use etgold_physics::PmovePlayerState;
    use glam::Vec3;

    use super::*;

    fn player(team: EntityTeam, health: i32) -> NativePlayer {
        let mut p = NativePlayer::new(
            PmovePlayerState::default(),
            PlayerState::default(),
            team,
            0,
            Vec3::ZERO,
        );
        p.health = health;
        p
    }

    #[test]
    fn teammates_report_health_enemies_do_not() {
        let viewer = player(EntityTeam::Allies, 100);
        assert_eq!(
            identified_health(&viewer, &player(EntityTeam::Allies, 63)),
            Some(63)
        );
        assert_eq!(
            identified_health(&viewer, &player(EntityTeam::Axis, 63)),
            None
        );
        // Wounded teammates read 0, never a wrapped 8-bit value.
        assert_eq!(
            identified_health(&viewer, &player(EntityTeam::Allies, -40)),
            Some(0)
        );
    }

    #[test]
    fn disguised_enemy_reports_health() {
        let viewer = player(EntityTeam::Allies, 100);
        let mut covert = player(EntityTeam::Axis, 80);
        covert.wire_ps.powerups[PW_OPS_DISGUISED] = 1;
        assert_eq!(identified_health(&viewer, &covert), Some(80));
    }

    #[test]
    fn host_latches_ident_client_and_teammate_health() {
        let mut host = NativeVehicleGameHost::new();
        host.players.insert(3, player(EntityTeam::Allies, 100));
        host.players.insert(75, player(EntityTeam::Allies, 42));
        host.players.insert(9, player(EntityTeam::Axis, 77));

        host.update_identify_client(3, 75);
        let ps = &host.players[&3].wire_ps;
        assert_eq!((ps.identify_client, ps.identify_client_health), (75, 42));

        host.update_identify_client(3, 9);
        let ps = &host.players[&3].wire_ps;
        assert_eq!((ps.identify_client, ps.identify_client_health), (9, 0));
    }
}
