//! `EtGoldNative` far-field noise events: distant gunfire, explosions and vehicle engines (#171).
//!
//! The native interest manager culls occluded enemies (and everything past the view distance)
//! from a client's snapshot, so their fire events and engine state never arrive and a large
//! battle is silent beyond a few rooms. A native server therefore also broadcasts a cheap, coarse
//! "far noise" cue for every burst of gunfire, explosion and running vehicle engine. Clients play
//! a muffled, distance-delayed distant variant of it.
//!
//! ## Wire layout
//! A temp event entity (`G_TempEntity`) using only existing `entityState_t` fields, so neither
//! the stock nor the native field tables change:
//! - `eType`: [`FAR_NOISE_E_TYPE`] (`ET_EVENTS + EV_ETGOLD_FAR_NOISE`, beyond every stock event, so
//!   the cgame event decoder ignores it as an unknown event).
//! - `pos.trBase` / `origin`: source position snapped to a [`FAR_NOISE_QUANT_STEP`] grid (the cue
//!   tells you roughly where fighting is, never where to aim through a wall).
//! - `eventParm` (8 bits): [`FarNoiseKind`] in the low nibble, intensity (`0..=15`) in the high
//!   nibble (shots in the burst, or engine load).
//! - `otherEntityNum`: source entity (shooter client or vehicle), or [`FAR_NOISE_NO_SOURCE`].
//! - `weapon`: weapon number of gunfire and explosions.
//! - `modelindex`: vehicle definition wire id (`VehicleDefId + 1`) of engine cues, else `0`.
//!
//! The server only builds these on native hosts and the interest manager drops them for any
//! client whose profile is not [`ProtocolProfile::EtGoldNative`] (a stock cgame errors on unknown
//! events), so classic Protocol 84 traffic is bit-for-bit unchanged.

use glam::Vec3;

use crate::protocol::{EntityState, NATIVE_ENTITYNUM_NONE, ProtocolProfile};

/// Native-only `entity_event_t` number of a far noise cue (above ET:Legacy's `EV_MAX_EVENTS`).
pub const EV_ETGOLD_FAR_NOISE: i32 = 180;

/// `ET_EVENTS` of the ET:Legacy / `EtGoldNative` entity type table.
pub const FAR_NOISE_ET_EVENTS: i32 = 62;

/// Temp-entity `eType` of a far noise cue (`242`, fits the 8-bit `eType` wire field).
pub const FAR_NOISE_E_TYPE: i32 = FAR_NOISE_ET_EVENTS + EV_ETGOLD_FAR_NOISE;

/// Grid step (Quake units) far noise origins are snapped to.
pub const FAR_NOISE_QUANT_STEP: f32 = 256.0;

/// `otherEntityNum` of a cue aggregated from several sources.
pub const FAR_NOISE_NO_SOURCE: i32 = NATIVE_ENTITYNUM_NONE;

/// Highest intensity value carried by a cue.
pub const FAR_NOISE_MAX_INTENSITY: u8 = 15;

/// What made a far noise.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum FarNoiseKind {
    /// Small-arms or machine-gun fire; intensity = shots in the burst.
    Gunfire = 0,
    /// Explosive impact (grenade, rocket, mortar, dynamite, airstrike ...).
    Explosion = 1,
    /// Vehicle main cannon shot.
    Cannon = 2,
    /// Running vehicle engine; intensity = engine load (`0` idle .. `15` full throttle).
    Engine = 3,
}

impl FarNoiseKind {
    /// Decode the low nibble of `eventParm`.
    #[must_use]
    pub const fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::Gunfire),
            1 => Some(Self::Explosion),
            2 => Some(Self::Cannon),
            3 => Some(Self::Engine),
            _ => None,
        }
    }
}

/// A decoded far noise cue (native Z-up coordinates).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FarNoise {
    pub kind: FarNoiseKind,
    /// Quantized source position.
    pub origin: Vec3,
    /// `0..=15`: burst size or engine load.
    pub intensity: u8,
    /// Source entity, or `None` for an aggregated cue.
    pub source: Option<i32>,
    /// Weapon number (gunfire / explosions), else `0`.
    pub weapon: i32,
    /// Vehicle definition wire id (`VehicleDefId + 1`, engines only), else `0`.
    pub vehicle_def_wire_id: u8,
}

/// Snap `origin` onto the [`FAR_NOISE_QUANT_STEP`] grid (non-finite -> origin).
#[must_use]
pub fn quantize_far_noise_origin(origin: Vec3) -> Vec3 {
    if !origin.is_finite() {
        return Vec3::ZERO;
    }
    let snap = |v: f32| {
        let q = (v / FAR_NOISE_QUANT_STEP).round() * FAR_NOISE_QUANT_STEP;
        // Keep `-0.0` off the wire (it costs a full float instead of a small integer).
        if q == 0.0 { 0.0 } else { q }
    };
    Vec3::new(snap(origin.x), snap(origin.y), snap(origin.z))
}

