//! Mortar impact / fire-angle / artillery request tracking (`CG_MortarImpact`, `CG_MortarMiss`).

use bevy::prelude::*;
use etgold_cgame::WeaponId;
use etgold_cgame::events::{EntityEvent, et_events_base};
use etgold_net::{NATIVE_MAX_CLIENTS, PlayerState, ProtocolProfile, Snapshot};
use glam::Vec3;

use etgold_cgame::bg_public::ET_MISSILE;

pub use crate::render::viewmodel::is_set_mortar;

/// Mortar impact / fire / artillery request memory (`cg.mortarImpactPos`, `mortarImpactTime`,
/// `mortarImpactOutOfMap`, `mortarFireAngles`, `lastFiredWeapon`, `predictedPlayerEntity.
/// firedTime`, `artilleryRequestPos` / `Time`). Times are `cg.time`.
#[derive(Resource, Debug, Clone)]
pub struct MortarTracker {
    /// Last `cg.time` seen.
    pub now_ms: i32,
    /// `cg.mortarImpactPos`.
    pub impact_pos: Vec3,
    /// `cg.mortarImpactTime`: `-2` none (weapon changed), `-1` fired, `>= 0` impact time.
    pub impact_time: i32,
    /// `cg.mortarImpactOutOfMap`.
    pub impact_out_of_map: bool,
    /// `cg.mortarFireAngles` `(pitch, yaw)`.
    pub fire_angles: (f32, f32),
    /// `cg.predictedPlayerEntity.firedTime`.
    pub fired_time: i32,
    /// `cg.lastFiredWeapon`.
    pub last_fired_weapon: i32,
    /// Current `cg.snap->ps.weapon`.
    pub weapon: i32,
    /// `pmext.mountedWeaponAngles` `(pitch, yaw)` while the mortar is set.
    pub mounted_angles: Option<(f32, f32)>,
    /// Predicted origin (`predictedPlayerEntity.lerpOrigin`).
    pub origin: Vec3,
    /// Team artillery requests `(position, time)` by client (`time <= 0` = none).
    pub requests: Vec<(Vec3, i32)>,
    pub(super) last_snap: Option<(i32, i32)>,
    pub(super) last_event_sequence: Option<(i32, i32)>,
    pub(super) prev_impacts: Vec<i32>,
    /// Spectated mortar `mountedWeaponAngles` initialized once from `snap.viewangles` upon
    /// entering a set mortar (`cg_weapons.c:1725-1744`).
    pub(super) spectated_mounted: Option<(i32, (f32, f32))>,
}

impl Default for MortarTracker {
    fn default() -> Self {
        Self {
            now_ms: 0,
            impact_pos: Vec3::ZERO,
            impact_time: -2,
            impact_out_of_map: false,
            fire_angles: (0.0, 0.0),
            fired_time: 0,
            last_fired_weapon: 0,
            weapon: 0,
            mounted_angles: None,
            origin: Vec3::ZERO,
            requests: vec![(Vec3::ZERO, -99_999); NATIVE_MAX_CLIENTS],
            last_snap: None,
            last_event_sequence: None,
            prev_impacts: Vec::new(),
            spectated_mounted: None,
        }
    }
}

/// Mortar markers drawn by `CG_DrawMortarReticle` beyond the scales.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct MortarReticleMarkers {
    /// `pmext.mountedWeaponAngles` `(pitch, yaw)`: traverse extremes.
    pub mounted_angles: Option<(f32, f32)>,
    /// Last fire `(pitch, yaw, alpha)`.
    pub last_fire: Option<(f32, f32, f32)>,
    /// Fire requests: `(world yaw to the target in degrees, alpha)`.
    pub requests: Vec<(f32, f32)>,
}

/// Command map / compass mortar impact marker.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MortarImpactMarker {
    /// World position.
    pub pos: Vec3,
    /// Fire yaw (icon rotation).
    pub fire_yaw: f32,
    /// Shell left the map (drawn at half alpha).
    pub out_of_map: bool,
}

impl MortarTracker {
    /// Clears per-map state (keeps the allocation).
    pub fn reset(&mut self) {
        let mut requests = std::mem::take(&mut self.requests);
        requests.fill((Vec3::ZERO, -99_999));
        let mut prev = std::mem::take(&mut self.prev_impacts);
        prev.clear();
        *self = Self {
            requests,
            prev_impacts: prev,
            ..Self::default()
        };
    }

