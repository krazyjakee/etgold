//! Stateful deduplicated entity-event dispatcher ([`EventDispatcher`]).

use std::collections::HashMap;

use etgold_net::{EntityState, MAX_GENTITIES, MAX_PS_EVENTS, PlayerState, ProtocolProfile};
use etgold_physics::{CONTENTS_WATER, weapon_entry};
use glam::Vec3;

use super::muzzle::{
    bullet_impact_surface, emit_bullet_impact, is_mounted_tank_browning, is_player_mounted,
    muzzle_point,
};
use super::sounds::{
    FOOTSTEP_SOUND_NAMES, FOOTSTEP_SPLASH, MELEE_IMPACT_MARK_MAX_RANGE, bg_surface_for_footstep,
    explosion_vfx_scale, fx_sound_path, grenade_bounce_sound, has_fast_reload,
    is_explosive_missile_weapon, is_melee_weapon, overheat_sound_path, play_local_script,
    resolve_bullet_impact_sound, resolve_explosion_sounds, resolve_knife_impact_sound,
    sound_surface_from_flags, start_fixed_sound, start_sound, vcontrol_volume, weapon_fire_sounds,
    weapon_switch_sound_path,
};
use super::target_fx::{DebrisMaterial, decode_byte_dir, push_target_effect};
use super::types::{
    EntityEvent, EventContext, MAX_PREDICTED_EVENTS, MeansOfDeath, PlayerEventRecord,
    PlayerEventWindow, check_playerstate_events, et_events_base, is_client_predictable_event,
    unwrap_ps_event_sequence,
};
use crate::classes::{SkillCategory, Team};
use crate::engine_api::{
    CGameAudioEvent, CGameDecalEvent, CGameGibEvent, CGameHitEvent, CGameHudAlert,
    CGameKillFeedEntry, CGameLightEvent, CGameOutput, CGameShotEvent, CGameVfxEvent, CHAN_AUTO,
    CHAN_BODY, CHAN_VOICE, CHAN_WEAPON, DecalKind, HitEventKind, HudAlertChannel, PopupIcon,
    SND_CUTOFF_ALL, SND_OKTOCUT, SND_PAUSABLE, SOUND_RANGE_DEFAULT, ScriptSpeakerAction, ShotHand,
    VfxKind,
};
use crate::entity_const::{EF_AAGUN_ACTIVE, EF_MOUNTEDTANK, EF_ZOOMING};
use crate::items::item_by_index_for;
use crate::weapons::{SoundSurface, WeaponId};

/// `FOOTSTEP_TOTAL`: `EV_FOOTSTEP` / `EV_FALL_*` parm meaning "play no surface sound".
const FOOTSTEP_TOTAL: i32 = 9;

type TempEventKey = (i32, i32, i32, i32, i32);

/// A fired temp event: its key and the snapshot server time it was first seen at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FiredTempEvent {
    key: TempEventKey,
    since: i32,
}

/// `G_Spawn` does not reuse a slot within 1000 ms of `G_FreeEntity` (and a temp entity lives
/// `EVENT_VALID_MSEC` = 300 ms), so the same slot and key seen this much later is a new event
/// even if the snapshots that showed the slot empty were lost.
const TEMP_EVENT_REUSE_MS: i32 = 1000;

fn boxed_none_array<T: Copy, const N: usize>() -> Box<[Option<T>; N]> {
    vec![None; N]
        .into_boxed_slice()
        .try_into()
        .ok()
        .expect("boxed array length matches MAX_GENTITIES")
}

#[derive(Debug, Clone)]
pub struct EventDispatcher {
    profile: ProtocolProfile,
    last_entity_single_event: Box<[Option<i32>; MAX_GENTITIES]>,
    extra_single_event: HashMap<i32, i32>,
    last_entity_sequence: Box<[Option<i32>; MAX_GENTITIES]>,
    extra_sequence: HashMap<i32, i32>,
    last_temp_event: Box<[Option<FiredTempEvent>; MAX_GENTITIES]>,
    extra_temp_event: HashMap<i32, FiredTempEvent>,
    /// Entity slots dispatched since the last [`EventDispatcher::end_entity_frame`].
    entity_seen: Box<[bool; MAX_GENTITIES]>,
    /// Entity slots that were active on the previous frame (cleared selectively in O(active)).
    active_slots: Vec<u16>,
    /// Entity slots seen during the current frame (swapped into `active_slots` on frame end).
    next_active_slots: Vec<u16>,
    /// Out-of-range entity numbers dispatched since the last [`EventDispatcher::end_entity_frame`].
    extra_seen: Vec<i32>,
    /// Server time of the snapshot being dispatched ([`EventDispatcher::begin_entity_frame`]).
    snapshot_time: i32,
    /// Previous local playerstate event window (`ops` in `CG_CheckPlayerstateEvents`).
    last_ps: Option<PlayerEventWindow>,
    /// Last authoritative snapshot `(client_num, unwrapped_event_sequence)` inspected for
    /// server-only playerstate events (`dispatch_authoritative_player_events`).
    last_auth_ps_seq: Option<(i32, i32)>,
    /// Ring of `(seq_mod_256, raw_event, event_parm)` already emitted by
    /// [`Self::dispatch_authoritative_player_events`] so [`Self::dispatch_player_events`] does
    /// not duplicate server-only events that also survive client prediction.
    auth_dispatched_events: [Option<(i32, i32, i32)>; MAX_PREDICTED_EVENTS],
    /// Events issued per predicted sequence (`cg.predictableEvents[MAX_PREDICTED_EVENTS]`).
    predictable_events: [i32; MAX_PREDICTED_EVENTS],
    /// `(sequence, weapon)` remembered per predicted sequence slot so local prediction replays
    /// and server corrections retain the event-time weapon.
    predictable_event_weapons: [(i32, i32); MAX_PREDICTED_EVENTS],
    /// Number of local playerstate events issued (`cg.eventSequence`).
    issued_event_sequence: i32,
    /// Local playerstate events issued since the last drain.
    player_event_log: Vec<PlayerEventRecord>,
    /// `EV_SHAKE` `(origin, radius)` seen since the last [`EventDispatcher::take_shakes`].
    shake_log: Vec<(Vec3, i32)>,
    /// `rand()` state for sound variants (`footstepcnt`, `flashSound`, impact clips).
    rng: u32,
    /// `CG_EntityEvent`'s `static int footstepcnt`.
    footstep_cnt: u32,
    /// `CG_EntityEvent`'s `static int splashfootstepcnt`.
    splash_footstep_cnt: u32,
    /// `CG_PlayPMItemSound`'s `lastSoundTime`: landmine-spotted HQ cue at most every 10 s.
    mines_sound_until: Option<i32>,
    /// Server time (ms) recorded on `EV_PLAYER_REVIVE` when `ent.client_num == ctx.local_client_num`
    /// (`cg.lastReviveTime`).
    last_revive_time_ms: Option<i32>,
}

impl Default for EventDispatcher {
    fn default() -> Self {
        Self {
            profile: ProtocolProfile::default(),
            last_entity_single_event: boxed_none_array(),
            extra_single_event: HashMap::new(),
            last_entity_sequence: boxed_none_array(),
            extra_sequence: HashMap::new(),
            last_temp_event: boxed_none_array(),
            extra_temp_event: HashMap::new(),
            entity_seen: vec![false; MAX_GENTITIES]
                .into_boxed_slice()
                .try_into()
                .expect("boxed array length matches MAX_GENTITIES"),
            active_slots: Vec::new(),
            next_active_slots: Vec::new(),
            extra_seen: Vec::new(),
            snapshot_time: 0,
            last_ps: None,
            last_auth_ps_seq: None,
            auth_dispatched_events: [None; MAX_PREDICTED_EVENTS],
            predictable_events: [0; MAX_PREDICTED_EVENTS],
            predictable_event_weapons: [(i32::MIN, 0); MAX_PREDICTED_EVENTS],
            issued_event_sequence: 0,
            player_event_log: Vec::new(),
            shake_log: Vec::new(),
            rng: 0x2545_f491,
            footstep_cnt: 0,
            splash_footstep_cnt: 0,
            mines_sound_until: None,
            last_revive_time_ms: None,
        }
    }
}

impl EventDispatcher {
    /// Create a fresh [`EventDispatcher`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Create a fresh [`EventDispatcher`] decoding events for a specific server dialect.
    ///
    /// The default, [`ProtocolProfile::EtLegacy`], decodes ETGold's internal numbering
    /// (ET:Legacy's, plus the vanilla-only events), which is what snapshots hold after
    /// [`crate::normalize_snapshot`]; [`ProtocolProfile::Et260b`] decodes un-normalized vanilla
    /// wire numbers and temp-entity types.
    #[must_use]
    pub fn with_profile(profile: ProtocolProfile) -> Self {
        Self {
            profile,
            ..Self::default()
        }
    }

    /// Server dialect used for `entity_event_t` / `ET_EVENTS` decoding.
    #[must_use]
    pub const fn profile(&self) -> ProtocolProfile {
        self.profile
    }

    fn decode(&self, raw: i32) -> EntityEvent {
        match self.profile {
            // ETGold's internal numbering (ET:Legacy's plus the vanilla-only events).
            ProtocolProfile::EtLegacy => EntityEvent::from_raw(raw),
            ProtocolProfile::Et260b => EntityEvent::from_raw_for_profile(raw, self.profile),
        }
    }

    /// Reset all tracked event sequence cursors (e.g. on level change).
    pub fn reset(&mut self) {
        self.last_entity_single_event.fill(None);
        self.extra_single_event.clear();
        self.last_entity_sequence.fill(None);
        self.extra_sequence.clear();
        self.last_temp_event.fill(None);
        self.extra_temp_event.clear();
        self.entity_seen.fill(false);
        self.active_slots.clear();
        self.next_active_slots.clear();
        self.extra_seen.clear();
        self.last_ps = None;
        self.last_auth_ps_seq = None;
        self.auth_dispatched_events.fill(None);
        self.predictable_events = [0; MAX_PREDICTED_EVENTS];
        self.predictable_event_weapons = [(i32::MIN, 0); MAX_PREDICTED_EVENTS];
        self.issued_event_sequence = 0;
        self.player_event_log.clear();
        self.shake_log.clear();
        self.mines_sound_until = None;
        self.last_revive_time_ms = None;
    }

    /// Take the latest `EV_PLAYER_REVIVE` timestamp recorded for the viewed client (`#395`).
    pub fn take_last_revive_time_ms(&mut self) -> Option<i32> {
        self.last_revive_time_ms.take()
    }

