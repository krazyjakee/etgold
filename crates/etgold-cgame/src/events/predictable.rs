use etgold_net::{MAX_PS_EVENTS, PlayerState};

use super::EntityEvent;

/// Remembered predicted events (`MAX_PREDICTED_EVENTS`).
pub(super) const MAX_PREDICTED_EVENTS: usize = 16;

/// The parts of a playerstate the predictable-event reconciliation compares.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlayerEventWindow {
    /// `clientNum` (a change means a follow / limbo switch: no transition events).
    pub client_num: i32,
    /// `eventSequence`.
    pub event_sequence: i32,
    /// `events[MAX_EVENTS]`.
    pub events: [i32; MAX_PS_EVENTS],
    /// `eventParms[MAX_EVENTS]`.
    pub event_parms: [i32; MAX_PS_EVENTS],
    /// Held weapon (`ps.weapon`) at the time this window was captured.
    pub weapon: i32,
}

impl PlayerEventWindow {
    /// Capture the event window of `ps`.
    #[must_use]
    pub fn of(ps: &PlayerState) -> Self {
        let mut events = [0; MAX_PS_EVENTS];
        let mut event_parms = [0; MAX_PS_EVENTS];
        events.copy_from_slice(&ps.events[..MAX_PS_EVENTS]);
        event_parms.copy_from_slice(&ps.event_parms[..MAX_PS_EVENTS]);
        Self {
            client_num: ps.client_num,
            event_sequence: ps.event_sequence,
            events,
            event_parms,
            weapon: ps.weapon,
        }
    }
}

/// Unwraps an 8-bit wire `playerState_t.eventSequence` (`PSF(eventSequence)` = 8 bits) relative
/// to `reference` so `255 -> 0` rollovers — and client `pmove` sequences >= 256 reconciling
/// against wrapped snapshots — stay monotonic.
#[inline]
pub(super) const fn unwrap_ps_event_sequence(seq: i32, reference: i32) -> i32 {
    let delta = seq.wrapping_sub(reference) as i8 as i32;
    reference.wrapping_add(delta)
}

/// Returns `true` for events raised by `etgold_physics::pmove`
/// (`BG_AddPredictableEventToPlayerstate`).
///
/// All other events arriving in `playerState_t.events[]` are server-injected via `G_AddEvent`
/// (such as `EV_GENERAL_SOUND` for `GAMESOUND_WORLD_BUILD`, `EV_MG42_FIXED`, `EV_PLAYER_HIT`, or
/// `EV_ITEM_PICKUP`) and must also be dispatched directly from authoritative snapshots so rapid
/// predicted events like `WP_PLIERS` (50 ms `EV_FIRE_WEAPON`) cannot evict them from the 4-slot
/// ring buffer before `dispatch_player_events` runs.
#[inline]
pub(super) const fn is_client_predictable_event(event: EntityEvent) -> bool {
    matches!(
        event,
        EntityEvent::Footstep
            | EntityEvent::FootstepMetal
            | EntityEvent::FootstepWood
            | EntityEvent::FootstepGrass
            | EntityEvent::FootstepGravel
            | EntityEvent::FootstepRoof
            | EntityEvent::FootstepSnow
            | EntityEvent::FootstepCarpet
            | EntityEvent::Footsplash
            | EntityEvent::Footwade
            | EntityEvent::Swim
            | EntityEvent::Step4
            | EntityEvent::Step8
            | EntityEvent::Step12
            | EntityEvent::Step16
            | EntityEvent::FallShort
            | EntityEvent::FallMedium
            | EntityEvent::FallFar
            | EntityEvent::FallDmg10
            | EntityEvent::FallDmg15
            | EntityEvent::FallDmg25
            | EntityEvent::FallDmg50
            | EntityEvent::FallNdie
            | EntityEvent::Jump
            | EntityEvent::WaterTouch
            | EntityEvent::WaterLeave
            | EntityEvent::WaterUnder
            | EntityEvent::WaterClear
            | EntityEvent::NoAmmo
            | EntityEvent::WeaponSwitched
            | EntityEvent::EmptyClip
            | EntityEvent::FillClip
            | EntityEvent::WeapOverheat
            | EntityEvent::ChangeWeapon
            | EntityEvent::ChangeWeapon2
            | EntityEvent::FireWeapon
            | EntityEvent::FireWeaponB
            | EntityEvent::FireWeaponLastShot
            | EntityEvent::NoFireUnderwater
            | EntityEvent::Mg42Fire
            | EntityEvent::MountedMg42Fire
            | EntityEvent::FireWeaponAaGun
            | EntityEvent::Spinup
    )
}

/// Predictable events of `ps` that must be (re)issued given the previous state `ops`
/// (`CG_CheckPlayerstateEvents`): new sequence numbers, plus events the server (or a corrected
/// prediction) changed inside the still-visible window, handling 8-bit `eventSequence`
/// wraparound (`255 -> 0`). Returns `(events, len)` where `events[..len]` holds
/// `(sequence, event, parm)` without heap allocation.
#[must_use]
pub fn check_playerstate_events(
    ps: &PlayerEventWindow,
    ops: &PlayerEventWindow,
) -> ([(i32, i32, i32); MAX_PS_EVENTS], usize) {
    let max = MAX_PS_EVENTS as i32;
    let ps_seq = unwrap_ps_event_sequence(ps.event_sequence, ops.event_sequence);
    let mut out = [(0, 0, 0); MAX_PS_EVENTS];
    let mut len = 0usize;
    for i in ps_seq - max..ps_seq {
        let slot = (i & (max - 1)) as usize;
        if i >= ops.event_sequence
            || (i > ops.event_sequence - max
                && (ps.events[slot] != ops.events[slot]
                    || ps.event_parms[slot] != ops.event_parms[slot]))
        {
            out[len] = (i, ps.events[slot], ps.event_parms[slot]);
            len += 1;
        }
    }
    (out, len)
}