    /// Weapon change (`CG_FinishWeaponChange`: `mortarImpactTime = -2`).
    pub fn weapon_changed(&mut self, weapon: i32) {
        if weapon != self.weapon {
            self.weapon = weapon;
            self.impact_time = -2;
        }
    }

    /// Resolves `mountedWeaponAngles` (`(pitch, yaw)`) for the local or spectated mortar
    /// (`cg_weapons.c:1725-1744`): local play reads predicted `pmext.mountedWeaponAngles`,
    /// while spectating initializes once from `snap.viewangles` upon entering a set mortar and
    /// clears upon leaving or changing followed client.
    pub fn resolve_mounted_angles(
        &mut self,
        spectating: bool,
        client_num: i32,
        set_mortar: bool,
        local_mounted: Vec3,
        snap_viewangles: Vec3,
    ) -> Option<(f32, f32)> {
        if !set_mortar {
            self.spectated_mounted = None;
            return None;
        }
        if spectating {
            if let Some((c, angles)) = self.spectated_mounted
                && c == client_num
            {
                return Some(angles);
            }
            let pitch = (360.0 + snap_viewangles.x).rem_euclid(360.0);
            let yaw = (360.0 + snap_viewangles.y).rem_euclid(360.0);
            let angles = (pitch, yaw);
            self.spectated_mounted = Some((client_num, angles));
            Some(angles)
        } else {
            self.spectated_mounted = None;
            Some((local_mounted.x, local_mounted.y))
        }
    }

    /// `EV_FIRE_WEAPON` of the followed player (`CG_FireWeapon`).
    pub fn fired(&mut self, weapon: i32, pitch: f32, yaw: f32, now_ms: i32) {
        self.last_fired_weapon = weapon;
        self.fired_time = now_ms;
        if is_set_mortar(weapon) {
            self.impact_time = -1;
            self.fire_angles = (pitch, yaw);
        }
    }

    /// `CG_MortarImpact` / `CG_MortarMiss` of the followed player.
    pub fn impact(&mut self, pos: Vec3, out_of_map: bool, now_ms: i32) {
        if self.impact_time != -2 {
            self.impact_pos = pos;
            self.impact_time = now_ms;
            self.impact_out_of_map = out_of_map;
        }
    }

    /// Scans `snap` for new mortar impacts of `client` and team artillery requests; returns
    /// whether the tracked state changed.
    pub fn scan_snapshot(
        &mut self,
        snap: &Snapshot,
        profile: ProtocolProfile,
        client: i32,
        team: i32,
    ) -> bool {
        let key = (snap.server_time, snap.message_num);
        if self.last_snap == Some(key) {
            return false;
        }
        self.last_snap = Some(key);
        let events_base = et_events_base(profile);
        let profile_event = |e_type: i32| {
            let raw = e_type - events_base;
            (raw > 0).then(|| EntityEvent::from_raw_for_profile(raw, profile))
        };
        let mut changed = false;
        let mut seen = Vec::new();
        for e in &snap.entities {
            match profile_event(e.e_type) {
                Some(ev @ (EntityEvent::MortarImpact | EntityEvent::MortarMiss))
                    if e.client_num == client =>
                {
                    seen.push(e.number);
                    if !self.prev_impacts.contains(&e.number) {
                        let out = ev == EntityEvent::MortarMiss && e.density != 0;
                        // `EV_MORTAR_IMPACT` puts the shooter in `pos.tr_base` for PVS delivery
                        // and the shell's landing point in `origin2` (`cg_event.c`).
                        let pos = match ev {
                            EntityEvent::MortarImpact => e.origin2,
                            _ => e.pos.tr_base,
                        };
                        let prev_time = self.impact_time;
                        self.impact(pos, out, self.now_ms);
                        changed |= self.impact_time != prev_time || self.impact_time >= 0;
                    }
                }
                _ => {}
            }
            if e.e_type == ET_MISSILE
                && e.weapon == WeaponId::Artillery.as_i32()
                && e.other_entity_num2 != 0
                && e.team_num == team
                && let Some(slot) = usize::try_from(e.client_num)
                    .ok()
                    .filter(|&c| c < profile.max_clients())
                    .and_then(|c| self.requests.get_mut(c))
            {
                let next = (e.pos.tr_base, self.now_ms);
                if *slot != next {
                    *slot = next;
                    changed = true;
                }
            }
        }
        self.prev_impacts = seen;
        changed
    }