    /// Peek at the pending `EV_PLAYER_REVIVE` timestamp recorded for the viewed client (`#395`).
    #[must_use]
    pub const fn last_revive_time_ms(&self) -> Option<i32> {
        self.last_revive_time_ms
    }

    /// `rand()`: xorshift32 for sound variant selection.
    fn rand(&mut self) -> u32 {
        let mut x = self.rng;
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        self.rng = x;
        x
    }

    /// End of `CG_EntityEvent`: `footstepcnt` / `splashfootstepcnt` move to a new random
    /// variant (never the same one twice in a row).
    fn advance_footstep_counters(&mut self) {
        let rval = self.rand() & 3;
        let step = |cnt: &mut u32| {
            *cnt = if *cnt == rval { (*cnt + 1) & 3 } else { rval };
        };
        step(&mut self.splash_footstep_cnt);
        step(&mut self.footstep_cnt);
    }

    #[inline]
    fn entity_slot(number: i32) -> Option<usize> {
        usize::try_from(number).ok().filter(|&i| i < MAX_GENTITIES)
    }

    /// Drain the local playerstate events issued by [`Self::dispatch_player_events`]
    /// (`(event, eventParm)`), for weapon auto-switching and view reactions.
    pub fn take_player_events(&mut self) -> Vec<(EntityEvent, i32)> {
        self.player_event_log
            .drain(..)
            .map(|r| (r.event, r.parm))
            .collect()
    }