impl FarNoise {
    /// Temp-entity state for this cue in slot `number` (origin is quantized here).
    #[must_use]
    pub fn to_entity_state(&self, number: i32) -> EntityState {
        let origin = quantize_far_noise_origin(self.origin);
        let intensity = self.intensity.min(FAR_NOISE_MAX_INTENSITY);
        let mut es = EntityState {
            number,
            e_type: FAR_NOISE_E_TYPE,
            event_parm: i32::from(self.kind as u8) | (i32::from(intensity) << 4),
            other_entity_num: self
                .source
                .filter(|&n| (0..FAR_NOISE_NO_SOURCE).contains(&n))
                .unwrap_or(FAR_NOISE_NO_SOURCE),
            weapon: self.weapon.clamp(0, 255),
            modelindex: i32::from(self.vehicle_def_wire_id),
            origin,
            ..Default::default()
        };
        es.pos.tr_base = origin;
        es
    }

    /// Decode a far noise cue, or `None` if `es` is not one (or is malformed).
    #[must_use]
    pub fn from_entity_state(es: &EntityState) -> Option<Self> {
        if !is_far_noise_entity(es) {
            return None;
        }
        let parm = (es.event_parm & 0xff) as u8;
        let kind = FarNoiseKind::from_u8(parm & 0x0f)?;
        let origin = if es.pos.tr_base.is_finite() {
            es.pos.tr_base
        } else {
            es.origin
        };
        if !origin.is_finite() {
            return None;
        }
        let source = (0..FAR_NOISE_NO_SOURCE)
            .contains(&es.other_entity_num)
            .then_some(es.other_entity_num);
        Some(Self {
            kind,
            origin,
            intensity: parm >> 4,
            source,
            weapon: es.weapon,
            vehicle_def_wire_id: u8::try_from(es.modelindex).unwrap_or(0),
        })
    }
}

/// `true` if `es` is a far noise temp event.
#[must_use]
pub const fn is_far_noise_entity(es: &EntityState) -> bool {
    es.e_type == FAR_NOISE_E_TYPE
}

/// `true` if a client speaking `profile` may receive far noise events (native clients only).
#[must_use]
pub const fn profile_accepts_far_noise(profile: ProtocolProfile) -> bool {
    matches!(profile, ProtocolProfile::EtGoldNative)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn e_type_fits_the_wire_and_is_beyond_every_stock_event() {
        const { assert!(FAR_NOISE_E_TYPE < 256) };
        // ET:Legacy `EV_MAX_EVENTS` is 134; 2.60b's is 130.
        const { assert!(EV_ETGOLD_FAR_NOISE >= 134) };
    }

    #[test]
    fn round_trips_through_entity_state() {
        let cue = FarNoise {
            kind: FarNoiseKind::Engine,
            origin: Vec3::new(1000.0, -2050.0, 130.0),
            intensity: 9,
            source: Some(642),
            weapon: 0,
            vehicle_def_wire_id: 2,
        };
        let es = cue.to_entity_state(700);
        assert_eq!(es.number, 700);
        assert!(is_far_noise_entity(&es));
        assert!(es.event_parm < 256);
        let back = FarNoise::from_entity_state(&es).expect("decodes");
        assert_eq!(back.kind, FarNoiseKind::Engine);
        assert_eq!(back.intensity, 9);
        assert_eq!(back.source, Some(642));
        assert_eq!(back.vehicle_def_wire_id, 2);
        assert_eq!(back.origin, Vec3::new(1024.0, -2048.0, 256.0));
    }

    #[test]
    fn aggregated_and_clamped_fields() {
        let cue = FarNoise {
            kind: FarNoiseKind::Gunfire,
            origin: Vec3::new(f32::NAN, 0.0, 0.0),
            intensity: 200,
            source: None,
            weapon: 8,
            vehicle_def_wire_id: 0,
        };
        let es = cue.to_entity_state(650);
        assert_eq!(es.other_entity_num, FAR_NOISE_NO_SOURCE);
        assert_eq!(es.origin, Vec3::ZERO);
        let back = FarNoise::from_entity_state(&es).expect("decodes");
        assert_eq!(back.source, None);
        assert_eq!(back.intensity, FAR_NOISE_MAX_INTENSITY);
        assert_eq!(back.weapon, 8);
    }

    #[test]
    fn rejects_other_entities_and_unknown_kinds() {
        let mut es = EntityState {
            e_type: FAR_NOISE_E_TYPE,
            event_parm: 0x0f,
            ..Default::default()
        };
        assert!(FarNoise::from_entity_state(&es).is_none());
        es.e_type = FAR_NOISE_ET_EVENTS + 59;
        es.event_parm = 0;
        assert!(FarNoise::from_entity_state(&es).is_none());
        assert!(profile_accepts_far_noise(ProtocolProfile::EtGoldNative));
        assert!(!profile_accepts_far_noise(ProtocolProfile::EtLegacy));
        assert!(!profile_accepts_far_noise(ProtocolProfile::Et260b));
    }
}