    /// Checks the playerstate event ring for a new fire event of the followed player.
    pub fn scan_player_events(
        &mut self,
        ps: &PlayerState,
        profile: ProtocolProfile,
        aim: (f32, f32),
    ) {
        let key = (ps.client_num, ps.event_sequence);
        let Some((client, last)) = self.last_event_sequence else {
            self.last_event_sequence = Some(key);
            return;
        };
        self.last_event_sequence = Some(key);
        if client != ps.client_num || ps.event_sequence <= last {
            return;
        }
        let max = etgold_net::MAX_PS_EVENTS as i32;
        for seq in last.max(ps.event_sequence - max)..ps.event_sequence {
            let raw = ps.events[(seq & (max - 1)) as usize] & etgold_cgame::events::EV_EVENT_MASK;
            if matches!(
                EntityEvent::from_raw_for_profile(raw, profile),
                EntityEvent::FireWeapon | EntityEvent::FireWeaponLastShot
            ) {
                self.fired(ps.weapon, aim.0, aim.1, self.now_ms);
            }
        }
    }

    /// Marker set for the mortar reticle (`CG_DrawMortarReticle`).
    #[must_use]
    pub fn reticle_markers(&self) -> MortarReticleMarkers {
        let mut out = MortarReticleMarkers {
            mounted_angles: self.mounted_angles,
            ..MortarReticleMarkers::default()
        };
        if is_set_mortar(self.last_fired_weapon) && self.impact_time >= -1 {
            let fade = self.now_ms - (self.fired_time + 5000);
            if fade < 3000 {
                let alpha = if fade > 0 {
                    1.0 - fade as f32 / 3000.0
                } else {
                    1.0
                };
                out.last_fire = Some((self.fire_angles.0, self.fire_angles.1, alpha));
            }
        }
        for &(pos, time) in &self.requests {
            if time <= 0 {
                continue;
            }
            let fade = self.now_ms - (time + 25_000);
            if fade >= 5000 {
                continue;
            }
            let alpha = if fade > 0 {
                1.0 - fade as f32 / 5000.0
            } else {
                1.0
            };
            let dir = pos - self.origin;
            let yaw = if dir.x == 0.0 && dir.y == 0.0 {
                0.0
            } else {
                dir.y.atan2(dir.x).to_degrees().rem_euclid(360.0)
            };
            out.requests.push((yaw, alpha));
        }
        out
    }

    /// `CG_DrawMortarMarker`: impact marker while the mortar is still set.
    #[must_use]
    pub fn impact_marker(&self) -> Option<MortarImpactMarker> {
        (is_set_mortar(self.last_fired_weapon)
            && self.impact_time >= 0
            && is_set_mortar(self.weapon))
        .then_some(MortarImpactMarker {
            pos: self.impact_pos,
            fire_yaw: self.fire_angles.1,
            out_of_map: self.impact_out_of_map,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use etgold_net::EntityState;

    #[test]
    fn artillery_requests_support_slots_64_to_127_only_in_native_profile() {
        let mut req = EntityState {
            number: 300,
            e_type: ET_MISSILE,
            weapon: WeaponId::Artillery.as_i32(),
            other_entity_num2: 1,
            team_num: 2,
            client_num: 75,
            ..EntityState::default()
        };
        req.pos.tr_base = Vec3::new(0.0, 500.0, 0.0);

        let mut classic = MortarTracker {
            now_ms: 10_000,
            ..MortarTracker::default()
        };
        let snap1 = Snapshot {
            server_time: 10_000,
            message_num: 1,
            entities: vec![req.clone()],
            ..Snapshot::default()
        };
        assert!(!classic.scan_snapshot(&snap1, ProtocolProfile::EtLegacy, 2, 2));
        assert!(classic.reticle_markers().requests.is_empty());

        let mut native = MortarTracker {
            now_ms: 10_000,
            ..MortarTracker::default()
        };
        assert!(native.scan_snapshot(&snap1, ProtocolProfile::EtGoldNative, 2, 2));
        assert_eq!(native.reticle_markers().requests.len(), 1);

        req.client_num = 127;
        let snap2 = Snapshot {
            server_time: 10_050,
            message_num: 2,
            entities: vec![req],
            ..Snapshot::default()
        };
        assert!(native.scan_snapshot(&snap2, ProtocolProfile::EtGoldNative, 2, 2));
        assert_eq!(native.reticle_markers().requests.len(), 2);
    }
}