    /// Drain the local playerstate events issued by [`Self::dispatch_player_events`]
    /// (`(event, eventParm)`), retaining the internal buffer's heap capacity across frames.
    pub fn drain_player_events(&mut self) -> impl Iterator<Item = (EntityEvent, i32)> + '_ {
        self.player_event_log.drain(..).map(|r| (r.event, r.parm))
    }

    /// Drain the local playerstate event records issued by [`Self::dispatch_player_events`]
    /// with their event-time weapon and `eFlags`, retaining heap capacity across frames.
    pub fn drain_player_event_records(&mut self) -> std::vec::Drain<'_, PlayerEventRecord> {
        self.player_event_log.drain(..)
    }

    /// Drain the `EV_SHAKE` events (`(origin, onFireStart radius)`) seen by
    /// [`Self::dispatch_entity_events`].
    pub fn take_shakes(&mut self) -> Vec<(Vec3, i32)> {
        std::mem::take(&mut self.shake_log)
    }

    /// Drain the `EV_SHAKE` events (`(origin, onFireStart radius)`) seen by
    /// [`Self::dispatch_entity_events`], retaining the internal buffer's heap capacity across
    /// frames.
    pub fn drain_shakes(&mut self) -> std::vec::Drain<'_, (Vec3, i32)> {
        self.shake_log.drain(..)
    }

    fn note_entity_event(&mut self, ev: EntityEvent, ent: &EntityState, origin: Vec3) {
        match ev {
            EntityEvent::Shake => {
                self.shake_log.push((origin, ent.on_fire_start));
            }
            EntityEvent::RumbleEfx => {
                // `CG_RumbleEfx(es->angles[0], es->angles[1])`: derive an effective shake
                // radius from rumble intensity (or `on_fire_start` when provided).
                let intensity = ent.angles.x.abs().max(ent.angles.y.abs());
                let radius = if ent.on_fire_start > 0 {
                    ent.on_fire_start
                } else if intensity > 0.0 {
                    (intensity * 256.0).clamp(128.0, 2048.0) as i32
                } else {
                    512
                };
                self.shake_log.push((origin, radius));
            }
            _ => {}
        }
    }

    /// Start dispatching the entities of the snapshot taken at `snapshot_server_time`.
    pub const fn begin_entity_frame(&mut self, snapshot_server_time: i32) {
        self.snapshot_time = snapshot_server_time;
    }

    /// Every entity of the frame went through [`Self::dispatch_entity_events`]: forget the
    /// tracked event state of slots that were not in it (`CG_ResetEntity` clears `previousEvent`
    /// and `previousEventSequence` when an entity leaves and later re-enters the snapshot), so
    /// freed slots reused by grenades, landmines, rockets, or temp events always fire again.
    pub fn end_entity_frame(&mut self) {
        for &slot in &self.active_slots {
            let idx = usize::from(slot);
            if !self.entity_seen[idx] {
                self.last_temp_event[idx] = None;
                self.last_entity_single_event[idx] = None;
                self.last_entity_sequence[idx] = None;
            }
        }
        for &slot in &self.next_active_slots {
            self.entity_seen[usize::from(slot)] = false;
        }
        std::mem::swap(&mut self.active_slots, &mut self.next_active_slots);
        self.next_active_slots.clear();
        if !self.extra_single_event.is_empty()
            || !self.extra_sequence.is_empty()
            || !self.extra_temp_event.is_empty()
        {
            let seen = &self.extra_seen;
            self.extra_single_event.retain(|n, _| seen.contains(n));
            self.extra_sequence.retain(|n, _| seen.contains(n));
            self.extra_temp_event.retain(|n, _| seen.contains(n));
        }
        self.extra_seen.clear();
    }

    /// Decode and dispatch any new single-shot or ring-buffered events on `ent`.
    pub fn dispatch_entity_events(
        &mut self,
        ent: &EntityState,
        origin: Vec3,
        ctx: &EventContext<'_>,
        out: &mut CGameOutput,
    ) {
        let slot = Self::entity_slot(ent.number);
        match slot {
            Some(idx) => {
                if !self.entity_seen[idx] {
                    self.entity_seen[idx] = true;
                    self.next_active_slots.push(idx as u16);
                }
            }
            None => self.extra_seen.push(ent.number),
        }

        // 0. Event-only temp entities (`G_TempEntity`): `eType = ET_EVENTS + event`, fired once
        //    (`CG_CheckEvents`). Obituaries, gibs, bullets etc. arrive this way.
        let et_events = et_events_base(self.profile);
        if ent.e_type >= et_events {
            let key = (
                ent.e_type,
                ent.event_parm,
                ent.other_entity_num,
                ent.other_entity_num2,
                ent.modelindex,
            );
            let now = self.snapshot_time;
            let fired = FiredTempEvent { key, since: now };
            let is_new = |prev: Option<&FiredTempEvent>| {
                prev.is_none_or(|p| p.key != key || now - p.since >= TEMP_EVENT_REUSE_MS)
            };
            let changed = match slot {
                Some(idx) => {
                    self.last_entity_single_event[idx] = None;
                    self.last_entity_sequence[idx] = None;
                    let new = is_new(self.last_temp_event[idx].as_ref());
                    if new {
                        self.last_temp_event[idx] = Some(fired);
                    }
                    new
                }
                None => {
                    self.extra_single_event.remove(&ent.number);
                    self.extra_sequence.remove(&ent.number);
                    let new = is_new(self.extra_temp_event.get(&ent.number));
                    if new {
                        self.extra_temp_event.insert(ent.number, fired);
                    }
                    new
                }
            };
            if changed {
                let ev = self.decode(ent.e_type - et_events);
                self.note_entity_event(ev, ent, origin);
                self.emit_event(ev, ent.event_parm, ent, origin, ctx, out);
            }
            return;
        }
        match slot {
            Some(idx) => self.last_temp_event[idx] = None,
            None => {
                self.extra_temp_event.remove(&ent.number);
            }
        }

        // 1. Single-shot `ent.event` (uses EV_EVENT_BITS toggle bits to detect repeated events).
        if ent.event != 0 {
            let changed = match slot {
                Some(idx) => {
                    if self.last_entity_single_event[idx] != Some(ent.event) {
                        self.last_entity_single_event[idx] = Some(ent.event);
                        true
                    } else {
                        false
                    }
                }
                None => {
                    if self.extra_single_event.get(&ent.number).copied() != Some(ent.event) {
                        self.extra_single_event.insert(ent.number, ent.event);
                        true
                    } else {
                        false
                    }
                }
            };
            if changed {
                let ev = self.decode(ent.event);
                self.note_entity_event(ev, ent, origin);
                self.emit_event(ev, ent.event_parm, ent, origin, ctx, out);
            }
        } else {
            match slot {
                Some(idx) => self.last_entity_single_event[idx] = None,
                None => {
                    self.extra_single_event.remove(&ent.number);
                }
            }
        }

        // 2. Ring-buffered `ent.events[0..4]` tracked by `ent.event_sequence`.
        // `entityState_t.eventSequence` is an 8-bit unsigned netfield (`0..255`), so handle
        // wraparound identically to ET:Legacy `CG_CheckEvents`.
        let mut prev_seq = match slot {
            Some(idx) => self.last_entity_sequence[idx],
            None => self.extra_sequence.get(&ent.number).copied(),
        }
        .unwrap_or_else(|| (ent.event_sequence - MAX_PS_EVENTS as i32).max(0));

        if ent.event_sequence < prev_seq {
            prev_seq -= 1 << 8;
        }

        let start_seq = if ent.event_sequence - prev_seq > MAX_PS_EVENTS as i32 {
            ent.event_sequence - MAX_PS_EVENTS as i32
        } else {
            prev_seq
        };

        if ent.event_sequence > start_seq {
            for seq in start_seq..ent.event_sequence {
                let ring_slot = (seq as usize) & (MAX_PS_EVENTS - 1);
                let raw = ent.events[ring_slot];
                if raw != 0 {
                    let ev = self.decode(raw);
                    self.note_entity_event(ev, ent, origin);
                    self.emit_event(ev, ent.event_parms[ring_slot], ent, origin, ctx, out);
                }
            }
        }
        match slot {
            Some(idx) => self.last_entity_sequence[idx] = Some(ent.event_sequence),
            None => {
                self.extra_sequence.insert(ent.number, ent.event_sequence);
            }
        }
    }

    /// Dispatch server-only (non-predictable) events from an authoritative snapshot
    /// `playerState_t` (`skipped_snaps`, `snap`, `next_snap`) before client prediction can
    /// overwrite them in the 4-slot `ps.events[]` ring.
    ///
    /// High-rate predicted tools such as `WP_PLIERS` (which emits `EV_FIRE_WEAPON` every 50 ms)
    /// can advance `predicted_ps.event_sequence` by 3-4+ slots across unacknowledged usercmds,
    /// evicting server-injected events like `EV_GENERAL_SOUND(GAMESOUND_WORLD_BUILD)` or
    /// `EV_MG42_FIXED` before [`Self::dispatch_player_events`] inspects `predicted_ps`. Every
    /// event emitted here is remembered by `(seq_mod_256, raw, parm)` so
    /// [`Self::dispatch_player_events`] skips it if it also survives prediction.
    pub fn dispatch_authoritative_player_events(
        &mut self,
        ps: &PlayerState,
        ctx: &EventContext<'_>,
        out: &mut CGameOutput,
    ) {
        let Some((prev_client, prev_seq)) = self.last_auth_ps_seq else {
            self.last_auth_ps_seq = Some((ps.client_num, ps.event_sequence));
            return;
        };
        if prev_client != ps.client_num {
            self.last_auth_ps_seq = Some((ps.client_num, ps.event_sequence));
            self.auth_dispatched_events.fill(None);
            return;
        }

        let cur_seq = unwrap_ps_event_sequence(ps.event_sequence, prev_seq);
        if cur_seq <= prev_seq {
            return;
        }

        let max = MAX_PS_EVENTS as i32;
        let start_seq = prev_seq.max(cur_seq - max);
        for seq in start_seq..cur_seq {
            let ring_slot = (seq as usize) & (MAX_PS_EVENTS - 1);
            let raw = ps.events[ring_slot];
            if raw == 0 {
                continue;
            }
            let ev = self.decode(raw);
            if is_client_predictable_event(ev) {
                continue;
            }
            let parm = ps.event_parms[ring_slot];
            let dedup_slot = (seq as usize) & (MAX_PREDICTED_EVENTS - 1);
            self.auth_dispatched_events[dedup_slot] = Some((seq & 0xff, raw, parm));

            let synthetic_ent = EntityState {
                number: ps.client_num,
                client_num: ps.client_num,
                weapon: ps.weapon,
                origin: ps.origin,
                e_flags: ps.e_flags,
                ..EntityState::default()
            };
            self.player_event_log.push(PlayerEventRecord {
                event: ev,
                parm,
                weapon: ps.weapon,
                e_flags: ps.e_flags,
            });
            self.note_entity_event(ev, &synthetic_ent, ps.origin);
            self.emit_event(ev, parm, &synthetic_ent, ps.origin, ctx, out);
        }
        self.last_auth_ps_seq = Some((ps.client_num, cur_seq));
    }

    /// Decode and dispatch the local player's predictable events (`CG_CheckPlayerstateEvents`).
    ///
    /// Feed the *predicted* playerstate every frame: events raised by local prediction
    /// (footsteps, landings, weapon fire) play immediately, replays of already-issued sequence
    /// numbers are suppressed when the snapshot catches up, and an event the server changed
    /// inside the visible window is issued again. The first state seen (or a `clientNum`
    /// change) only primes the window, like `CG_TransitionPlayerState`.
    pub fn dispatch_player_events(
        &mut self,
        ps: &PlayerState,
        ctx: &EventContext<'_>,
        out: &mut CGameOutput,
    ) {
        let mut window = PlayerEventWindow::of(ps);
        let Some(ops) = self.last_ps else {
            self.last_ps = Some(window);
            return;
        };
        if ops.client_num != window.client_num {
            self.last_ps = Some(window);
            return;
        }
        window.event_sequence = unwrap_ps_event_sequence(window.event_sequence, ops.event_sequence);
        self.last_ps = Some(window);

        let (ps_events, len) = check_playerstate_events(&window, &ops);
        let has_switch_in_batch = ops.weapon != ps.weapon
            && ps_events[..len].iter().any(|&(_, raw, _)| {
                raw != 0
                    && matches!(
                        self.decode(raw),
                        EntityEvent::ChangeWeapon
                            | EntityEvent::ChangeWeapon2
                            | EntityEvent::WeaponSwitched
                    )
            });
        let mut active_weapon = if has_switch_in_batch {
            ops.weapon
        } else {
            ps.weapon
        };

        for &(seq, raw, parm) in &ps_events[..len] {
            let slot = (seq as usize) & (MAX_PREDICTED_EVENTS - 1);
            self.predictable_events[slot] = raw;
            self.issued_event_sequence = self.issued_event_sequence.wrapping_add(1);
            if raw != 0 {
                let ev = self.decode(raw);
                if ev == EntityEvent::WeaponSwitched {
                    active_weapon = ps.weapon;
                }
                // Preserve the event-time weapon across local prediction replay / server
                // corrections for sequence numbers we already observed, and across batched
                // weapon switches (`ChangeWeapon` / `ChangeWeapon2` / `WeaponSwitched`).
                let (stored_seq, stored_weapon) = self.predictable_event_weapons[slot];
                let event_weapon =
                    if seq < ops.event_sequence && stored_seq == seq && stored_weapon != 0 {
                        stored_weapon
                    } else {
                        active_weapon
                    };
                self.predictable_event_weapons[slot] = (seq, event_weapon);

                if matches!(ev, EntityEvent::ChangeWeapon | EntityEvent::ChangeWeapon2) {
                    active_weapon = ps.weapon;
                }

                // Skip server-only events already emitted by
                // `dispatch_authoritative_player_events` for this exact `(seq, event, parm)`.
                if !is_client_predictable_event(ev)
                    && self.auth_dispatched_events[slot] == Some((seq & 0xff, raw, parm))
                {
                    self.auth_dispatched_events[slot] = None;
                    continue;
                }

                // `cg_event.c:2433`: `EV_FIRE_WEAPON(B)` with a nonzero `eventParm` only stops
                // artillery sfx and must gate BEFORE weapon presentation, local recoil, and
                // `last_fired_weapon` updates.
                if matches!(ev, EntityEvent::FireWeapon | EntityEvent::FireWeaponB) && parm != 0 {
                    continue;
                }

                let synthetic_ent = EntityState {
                    number: ps.client_num,
                    client_num: ps.client_num,
                    weapon: event_weapon,
                    origin: ps.origin,
                    e_flags: ps.e_flags,
                    ..EntityState::default()
                };
                self.player_event_log.push(PlayerEventRecord {
                    event: ev,
                    parm,
                    weapon: event_weapon,
                    e_flags: ps.e_flags,
                });
                self.note_entity_event(ev, &synthetic_ent, ps.origin);
                self.emit_event(ev, parm, &synthetic_ent, ps.origin, ctx, out);
            }
        }
    }

    /// Number of local playerstate events issued so far (`cg.eventSequence`).
    #[must_use]
    pub const fn issued_player_event_count(&self) -> i32 {
        self.issued_event_sequence
    }

    /// Event last issued for predicted sequence number `seq` (`cg.predictableEvents[]`).
    #[must_use]
    pub const fn predictable_event(&self, seq: i32) -> i32 {
        self.predictable_events[(seq as usize) & (MAX_PREDICTED_EVENTS - 1)]
    }

    fn emit_event(
        &mut self,
        event: EntityEvent,
        parm: i32,
        ent: &EntityState,
        origin: Vec3,
        ctx: &EventContext<'_>,
        out: &mut CGameOutput,
    ) {
        self.emit_event_effects(event, parm, ent, origin, ctx, out);
        self.advance_footstep_counters();
    }

    fn emit_event_effects(
        &mut self,
        event: EntityEvent,
        parm: i32,
        ent: &EntityState,
        origin: Vec3,
        ctx: &EventContext<'_>,
        out: &mut CGameOutput,
    ) {
        match event {
            EntityEvent::None => {}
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
            | EntityEvent::Swim => {
                // `EV_FOOTSTEP` carries the `footstep_t` surface in `eventParm`;
                // `FOOTSTEP_TOTAL` means silent. Vanilla's per-surface `EV_FOOTSTEP_*` name it.
                if event == EntityEvent::Footstep && parm == FOOTSTEP_TOTAL {
                    return;
                }
                let surface = match event {
                    EntityEvent::Footstep => parm,
                    EntityEvent::FootstepMetal => 1,
                    EntityEvent::FootstepWood => 2,
                    EntityEvent::FootstepGrass => 3,
                    EntityEvent::FootstepGravel => 4,
                    EntityEvent::FootstepRoof => 6,
                    EntityEvent::FootstepSnow => 7,
                    EntityEvent::FootstepCarpet => 8,
                    _ => FOOTSTEP_SPLASH,
                };
                // `cgs.media.footsteps[surface][footstepcnt]` on `CHAN_BODY`: four clips per
                // surface (`EV_FOOTSPLASH` cycles its own counter); `FOOTSTEP_NORMAL` is the
                // character's (stone) footsteps.
                let variant = if event == EntityEvent::Footsplash {
                    self.splash_footstep_cnt
                } else {
                    self.footstep_cnt
                };
                let name = usize::try_from(surface)
                    .ok()
                    .and_then(|s| FOOTSTEP_SOUND_NAMES.get(s))
                    .unwrap_or(&FOOTSTEP_SOUND_NAMES[0]);
                let path = format!("sound/player/footsteps/{name}{}.wav", variant + 1);
                start_sound(out, ent.number, CHAN_BODY, 0, &path, origin, 1.0);
                if surface == 7 {
                    out.decals.push(CGameDecalEvent {
                        kind: DecalKind::Footprint,
                        origin,
                        normal: Vec3::Z,
                        radius: 6.0,
                    });
                }
            }
            EntityEvent::FallShort
            | EntityEvent::FallMedium
            | EntityEvent::FallFar
            | EntityEvent::FallNdie
            | EntityEvent::FallDmg10
            | EntityEvent::FallDmg15
            | EntityEvent::FallDmg25
            | EntityEvent::FallDmg50 => {
                // `cgs.media.landSound[eventParm]` (the `footstep_t` landed on; `FOOTSTEP_TOTAL`
                // = silent) on `CHAN_AUTO`, plus `landHurt` for the damaging falls.
                if parm != FOOTSTEP_TOTAL {
                    let name = usize::try_from(parm)
                        .ok()
                        .and_then(|s| FOOTSTEP_SOUND_NAMES.get(s))
                        .unwrap_or(&FOOTSTEP_SOUND_NAMES[0]);
                    let path = format!("sound/player/footsteps/{name}_jump.wav");
                    start_sound(out, ent.number, CHAN_AUTO, 0, &path, origin, 1.0);
                }
                if event != EntityEvent::FallShort {
                    start_sound(
                        out,
                        ent.number,
                        CHAN_AUTO,
                        0,
                        "sound/player/land_hurt.wav",
                        origin,
                        1.0,
                    );
                }
            }
            EntityEvent::WaterTouch
            | EntityEvent::WaterLeave
            | EntityEvent::WaterUnder
            | EntityEvent::WaterClear => {
                // `watrInSound` / `watrOutSound` / `watrUnSound` on `CHAN_AUTO`; surfacing after
                // running out of air (`eventParm`) also gasps.
                let sound = match event {
                    EntityEvent::WaterTouch => "sound/player/water_in.wav",
                    EntityEvent::WaterUnder => "sound/player/water_un.wav",
                    _ => "sound/player/water_out.wav",
                };
                start_sound(out, ent.number, CHAN_AUTO, 0, sound, origin, 1.0);
                if event == EntityEvent::WaterClear && parm != 0 {
                    start_sound(
                        out,
                        ent.number,
                        CHAN_AUTO,
                        0,
                        "sound/player/gasp.wav",
                        origin,
                        1.0,
                    );
                }
                out.vfx.push(CGameVfxEvent {
                    kind: VfxKind::WaterSplash,
                    origin,
                    direction_or_end: Vec3::Z,
                    scale: 1.0,
                    color: [0.85, 0.92, 1.0, 0.8],
                    duration_ms: 400,
                });
            }
            EntityEvent::ItemPickup | EntityEvent::ItemPickupQuiet => {
                if event == EntityEvent::ItemPickup
                    && let Some(item) = item_by_index_for(parm, ctx.game_profile.is_legacy())
                    && !item.pickup_sound.is_empty()
                {
                    start_sound(
                        out,
                        ent.number,
                        CHAN_AUTO,
                        0,
                        item.pickup_sound,
                        origin,
                        1.0,
                    );
                }
            }
            EntityEvent::GlobalItemPickup => {
                if let Some(item) = item_by_index_for(parm, ctx.game_profile.is_legacy())
                    && !item.pickup_sound.is_empty()
                {
                    start_sound(
                        out,
                        ent.number,
                        CHAN_AUTO,
                        0,
                        item.pickup_sound,
                        origin,
                        1.0,
                    );
                }
            }
            // Vanilla `EV_EMPTYCLIP` (out of ammo with a reload pending) clicks like `EV_NOAMMO`.
            // `cg_weapons[weapon].noAmmoSound` on `CHAN_AUTO` (ET:Legacy plays it on
            // `EV_WEAPONSWITCHED` too).
            EntityEvent::NoAmmo | EntityEvent::WeaponSwitched | EntityEvent::EmptyClip => {
                let weapon = WeaponId::from_i32(ent.weapon).unwrap_or(WeaponId::None);
                let sound = ctx
                    .weapon_assets
                    .no_ammo_sound(weapon)
                    .unwrap_or("sound/weapons/misc/fire_dry.wav");
                start_sound(out, ent.number, CHAN_AUTO, 0, sound, origin, 1.0);
            }
            EntityEvent::FillClip => {
                // `reloadFastSound` with Light Weapons level 2 (`SK_LIGHT_WEAPONS_FASTER_RELOAD`)
                // on a `WEAPON_ATTRIBUT_FAST_RELOAD` weapon, else `reloadSound`; `SND_PAUSABLE`
                // so death / `EV_STOPSTREAMINGSOUND` kills it.
                let weapon = WeaponId::from_i32(ent.weapon).unwrap_or(WeaponId::None);
                let client = if (0..64).contains(&ent.client_num) {
                    ent.client_num
                } else {
                    0
                };
                let fast = ctx
                    .players
                    .get(&client)
                    .is_some_and(|p| p.skill_levels[SkillCategory::LightWeapons as usize] >= 2)
                    && has_fast_reload(weapon);
                let fast_sound = fast
                    .then(|| ctx.weapon_assets.get_override(weapon))
                    .flatten()
                    .and_then(|ov| ov.reload_fast_sound.as_deref());
                if let Some(sound) = fast_sound.or_else(|| ctx.weapon_assets.reload_sound(weapon)) {
                    start_sound(
                        out,
                        ent.number,
                        CHAN_WEAPON,
                        SND_PAUSABLE,
                        sound,
                        origin,
                        1.0,
                    );
                }
            }
            EntityEvent::FireWeapon
            | EntityEvent::FireWeaponB
            | EntityEvent::FireWeaponLastShot
            | EntityEvent::Mg42Fire
            | EntityEvent::MountedMg42Fire => {
                // `EV_FIRE_WEAPON(B)` with `eventParm` only stops artillery sfx (`cg_event.c`).
                if matches!(event, EntityEvent::FireWeapon | EntityEvent::FireWeaponB) && parm != 0
                {
                    return;
                }
                // `CG_FireWeapon` / `CG_AddWeapon`: nothing (no fire audio, muzzle flash, brass
                // ejection, or dynamic light) while zoomed in with binoculars (`EF_ZOOMING`).
                if ent.e_flags & EF_ZOOMING != 0 {
                    return;
                }
                let mounted = matches!(event, EntityEvent::Mg42Fire | EntityEvent::MountedMg42Fire)
                    || is_player_mounted(ent.e_flags);
                let browning_tank = mounted
                    && (ent.e_flags & EF_MOUNTEDTANK != 0 || event == EntityEvent::MountedMg42Fire)
                    && is_mounted_tank_browning(ctx, ent.number);
                let weapon = if mounted {
                    if browning_tank {
                        WeaponId::MobileBrowning
                    } else {
                        WeaponId::MobileMg42
                    }
                } else {
                    WeaponId::from_i32(ent.weapon).unwrap_or(WeaponId::Mp40)
                };
                let def = weapon.def();
                let hand = if mounted {
                    ShotHand::Mounted
                } else if event == EntityEvent::FireWeaponB {
                    ShotHand::AkimboLeft
                } else {
                    ShotHand::Main
                };
                out.shots.push(CGameShotEvent {
                    shooter_entity_num: ent.number,
                    weapon,
                    hand,
                    e_flags: ent.e_flags,
                    origin,
                    last_shot: event == EntityEvent::FireWeaponLastShot,
                    mounted,
                });
                let (fire, echo) = if mounted {
                    if ent.e_flags & EF_AAGUN_ACTIVE != 0 {
                        (Some("sound/vehicles/misc/20mm_fire.wav".to_owned()), None)
                    } else if browning_tank {
                        (
                            Some("sound/weapons/browning/browning_fire.wav".to_owned()),
                            Some("sound/weapons/browning/browning_far.wav".to_owned()),
                        )
                    } else {
                        (
                            Some("sound/weapons/mg42/mg42_fire.wav".to_owned()),
                            Some("sound/weapons/mg42/mg42_far.wav".to_owned()),
                        )
                    }
                } else {
                    let rand = self.rand();
                    weapon_fire_sounds(
                        ctx.weapon_assets,
                        weapon,
                        event == EntityEvent::FireWeaponLastShot,
                        rand,
                    )
                };
                if let Some(fire) = fire {
                    out.audio.push(CGameAudioEvent::Spatial {
                        sound_path: fire,
                        origin,
                        entity_num: Some(ent.number),
                        volume: 1.0,
                        max_distance: SOUND_RANGE_DEFAULT,
                    });
                    if let Some(echo) = echo {
                        let to_gun = origin - ctx.view_origin;
                        let dist = to_gun.length();
                        if dist > 512.0 && dist < 4096.0 {
                            let stick = ctx.view_origin + to_gun / dist * 64.0;
                            start_fixed_sound(out, &echo, stick, 1.0);
                        }
                    }
                }
                let is_flame = weapon == WeaponId::Flamethrower;
                out.vfx.push(CGameVfxEvent {
                    kind: if is_flame {
                        VfxKind::FlameStream
                    } else {
                        VfxKind::MuzzleFlash
                    },
                    origin,
                    direction_or_end: Vec3::X,
                    scale: if weapon == WeaponId::Panzerfaust {
                        1.8
                    } else {
                        1.0
                    },
                    color: [1.0, 0.82, 0.45, 1.0],
                    duration_ms: 60,
                });
                if !is_flame && (mounted || def.clip_size > 1) {
                    out.vfx.push(CGameVfxEvent {
                        kind: VfxKind::BrassEject,
                        origin,
                        direction_or_end: Vec3::new(0.0, 1.0, 0.4),
                        scale: 1.0,
                        color: [0.95, 0.78, 0.35, 1.0],
                        duration_ms: 450,
                    });
                }
                out.lights.push(CGameLightEvent {
                    origin,
                    color: [1.0, 0.75, 0.35],
                    radius: if weapon == WeaponId::Panzerfaust {
                        260.0
                    } else {
                        160.0
                    },
                    duration_ms: 75,
                });
            }
            EntityEvent::NoFireUnderwater => {
                start_sound(
                    out,
                    ent.number,
                    CHAN_WEAPON,
                    0,
                    "sound/weapons/misc/fire_water.wav",
                    origin,
                    1.0,
                );
            }
            EntityEvent::Bullet => {
                // `cg_event.c:2548-2550`: `Bullet_Fire_Extended` passes `&hitType` to
                // `G_DamageExt` and carries the attacker's hit confirmation directly on the
                // `EV_BULLET` temp entity (`otherEntityNum` = shooter, `modelindex` = hitType)
                // instead of emitting `EV_PLAYER_HIT`. Play it before `CG_Bullet`.
                if let Some(kind) = HitEventKind::from_wire(ent.modelindex) {
                    out.hits.push(CGameHitEvent {
                        attacker_client_num: ent.other_entity_num,
                        kind,
                    });
                }
                // `CG_Bullet(weapon, es->pos.trBase, otherEntityNum, otherEntityNum2)`: the
                // impact is the temp entity itself, the shooter `otherEntityNum`, the victim
                // `otherEntityNum2` (a client = flesh). Nothing while the shooter is zoomed in
                // with binoculars.
                let impact = origin;
                let shooter = ent.other_entity_num;
                let flesh = (0..64).contains(&ent.other_entity_num2);
                let shooter_zoomed = (shooter == ctx.local_client_num
                    && ctx.view_e_flags & EF_ZOOMING != 0)
                    || ctx
                        .entities
                        .iter()
                        .any(|e| e.number == shooter && e.e_flags & EF_ZOOMING != 0);
                if shooter_zoomed {
                    return;
                }
                let muzzle = muzzle_point(ctx, shooter);
                if let Some(muzzle) = muzzle {
                    // Sten / MP34 draw no tracer on a miss.
                    let no_tracer = !flesh
                        && matches!(
                            WeaponId::from_i32(ent.weapon),
                            Some(WeaponId::Sten | WeaponId::Mp34)
                        );
                    if !no_tracer {
                        out.vfx.push(CGameVfxEvent {
                            kind: VfxKind::BulletTracer,
                            origin: muzzle,
                            direction_or_end: impact,
                            scale: 1.0,
                            color: [1.0, 0.9, 0.6, 0.9],
                            duration_ms: 90,
                        });
                    }
                }
                // Better bullet marks: the impact faces back along the shot (surface flags are
                // resolved client-side by re-tracing the BSP).
                let normal = muzzle.map_or(Vec3::Z, |m| -(impact - m).normalize_or(Vec3::NEG_Z));
                emit_bullet_impact(out, impact, normal, flesh, 0);
                // `CG_MissileHitWall`'s bullet `impactSound` for the surface hit (`.weap`
                // override first, falling back to stock clips and `impactSoundVolume 64`).
                let weapon = WeaponId::from_i32(ent.weapon).unwrap_or(WeaponId::None);
                let surface = if flesh {
                    Some(SoundSurface::Flesh)
                } else {
                    bullet_impact_surface(ctx, shooter, impact)
                };
                if let Some(surface) = surface {
                    let (sound, volume) = resolve_bullet_impact_sound(
                        ctx.weapon_assets,
                        weapon,
                        surface,
                        self.rand(),
                    );
                    start_fixed_sound(out, &sound, impact, volume);
                }
            }
            // Vanilla's bullet impacts (`Bullet_Fire_Extended`): the temp entity sits at the
            // impact point, `eventParm` is the reflected direction (wall) or the victim (flesh).
            EntityEvent::BulletHitWall => {
                emit_bullet_impact(out, origin, decode_byte_dir(parm), false, 0);
                let weapon = WeaponId::from_i32(ent.weapon).unwrap_or(WeaponId::None);
                let surface = bullet_impact_surface(ctx, ent.other_entity_num, origin);
                if let Some(surface) = surface {
                    let (sound, volume) = resolve_bullet_impact_sound(
                        ctx.weapon_assets,
                        weapon,
                        surface,
                        self.rand(),
                    );
                    start_fixed_sound(out, &sound, origin, volume);
                }
            }
            EntityEvent::BulletHitFlesh => {
                emit_bullet_impact(out, origin, Vec3::Z, true, 0);
                let weapon = WeaponId::from_i32(ent.weapon).unwrap_or(WeaponId::None);
                let (sound, volume) = resolve_bullet_impact_sound(
                    ctx.weapon_assets,
                    weapon,
                    SoundSurface::Flesh,
                    self.rand(),
                );
                start_fixed_sound(out, &sound, origin, volume);
            }
            EntityEvent::Railtrail => {
                out.vfx.push(CGameVfxEvent {
                    kind: VfxKind::RailTrail,
                    origin: ent.origin2,
                    direction_or_end: origin,
                    scale: 1.0,
                    color: [0.9, 0.95, 1.0, 0.85],
                    duration_ms: 350,
                });
            }
            EntityEvent::MissileHit
            | EntityEvent::MissileMiss
            | EntityEvent::MissileMissSmall
            | EntityEvent::MissileMissLarge => {
                let normal = decode_byte_dir(parm);
                let raw_weapon = WeaponId::from_i32(ent.weapon).unwrap_or(WeaponId::None);
                // `Weapon_Knife` sends `EV_MISSILE_MISS` (ground/wall) and `EV_MISSILE_HIT`
                // (player). In both WolfET 2.60b (`CG_MissileHitWall` / `CG_MissileHitPlayer`)
                // and ET:Legacy (`weapons/knife.weap` + `particles/melee.particle`), melee
                // impacts never produce an explosion, scorch mark, or dynamic light.
                if matches!(event, EntityEvent::MissileHit | EntityEvent::MissileMiss)
                    && is_melee_weapon(raw_weapon)
                {
                    if event == EntityEvent::MissileHit {
                        out.vfx.push(CGameVfxEvent {
                            kind: VfxKind::BloodImpact,
                            origin,
                            direction_or_end: normal,
                            scale: 0.9,
                            color: [0.7, 0.05, 0.05, 0.95],
                            duration_ms: 250,
                        });
                        out.decals.push(CGameDecalEvent {
                            kind: DecalKind::BloodSplatter,
                            origin,
                            normal,
                            radius: 8.0,
                        });
                        let (sound, volume) = resolve_knife_impact_sound(
                            ctx.weapon_assets,
                            raw_weapon,
                            SoundSurface::Flesh,
                            self.rand(),
                        );
                        start_fixed_sound(out, &sound, origin, volume);
                        return;
                    }
                    let underwater = ctx
                        .clipmap
                        .is_some_and(|c| c.point_contents(origin, 0) & CONTENTS_WATER != 0);
                    if underwater {
                        out.vfx.push(CGameVfxEvent {
                            kind: VfxKind::WaterSplash,
                            origin,
                            direction_or_end: if normal.length_squared() > 0.0 {
                                normal
                            } else {
                                Vec3::Z
                            },
                            scale: 0.75,
                            color: [0.85, 0.92, 1.0, 0.6],
                            duration_ms: 250,
                        });
                    } else {
                        // Subtle melee surface puff (`melee.particle`: `CG_ParticleImpactSmokePuff`
                        // + `CG_AddBulletParticles` at speed 20, count 3..8; routed by
                        // `vfx::routing` via its low scale to `SpawnVfxEvent::MeleeImpact`).
                        out.vfx.push(CGameVfxEvent {
                            kind: VfxKind::ImpactSparks,
                            origin,
                            direction_or_end: normal,
                            scale: 0.25,
                            color: [1.0, 0.85, 0.4, 1.0],
                            duration_ms: 200,
                        });
                        // `knife.weap`: `impactMark "gfx/damage/bullet_mrk"`, `impactMarkRadius 1`
                        // (`1 + crandom()`), `impactMarkMaxRange 384`; 2.60b: `1 + rand() % 2`.
                        if (origin - ctx.view_origin).length_squared()
                            < MELEE_IMPACT_MARK_MAX_RANGE * MELEE_IMPACT_MARK_MAX_RANGE
                        {
                            out.decals.push(CGameDecalEvent {
                                kind: DecalKind::BulletHole,
                                origin,
                                normal,
                                radius: 1.5,
                            });
                        }
                    }
                    let surface = if underwater {
                        SoundSurface::Water
                    } else {
                        SoundSurface::Default
                    };
                    let (sound, volume) = resolve_knife_impact_sound(
                        ctx.weapon_assets,
                        raw_weapon,
                        surface,
                        self.rand(),
                    );
                    start_fixed_sound(out, &sound, origin, volume);
                    return;
                }
                // `CG_MissileHitWall` / `CG_MissileHitPlayer`: only explosive ordnance detonates
                // on `EV_MISSILE_MISS` / `EV_MISSILE_HIT` (`default: break;` in WolfET 2.60b;
                // non-explosive tools, supplies, smokebombs, flamethrower, and unknown weapons
                // never trigger an explosion, scorch decal, or light).
                if matches!(event, EntityEvent::MissileHit | EntityEvent::MissileMiss)
                    && !is_explosive_missile_weapon(raw_weapon)
                {
                    if event == EntityEvent::MissileHit {
                        out.vfx.push(CGameVfxEvent {
                            kind: VfxKind::BloodImpact,
                            origin,
                            direction_or_end: normal,
                            scale: 0.9,
                            color: [0.7, 0.05, 0.05, 0.95],
                            duration_ms: 250,
                        });
                    }
                    return;
                }
                out.vfx.push(CGameVfxEvent {
                    kind: VfxKind::Explosion,
                    origin,
                    direction_or_end: normal,
                    scale: explosion_vfx_scale(event, ent.weapon),
                    color: [1.0, 0.65, 0.2, 1.0],
                    duration_ms: 650,
                });
                out.decals.push(CGameDecalEvent {
                    kind: DecalKind::BlastScorch,
                    origin,
                    normal,
                    radius: 36.0,
                });
                out.lights.push(CGameLightEvent {
                    origin,
                    color: [1.0, 0.55, 0.18],
                    radius: 380.0,
                    duration_ms: 300,
                });
                // `CG_MissileHitWall`: the weapon's `impactSound` (water clip when the blast is
                // submerged), plus its `far` clip `impactSoundRange` units from the viewer for
                // blasts 1200..8000 away. `EV_MISSILE_MISS_SMALL` is `sfx_rockexp`.
                let weapon = if event == EntityEvent::MissileMissLarge
                    && !matches!(
                        WeaponId::from_i32(ent.weapon),
                        Some(WeaponId::Artillery | WeaponId::Airstrike | WeaponId::SmokeMarker)
                    ) {
                    WeaponId::VeryBigExplosion
                } else {
                    WeaponId::from_i32(ent.weapon).unwrap_or(WeaponId::None)
                };
                let variant = self.rand();
                if event == EntityEvent::MissileMissSmall {
                    start_fixed_sound(out, "sound/weapons/rocket/rocket_expl.wav", origin, 1.0);
                } else {
                    let underwater = event != EntityEvent::MissileHit
                        && ctx
                            .clipmap
                            .is_some_and(|c| c.point_contents(origin, 0) & CONTENTS_WATER != 0);
                    let surface = if underwater {
                        SoundSurface::Water
                    } else if event == EntityEvent::MissileHit {
                        SoundSurface::Flesh
                    } else {
                        SoundSurface::Default
                    };
                    if let Some((sound, far, range, volume)) = resolve_explosion_sounds(
                        ctx.weapon_assets,
                        weapon,
                        surface,
                        underwater,
                        variant,
                    ) {
                        start_fixed_sound(out, &sound, origin, volume);
                        if let Some(far) = far {
                            let to_blast = origin - ctx.view_origin;
                            let dist = to_blast.length();
                            if dist > 1200.0 && dist < 8000.0 {
                                let stick = ctx.view_origin + to_blast / dist * range;
                                start_fixed_sound(out, &far, stick, 1.0);
                            }
                        }
                    }
                }
            }
            EntityEvent::MortarImpact | EntityEvent::MortarMiss => {
                // `CG_MortarImpact` / `CG_MortarMiss` only record HUD impact markers for the
                // mortar operator; the actual shell blast, scorch decal, dynamic light, and sound
                // come from `EV_MISSILE_MISS`.
            }
            EntityEvent::GrenadeBounce => {
                // `CG_GetSoundSurfaceIndex(BG_SurfaceForFootstep(es->eventParm))` against `.weap`
                // `missileBouncingSound` (with stock fallback when no `.weap` table is loaded).
                let weapon = WeaponId::from_i32(ent.weapon).unwrap_or(WeaponId::None);
                let surface = sound_surface_from_flags(bg_surface_for_footstep(parm));
                let variant = self.rand();
                let sound = ctx
                    .weapon_assets
                    .missile_bouncing_sound(weapon, surface, variant as usize)
                    .map(str::to_owned)
                    .or_else(|| grenade_bounce_sound(weapon, surface, variant));
                if let Some(sound) = sound {
                    start_sound(out, ent.number, CHAN_AUTO, 0, &sound, origin, 1.0);
                }
            }
            EntityEvent::GeneralSound | EntityEvent::GeneralSoundVolume => {
                // `trap_S_StartSoundVControl(NULL, es->number, CHAN_VOICE, sound, 255 /
                // onFireStart)`; script names play through `.sounds`.
                if let Some(path) = ctx.game_sound(parm) {
                    let volume = if event == EntityEvent::GeneralSoundVolume {
                        vcontrol_volume(ent.on_fire_start)
                    } else {
                        1.0
                    };
                    start_sound(out, ent.number, CHAN_VOICE, 0, path, origin, volume);
                }
            }
            EntityEvent::GlobalSound
            | EntityEvent::GlobalClientSound
            | EntityEvent::GlobalTeamSound => {
                // `EV_GLOBAL_TEAM_SOUND` is for the viewed player's team (`es->teamNum`),
                // `EV_GLOBAL_CLIENT_SOUND` for the viewed client only (`es->teamNum` holds it).
                let audible = match event {
                    EntityEvent::GlobalTeamSound => ctx.local_team as i32 == ent.team_num,
                    EntityEvent::GlobalClientSound => ctx.local_client_num == ent.team_num,
                    _ => true,
                };
                if audible && let Some(path) = ctx.game_sound(parm) {
                    out.audio.push(CGameAudioEvent::Global {
                        sound_path: path.to_owned(),
                        volume: 1.0,
                    });
                }
            }
            EntityEvent::StopStreamingSound => {
                // `trap_S_StartSoundEx(NULL, es->number, CHAN_WEAPON, 0, SND_CUTOFF_ALL)`: kill
                // the weapon sound (a reload in progress), nothing else.
                start_sound(
                    out,
                    ent.number,
                    CHAN_WEAPON,
                    SND_CUTOFF_ALL,
                    "",
                    origin,
                    1.0,
                );
            }
            EntityEvent::Pain => {
                // `CG_PainEvent`: only updates the twitch animation timer (`pe.painTime`,
                // `pe.painDirection`); no sound, no blood puff, and no blood decals in ET.
            }
            EntityEvent::GibPlayer => {
                // Vanilla W:ET 2.60b attaches `EV_GIB_PLAYER` directly to the player / corpse
                // entity (`cent->currentState.number`); ET:Legacy sends a temp entity with
                // `otherEntityNum` naming the body and `weapon != 0` flagging a heavy direct gib.
                let is_temp = ent.e_type >= et_events_base(self.profile);
                let body_entity_num = if is_temp {
                    ent.other_entity_num
                } else {
                    ent.number
                };
                out.gibs.push(CGameGibEvent {
                    body_entity_num,
                    origin,
                    dir: decode_byte_dir(parm),
                    heavy_direct_gib: is_temp && ent.weapon != 0,
                });
                // `trap_S_StartSound(es->pos.trBase, -1, CHAN_AUTO, cgs.media.gibSound)`.
                start_fixed_sound(out, "sound/player/gib.wav", origin, 1.0);
            }
            EntityEvent::Smoke => {
                out.vfx.push(CGameVfxEvent {
                    kind: VfxKind::SmokePlume,
                    origin,
                    direction_or_end: Vec3::Z,
                    scale: 2.0,
                    color: [0.75, 0.75, 0.75, 0.85],
                    duration_ms: 3000,
                });
            }
            EntityEvent::Spark | EntityEvent::SparksElectric => {
                // `CG_ParticleSparks` / `EV_SPARKS_ELECTRIC`: pure ambient/electric sparks
                // (distinct hot-gold tint so `vfx::routing` routes them directly to sparks
                // without re-tracing into BSP stone dust or 3D debris chunks).
                let dir = if ent.angles.length_squared() > 0.0 {
                    ent.angles.normalize_or_zero()
                } else {
                    decode_byte_dir(parm)
                };
                out.vfx.push(CGameVfxEvent {
                    kind: VfxKind::ImpactSparks,
                    origin,
                    direction_or_end: dir,
                    scale: 1.0,
                    color: [1.0, 0.92, 0.65, 1.0],
                    duration_ms: 250,
                });
            }
            EntityEvent::Obituary => {
                let victim = ent.other_entity_num;
                let attacker = ent.other_entity_num2;
                let means = MeansOfDeath::from_i32(parm);
                let victim_name = ctx
                    .players
                    .get(&victim)
                    .map(|p| p.clean_name.clone())
                    .unwrap_or_else(|| format!("Player {victim}"));
                let is_world = !(0..64).contains(&attacker);
                let is_suicide = !is_world && attacker == victim;
                let attacker_client_num = if is_world { None } else { Some(attacker) };
                let attacker_name = attacker_client_num.map(|a| {
                    ctx.players
                        .get(&a)
                        .map(|p| p.clean_name.clone())
                        .unwrap_or_else(|| format!("Player {a}"))
                });

                // The HUD renders obituary popups from the kill feed (no separate alert).
                out.kill_feed.push(CGameKillFeedEntry {
                    timestamp_ms: ctx.server_time_ms,
                    attacker_client_num,
                    attacker_name,
                    victim_client_num: victim,
                    victim_name,
                    means_of_death: means,
                    is_suicide,
                    // `deathType = ent->loopSound ? PM_DEATH_HEADSHOT : PM_DEATH`.
                    headshot: ent.loop_sound != 0,
                    weapon: WeaponId::from_i32(ent.weapon).unwrap_or_default(),
                });
            }
            // Combat & weapon feedback.
            EntityEvent::WeapOverheat => {
                // `cg_event.c:2316`: mounted gunners play `hWeaponHeatSnd` / `hWeaponHeatSnd_2`
                // regardless of their handheld `ent.weapon`; handheld guns use `overheatSound`.
                let sound = if is_player_mounted(ent.e_flags) {
                    if ent.e_flags & EF_MOUNTEDTANK != 0
                        && is_mounted_tank_browning(ctx, ent.number)
                    {
                        "sound/weapons/browning/browning_heat.wav"
                    } else {
                        "sound/weapons/mg42/mg42_heat.wav"
                    }
                } else {
                    let weapon = WeaponId::from_i32(ent.weapon).unwrap_or(WeaponId::MobileMg42);
                    ctx.weapon_assets
                        .get_override(weapon)
                        .and_then(|ov| ov.overheat_sound.as_deref())
                        .unwrap_or_else(|| overheat_sound_path(weapon))
                };
                start_sound(out, ent.number, CHAN_AUTO, 0, sound, origin, 1.0);
                out.vfx.push(CGameVfxEvent {
                    kind: VfxKind::SmokePlume,
                    origin,
                    direction_or_end: Vec3::Z,
                    scale: 0.4,
                    color: [0.85, 0.85, 0.85, 0.65],
                    duration_ms: 900,
                });
            }
            EntityEvent::ChangeWeapon | EntityEvent::ChangeWeapon2 => {
                // `selectSound` on `CHAN_AUTO`; `EV_CHANGE_WEAPON_2` plays the alternate weapon's
                // `switchSound` (`cg_weapons[GetWeaponTableData(es->weapon)->weapAlts].switchSound`)
                // on `CHAN_WEAPON`.
                start_sound(
                    out,
                    ent.number,
                    CHAN_AUTO,
                    0,
                    "sound/weapons/misc/change.wav",
                    origin,
                    1.0,
                );
                if event == EntityEvent::ChangeWeapon2
                    && let Some(alt) = WeaponId::from_i32(weapon_entry(ent.weapon).weap_alts)
                        .filter(|&w| w != WeaponId::None)
                {
                    let switch = ctx
                        .weapon_assets
                        .get_override(alt)
                        .and_then(|ov| ov.switch_sound.as_deref())
                        .or_else(|| weapon_switch_sound_path(alt));
                    if let Some(switch) = switch
                        && !switch.is_empty()
                    {
                        start_sound(out, ent.number, CHAN_WEAPON, 0, switch, origin, 1.0);
                    }
                }
            }
            EntityEvent::GunSparks => {
                // `CG_AddBulletParticles(origin, angles, ...)`: pure sparks (routed via hot-gold
                // tint so mid-air/gun sparks never turn into BSP stone dust or 3D debris).
                let dir = if ent.angles.length_squared() > 0.0 {
                    ent.angles.normalize_or_zero()
                } else if ent.angles2.length_squared() > 0.0 {
                    ent.angles2.normalize_or_zero()
                } else {
                    decode_byte_dir(parm)
                };
                out.vfx.push(CGameVfxEvent {
                    kind: VfxKind::ImpactSparks,
                    origin,
                    direction_or_end: dir,
                    scale: 0.9,
                    color: [1.0, 0.92, 0.65, 1.0],
                    duration_ms: 220,
                });
            }
            EntityEvent::FlamethrowerEffect => {
                // `cg_event.c:2692`: `CG_FireFlameChunks(cent, origin, apos.trBase, 0.6f, qtrue)`.
                // `apos.trBase` carries Euler angles `[pitch, yaw, roll]` in degrees.
                let (dir, _, _) = etgold_physics::angle_vectors(ent.apos.tr_base);
                out.vfx.push(CGameVfxEvent {
                    kind: VfxKind::FlameStream,
                    origin,
                    direction_or_end: dir,
                    scale: 1.2,
                    color: [1.0, 0.55, 0.15, 0.95],
                    duration_ms: 350,
                });
                out.lights.push(CGameLightEvent {
                    origin,
                    color: [1.0, 0.55, 0.15],
                    radius: 220.0,
                    duration_ms: 140,
                });
                out.audio.push(CGameAudioEvent::Spatial {
                    sound_path: "sound/weapons/flamethrower/flame_burn.wav".to_owned(),
                    origin,
                    entity_num: Some(ent.number),
                    volume: 0.75,
                    max_distance: 896.0,
                });
            }
            EntityEvent::Spinup => {
                let weapon = WeaponId::from_i32(ent.weapon).unwrap_or(WeaponId::None);
                let sound = ctx
                    .weapon_assets
                    .spinup_sound(weapon)
                    .unwrap_or("sound/weapons/rocket/rocket_charge.wav");
                start_sound(out, ent.number, CHAN_AUTO, 0, sound, origin, 1.0);
            }
            EntityEvent::FireWeaponAaGun => {
                if ent.e_flags & EF_ZOOMING != 0 {
                    return;
                }
                out.shots.push(CGameShotEvent {
                    shooter_entity_num: ent.number,
                    weapon: WeaponId::MobileMg42,
                    hand: ShotHand::Mounted,
                    e_flags: ent.e_flags | EF_AAGUN_ACTIVE,
                    origin,
                    last_shot: false,
                    mounted: true,
                });
                out.audio.push(CGameAudioEvent::Spatial {
                    sound_path: "sound/vehicles/misc/20mm_fire.wav".to_owned(),
                    origin,
                    entity_num: Some(ent.number),
                    volume: 1.0,
                    max_distance: 3200.0,
                });
                out.vfx.push(CGameVfxEvent {
                    kind: VfxKind::MuzzleFlash,
                    origin,
                    direction_or_end: Vec3::X,
                    scale: 1.6,
                    color: [1.0, 0.82, 0.4, 1.0],
                    duration_ms: 85,
                });
                out.lights.push(CGameLightEvent {
                    origin,
                    color: [1.0, 0.72, 0.3],
                    radius: 280.0,
                    duration_ms: 90,
                });
            }
            EntityEvent::Mg42Fixed => {
                // `cg_event.c:2366`: `GAMESOUND_WORLD_MG_CONSTRUCTED` on `CHAN_WEAPON` only.
                start_sound(
                    out,
                    ent.number,
                    CHAN_WEAPON,
                    0,
                    "sound/world/mg_constructed.wav",
                    origin,
                    1.0,
                );
            }
            EntityEvent::MortarEfx => {
                // `CG_MortarEFX` (`cg_weapons.c:4629`): `density & 1` spawns a subtle smoke puff,
                // `density & 2` spawns the muzzle flash + 320-unit white dlight; no sound.
                if ent.density & 1 != 0 {
                    out.vfx.push(CGameVfxEvent {
                        kind: VfxKind::SmokePlume,
                        origin,
                        direction_or_end: Vec3::Z,
                        scale: 0.4,
                        color: [0.8, 0.8, 0.8, 0.45],
                        duration_ms: 500,
                    });
                }
                if ent.density & 2 != 0 {
                    out.vfx.push(CGameVfxEvent {
                        kind: VfxKind::MuzzleFlash,
                        origin,
                        direction_or_end: Vec3::Z,
                        scale: 1.4,
                        color: [1.0, 1.0, 1.0, 1.0],
                        duration_ms: 120,
                    });
                    out.lights.push(CGameLightEvent {
                        origin,
                        color: [1.0, 1.0, 1.0],
                        radius: 320.0,
                        duration_ms: 120,
                    });
                }
            }
            EntityEvent::PlayerHit => {
                // `cg_event.c:3025-3027`: `CG_PlayHitSound(es->clientNum, es->eventParm)` for
                // non-bullet damage (`G_DamageExt` calls `G_AddEvent(attacker, EV_PLAYER_HIT,
                // hitEventType)`, which arrives on `ps.events[]` for the attacker/spectator).
                // World blood and flesh impacts belong to `EV_BULLET`.
                if let Some(kind) = HitEventKind::from_wire(parm) {
                    out.hits.push(CGameHitEvent {
                        attacker_client_num: ent.client_num,
                        kind,
                    });
                }
            }
            EntityEvent::PlayerRevive => {
                // `cg_event.c:3028-3044`: record `cg.lastReviveTime` when the viewed client is the
                // reviver so the 650 ms syringe visual recovery shader activates.
                if ent.client_num == ctx.local_client_num {
                    self.last_revive_time_ms = Some(ctx.server_time_ms);
                }
                // `GAMESOUND_MISC_REVIVE` at `es->origin` on `CHAN_VOICE`.
                start_sound(
                    out,
                    ent.number,
                    CHAN_VOICE,
                    0,
                    "sound/misc/vo_revive.wav",
                    origin,
                    1.0,
                );
            }
            EntityEvent::LoseHat => {
                // `CG_LoseHat` (`cg_effects.c:457`): launches the character's helmet fragment
                // directly in `etgold-client::vfx::fragments`; emits no sound or sparks.
            }
            EntityEvent::Shake | EntityEvent::RumbleEfx => {
                // Camera shake / rumble is queued by `note_entity_event` into `shake_log` and
                // consumed by `ViewState::on_shake_event` in `CGameRuntime::tick_frame`.
            }
            // Class / team / objective cues.
            EntityEvent::MedicCall => {
                // `sndMedicCall[team]` of the calling client on `CHAN_AUTO` (speech: the voice
                // bus); nothing for spectators.
                let team = ctx
                    .team_of(ent.number)
                    .unwrap_or_else(|| Team::from_i32(ent.team_num));
                let sound_path = match team {
                    Team::Axis => Some("sound/chat/axis/medic.wav"),
                    Team::Allies => Some("sound/chat/allies/medic.wav"),
                    _ => None,
                };
                if let Some(sound_path) = sound_path {
                    start_sound(out, ent.number, CHAN_AUTO, 0, sound_path, origin, 1.0);
                }
            }
            EntityEvent::DisguiseSound => {
                start_sound(
                    out,
                    ent.number,
                    CHAN_WEAPON,
                    0,
                    "sound/misc/body_pickup.wav",
                    origin,
                    1.0,
                );
            }
            EntityEvent::BuildDecayedSound => {
                start_sound(
                    out,
                    ent.number,
                    CHAN_AUTO,
                    0,
                    "sound/world/build_abort.wav",
                    origin,
                    1.0,
                );
            }
            EntityEvent::ShoveSound => {
                start_sound(
                    out,
                    ent.number,
                    CHAN_AUTO,
                    0,
                    "sound/weapons/impact/flesh1.wav",
                    origin,
                    vcontrol_volume(255),
                );
            }
            EntityEvent::AlertSpeaker => {
                if let Ok(speaker_index) = usize::try_from(ent.other_entity_num) {
                    let action = match ent.other_entity_num2 {
                        1 => ScriptSpeakerAction::Off,
                        2 => ScriptSpeakerAction::On,
                        _ => ScriptSpeakerAction::Toggle,
                    };
                    out.audio.push(CGameAudioEvent::AlertSpeaker {
                        speaker_index,
                        action,
                    });
                }
            }
            EntityEvent::PopupMessage => {
                // `CG_GetPMItemText` / `CG_PlayPMItemSound`: `effect1Time` is the
                // `popupMessageType_t`, `effect2Time` the action (or team), `effect3Time` the
                // `CS_OID_TRIGGERS` / `CS_STRINGS` index (or client), `density` the flag state.
                if let Some(message) = popup_message_text(ent, ctx) {
                    out.alerts.push(CGameHudAlert {
                        channel: HudAlertChannel::Popup,
                        message,
                        team: None,
                        duration_ms: 4000,
                        icon: PopupIcon::from_i32(ent.effect1_time),
                    });
                }
                self.play_popup_sound(ent, ctx, out);
            }
            EntityEvent::ArtyMessage | EntityEvent::AirstrikeMessage => {
                // `G_GlobalClientEvent` only reaches the calling Field Ops (`SVF_SINGLECLIENT`);
                // the HQ text comes as chat (`G_HQSay`). `density`: 0 denied, 1 aborted (can't
                // see target), 2 firing; `effect1Time` set = don't buffer the voice-over.
                let kind = if event == EntityEvent::ArtyMessage {
                    "ffe"
                } else {
                    "airstrike"
                };
                let suffix = match ent.density {
                    0 => Some("_denied"),
                    1 => Some("_abort"),
                    2 => Some(""),
                    _ => None,
                };
                if let Some(suffix) = suffix {
                    let team = if ctx.local_team == Team::Axis {
                        "axis"
                    } else {
                        "allies"
                    };
                    let script = format!("{team}_hq_{kind}{suffix}");
                    play_local_script(out, &script, ent.effect1_time == 0);
                }
            }
            EntityEvent::FlagIndicator => {
                // `cg.flagIndicator` / flag counters for the HUD: no sound.
                out.alerts.push(CGameHudAlert {
                    channel: HudAlertChannel::Objective,
                    message: "Objective flag status updated".to_owned(),
                    team: None,
                    duration_ms: 3000,
                    icon: Some(PopupIcon::Objective),
                });
            }
            EntityEvent::MissileFalling => {
                // `missileFallSound` on `CHAN_AUTO` with `SND_OKTOCUT`.
                let weapon = WeaponId::from_i32(ent.weapon).unwrap_or(WeaponId::None);
                let fall = ctx.weapon_assets.missile_fall_sound(weapon);
                let sound_path = match WeaponId::from_i32(ent.weapon) {
                    _ if fall.is_some() => fall.unwrap_or_default(),
                    Some(
                        WeaponId::Mortar
                        | WeaponId::MortarSet
                        | WeaponId::Mortar2
                        | WeaponId::Mortar2Set
                        | WeaponId::MapMortar,
                    ) => "sound/weapons/mortar/mortar_fly.wav",
                    _ => "sound/weapons/artillery/artillery_fly_1.wav",
                };
                start_sound(
                    out,
                    ent.number,
                    CHAN_AUTO,
                    SND_OKTOCUT,
                    sound_path,
                    origin,
                    vcontrol_volume(255),
                );
            }
            // World effects & footsteps.
            EntityEvent::FxSound => {
                let sound_path = fx_sound_path(parm, self.rand());
                start_sound(
                    out,
                    ent.number,
                    CHAN_VOICE,
                    0,
                    sound_path,
                    origin,
                    vcontrol_volume(255),
                );
            }
            EntityEvent::Explode => {
                // `CG_Explode` -> `CG_Explodef` (`cg_event.c:708, 1155`): `func_explosive`
                // shattering into material debris (wood/glass/metal/gibs/brick/stone/fabric in
                // `ent.frame`, mass in `ent.density`, sound via `CG_GetSoundFx`). Never a
                // fireball explosion, scorch crater, or dynamic light.
                let dir = decode_byte_dir(parm);
                let dir = if dir == Vec3::ZERO { Vec3::Z } else { dir };
                let material = DebrisMaterial::from_fx_type(ent.frame);
                let mass = ent.density.max(0) as f32;
                out.vfx.push(CGameVfxEvent {
                    kind: VfxKind::MortarBlast,
                    origin,
                    direction_or_end: dir,
                    scale: (0.8 + mass / 250.0).clamp(0.8, 2.5),
                    color: material.tint(),
                    duration_ms: 700,
                });
                let sound = if ent.dl_intensity < 0 {
                    None
                } else if ent.dl_intensity == 0 {
                    Some(fx_sound_path(ent.frame, self.rand()))
                } else {
                    ctx.game_sound(ent.dl_intensity)
                };
                if let Some(sound) = sound {
                    start_fixed_sound(out, sound, origin, 1.0);
                }
            }
            EntityEvent::Rubble => {
                out.vfx.push(CGameVfxEvent {
                    kind: VfxKind::MortarBlast,
                    origin,
                    direction_or_end: decode_byte_dir(parm),
                    scale: 1.3,
                    color: [0.65, 0.6, 0.52, 0.9],
                    duration_ms: 700,
                });
                out.audio.push(CGameAudioEvent::Spatial {
                    sound_path: "sound/world/debris1.wav".to_owned(),
                    origin,
                    entity_num: Some(ent.number),
                    volume: 0.9,
                    max_distance: 1536.0,
                });
            }
            EntityEvent::Debris => {
                out.vfx.push(CGameVfxEvent {
                    kind: VfxKind::ImpactSparks,
                    origin,
                    direction_or_end: decode_byte_dir(parm),
                    scale: 1.4,
                    color: [0.72, 0.66, 0.56, 0.95],
                    duration_ms: 550,
                });
                out.audio.push(CGameAudioEvent::Spatial {
                    sound_path: "sound/world/debris2.wav".to_owned(),
                    origin,
                    entity_num: Some(ent.number),
                    volume: 0.85,
                    max_distance: 1280.0,
                });
            }
            EntityEvent::Shard => {
                let sound_path = match ent.other_entity_num2 {
                    0 => "sound/world/boardbreak.wav",
                    2 => "sound/world/metalbreak.wav",
                    _ => "sound/world/glassbreak1.wav",
                };
                out.vfx.push(CGameVfxEvent {
                    kind: VfxKind::ImpactSparks,
                    origin,
                    direction_or_end: decode_byte_dir(parm),
                    scale: 1.1,
                    color: [0.85, 0.92, 1.0, 0.9],
                    duration_ms: 400,
                });
                out.audio.push(CGameAudioEvent::Spatial {
                    sound_path: sound_path.to_owned(),
                    origin,
                    entity_num: Some(ent.number),
                    volume: 0.85,
                    max_distance: 1024.0,
                });
            }
            EntityEvent::Junk => {
                out.vfx.push(CGameVfxEvent {
                    kind: VfxKind::ImpactSparks,
                    origin,
                    direction_or_end: decode_byte_dir(parm),
                    scale: 1.0,
                    color: [0.65, 0.62, 0.58, 0.95],
                    duration_ms: 450,
                });
                out.audio.push(CGameAudioEvent::Spatial {
                    sound_path: "sound/world/debris3.wav".to_owned(),
                    origin,
                    entity_num: Some(ent.number),
                    volume: 0.8,
                    max_distance: 1024.0,
                });
            }
            EntityEvent::Effect => {
                // `CG_Effect`: `eventParm` carries the `target_effect` spawnflags, not a dir.
                push_target_effect(parm, ent, origin, ctx.target_effect, out);
            }
            EntityEvent::Emitter => {
                let dir = if ent.angles2.length_squared() > 0.0 {
                    ent.angles2.normalize_or_zero()
                } else {
                    Vec3::Z
                };
                out.vfx.push(CGameVfxEvent {
                    kind: VfxKind::SmokePlume,
                    origin,
                    direction_or_end: dir,
                    scale: 1.1,
                    color: [0.85, 0.85, 0.85, 0.7],
                    duration_ms: 1200,
                });
            }
            EntityEvent::OilParticles => {
                out.vfx.push(CGameVfxEvent {
                    kind: VfxKind::WaterSplash,
                    origin,
                    direction_or_end: decode_byte_dir(parm),
                    scale: 0.8,
                    color: [0.12, 0.1, 0.08, 0.9],
                    duration_ms: 500,
                });
            }
            EntityEvent::OilSlick => {
                out.decals.push(CGameDecalEvent {
                    kind: DecalKind::BlastScorch,
                    origin,
                    normal: Vec3::Z,
                    radius: 32.0,
                });
            }
            EntityEvent::OilSlickRemove => {
                // `CG_OilSlickRemove`: removes/fades an active oil slick; emits no smoke plume.
            }
            EntityEvent::SnowFlurry => {
                out.vfx.push(CGameVfxEvent {
                    kind: VfxKind::SmokePlume,
                    origin,
                    direction_or_end: Vec3::Z,
                    scale: 1.4,
                    color: [0.95, 0.97, 1.0, 0.75],
                    duration_ms: 1200,
                });
            }
            EntityEvent::Dust => {
                out.vfx.push(CGameVfxEvent {
                    kind: VfxKind::SmokePlume,
                    origin,
                    direction_or_end: decode_byte_dir(parm),
                    scale: 1.3,
                    color: [0.78, 0.72, 0.62, 0.7],
                    duration_ms: 1100,
                });
            }
            EntityEvent::BodyDp => {
                // `cg_event.c:2164`: only zeroes `cg_entities[otherEntityNum2].pe` (no sound,
                // no VFX, and no blood decal).
            }
            EntityEvent::Step4 | EntityEvent::Step8 | EntityEvent::Step12 | EntityEvent::Step16 => {
                // Silent: footsteps come from `EV_FOOTSTEP` with the surface; the step only
                // smooths the predicted client's view ([`EntityEvent::view_height_event`]).
            }
            EntityEvent::Unknown(_) => {}
            // Vanilla-only events without a ported effect: decoded (so they never show up as
            // unknown or as a look-alike event) and traced.
            EntityEvent::Jump
            | EntityEvent::ItemRespawn
            | EntityEvent::ItemPop
            | EntityEvent::PlayerTeleportIn
            | EntityEvent::PlayerTeleportOut
            | EntityEvent::Venom
            | EntityEvent::CrouchPain
            | EntityEvent::Death1
            | EntityEvent::Death2
            | EntityEvent::Death3
            | EntityEvent::PowerupQuad
            | EntityEvent::PowerupBattlesuit
            | EntityEvent::PowerupRegen
            | EntityEvent::DebugLine
            | EntityEvent::StopLoopingSound
            | EntityEvent::Taunt
            | EntityEvent::SnowOn
            | EntityEvent::SnowOff
            | EntityEvent::SpitHit
            | EntityEvent::SpitMiss
            | EntityEvent::Mg42Efx
            | EntityEvent::Flakgun1
            | EntityEvent::Flakgun2
            | EntityEvent::Flakgun3
            | EntityEvent::Flakgun4
            | EntityEvent::Exert1
            | EntityEvent::Exert2
            | EntityEvent::Exert3
            | EntityEvent::Concussive
            | EntityEvent::Popup
            | EntityEvent::PopupBook
            | EntityEvent::GivePage
            | EntityEvent::Mg42BulletHitFlesh
            | EntityEvent::Mg42BulletHitWall => {
                tracing::trace!(
                    target: "cg_events",
                    ?event,
                    parm,
                    entity = ent.number,
                    "vanilla-only event"
                );
            }
        }
    }
}

pub(super) const PM_DYNAMITE: i32 = 0;
pub(super) const PM_CONSTRUCTION: i32 = 1;
pub(super) const PM_MINES: i32 = 2;
pub(super) const PM_OBJECTIVE: i32 = 5;
pub(super) const PM_DESTRUCTION: i32 = 6;
pub(super) const PM_TEAM: i32 = 7;

const TEAM_FLAG_STATE_STOLEN: i32 = 0;
const TEAM_FLAG_STATE_RETURNED: i32 = 1;

/// `CG_GetPMItemText`: the popup line of an `EV_POPUPMESSAGE`, `None` when nothing is shown.
fn popup_message_text(ent: &EntityState, ctx: &EventContext<'_>) -> Option<String> {
    let (sub, index) = (ent.effect2_time, ent.effect3_time);
    let team_name = |t: i32| {
        if t == Team::Allies as i32 {
            "Allies"
        } else {
            "Axis"
        }
    };
    match ent.effect1_time {
        PM_DYNAMITE => match sub {
            0 => Some(format!("Planted at {}.", ctx.objective_name(index))),
            1 => Some(format!("Defused at {}.", ctx.objective_name(index))),
            _ => None,
        },
        PM_CONSTRUCTION => match sub {
            -1 => Some(ctx.cs_string(index).to_owned()),
            0 => Some(format!(
                "{} has been constructed.",
                ctx.objective_name(index)
            )),
            _ => None,
        },
        PM_DESTRUCTION => match sub {
            0 => Some(format!("{} has been damaged.", ctx.objective_name(index))),
            1 => Some(format!("{} has been destroyed.", ctx.objective_name(index))),
            _ => None,
        },
        // Not for spectators, nor for the team whose mine was spotted.
        PM_MINES => (!matches!(ctx.own_team, Team::Spectator) && ctx.own_team as i32 != sub)
            .then(|| format!("Spotted by {}", ctx.player_name(index))),
        PM_OBJECTIVE => match ent.density {
            TEAM_FLAG_STATE_STOLEN => Some(format!(
                "{} have stolen {}!",
                team_name(sub),
                ctx.cs_string(index)
            )),
            TEAM_FLAG_STATE_RETURNED => Some(format!(
                "{} have returned {}!",
                team_name(sub),
                ctx.cs_string(index)
            )),
            _ => None,
        },
        PM_TEAM => match ent.density {
            0 => {
                let team = match Team::from_i32(sub) {
                    Team::Axis => "Axis team",
                    Team::Allies => "Allied team",
                    _ => "Spectators",
                };
                Some(format!(
                    "{}^7 has joined the {team}^7!",
                    ctx.player_name(index)
                ))
            }
            1 => Some(format!("{}^7 disconnected", ctx.player_name(index))),
            _ => None,
        },
        _ => None,
    }
}

impl EventDispatcher {
    /// `CG_PlayPMItemSound`: the buffered HQ voice-over of a dynamite / landmine / flag popup.
    fn play_popup_sound(
        &mut self,
        ent: &EntityState,
        ctx: &EventContext<'_>,
        out: &mut CGameOutput,
    ) {
        let side = |team: i32| {
            if team == Team::Axis as i32 {
                "axis"
            } else {
                "allies"
            }
        };
        let script = match ent.effect1_time {
            PM_DYNAMITE => match ent.effect2_time {
                0 => Some(format!("{}_hq_dynamite_planted", side(ent.team_num))),
                1 => Some(format!("{}_hq_dynamite_defused", side(ent.team_num))),
                _ => None,
            },
            PM_MINES => {
                // At most one landmine-spotted cue every 10 s, never for spectators or the
                // mine's own team; the teams are inverted (the spotter's HQ speaks).
                let time = ctx.server_time_ms;
                let ready = self.mines_sound_until.is_none_or(|until| time > until);
                if ready
                    && ctx.own_team != Team::Spectator
                    && ctx.own_team as i32 != ent.effect2_time
                {
                    self.mines_sound_until = Some(time + 10_000);
                    let spotter = if ent.effect2_time == Team::Axis as i32 {
                        "allies"
                    } else {
                        "axis"
                    };
                    Some(format!("{spotter}_hq_mines_spotted"))
                } else {
                    None
                }
            }
            PM_OBJECTIVE => match ent.density {
                TEAM_FLAG_STATE_STOLEN => {
                    Some(format!("{}_hq_objective_taken", side(ent.effect2_time)))
                }
                TEAM_FLAG_STATE_RETURNED => {
                    Some(format!("{}_hq_objective_secure", side(ent.effect2_time)))
                }
                _ => None,
            },
            _ => None,
        };
        if let Some(script) = script {
            play_local_script(out, &script, true);
        }
    }
}
