//! Prediction parity, clock and decode statistics collected by a [`LiveSession`].

use super::*;

/// Stored prediction for one command time.
#[derive(Debug, Clone)]
pub(super) struct PredSample {
    pub(super) origin: Vec3,
    pub(super) velocity: Vec3,
    pub(super) pm_flags: i32,
    pub(super) weaponstate: i32,
    pub(super) weapon: i32,
    pub(super) ammoclip: Vec<i16>,
    pub(super) event_sequence: i32,
    pub(super) ground: i32,
    /// `cg.time` at which this prediction (and its ground-mover adjustment) was evaluated.
    pub(super) cg_time: i32,
    /// The replay that produced this prediction clipped against a non-ground moving obstacle or
    /// another player.
    pub(super) touched_moving: bool,
    /// Largest usercmd spacing (ms) inside this prediction's replay window.
    pub(super) max_cmd_gap: i32,
    /// The replay could not start at the snapshot (`PredictionStats::exceeded_cmd_backup`).
    pub(super) exceeded_cmd_backup: bool,
}

impl PredSample {
    pub(super) fn of(ps: &PlayerState) -> Self {
        Self {
            origin: ps.origin,
            velocity: ps.velocity,
            pm_flags: ps.pm_flags,
            weaponstate: ps.weaponstate,
            weapon: ps.weapon,
            ammoclip: ps.ammoclip.to_vec(),
            event_sequence: ps.event_sequence,
            ground: ps.ground_entity_num,
            cg_time: ps.command_time,
            touched_moving: false,
            max_cmd_gap: 0,
            exceeded_cmd_backup: false,
        }
    }
}

/// Differential prediction results.
#[derive(Debug, Default, Clone)]
pub struct ParityStats {
    /// Server snapshots compared against a stored prediction.
    pub compared: usize,
    /// Compared snapshots where the player stood on a brush mover entity.
    pub mover_compared: usize,
    /// Of those, snapshots where the mover itself was moving (non-stationary `pos` / `apos`).
    pub moving_mover_compared: usize,
    /// Snapshots with no prediction for their `command_time`.
    pub unmatched: usize,
    /// Snapshots skipped because the player clipped against a non-ground moving/rotating obstacle
    /// or another player.
    pub skipped_mover: usize,
    /// Snapshots skipped because a usercmd in the prediction's replay window was spaced
    /// `>= ANTIWARP_SPLIT_GAP_MS` after its predecessor (etlded antiwarp may split it).
    pub skipped_antiwarp: usize,
    /// Snapshots skipped because their prediction ran with more than `CMD_BACKUP` usercmds
    /// after the snapshot (the oldest were already overwritten: "exceeded PACKET_BACKUP on
    /// commands", e.g. a slow map load under wine stalls the snapshots for > 0.5 s).
    pub skipped_cmd_backup: usize,
    /// Largest origin divergence (Quake units).
    pub max_origin_error: f32,
    /// Largest `PredictionState::last_prediction_error` while comparing.
    pub max_reported_error: f32,
    /// Per-field mismatch counts.
    pub mismatches_by_field: BTreeMap<&'static str, usize>,
    /// First mismatch descriptions.
    pub mismatch_samples: Vec<String>,
    /// `(compared, max origin error)` per scenario.
    pub per_scenario: BTreeMap<String, (usize, f32)>,
}

impl ParityStats {
    pub(super) fn mismatch(&mut self, field: &'static str, scenario: &str, detail: String) {
        *self.mismatches_by_field.entry(field).or_default() += 1;
        // Keep the first few samples of every scenario (the first divergence is the useful one).
        let prefix = format!("[{scenario}] ");
        let per_scenario = self
            .mismatch_samples
            .iter()
            .filter(|m| m.starts_with(&prefix))
            .count();
        if per_scenario < 6 && self.mismatch_samples.len() < 80 {
            self.mismatch_samples
                .push(format!("{prefix}{field}: {detail}"));
        }
    }

    /// Total mismatches.
    pub fn mismatch_total(&self) -> usize {
        self.mismatches_by_field.values().sum()
    }

    /// Human-readable summary.
    pub fn summary(&self) -> String {
        let mut s = format!(
            "compared={} mover_compared={} (moving {}) unmatched={} skipped_mover={} \
             skipped_antiwarp={} skipped_cmd_backup={} max_origin_error={:.5} \
             max_last_prediction_error={:.5} mismatches={:?}",
            self.compared,
            self.mover_compared,
            self.moving_mover_compared,
            self.unmatched,
            self.skipped_mover,
            self.skipped_antiwarp,
            self.skipped_cmd_backup,
            self.max_origin_error,
            self.max_reported_error,
            self.mismatches_by_field
        );
        for (name, (n, err)) in &self.per_scenario {
            s.push_str(&format!("\n    {name}: compared={n} max_err={err:.5}"));
        }
        for m in &self.mismatch_samples {
            s.push_str(&format!("\n    ! {m}"));
        }
        s
    }
}

/// Clock sync results.
#[derive(Debug, Default, Clone)]
pub struct ClockStats {
    /// Frames evaluated.
    pub frames: usize,
    /// Frames with `first_snapshot.server_time <= cg_time <= newest.server_time`.
    pub within: usize,
    /// Frames flagged `extrapolating` by the clock.
    pub extrapolating: usize,
    /// Worst lead of `cg_time` over the newest snapshot (ms).
    pub worst_ahead_ms: i32,
    /// Largest lag of `cg_time` behind the newest snapshot (ms).
    pub worst_behind_ms: i32,
    /// Frames not evaluated because the server was overdue: the newest snapshot arrived more
    /// than one snapshot interval plus one client frame ago (wall clock), so the next one is
    /// late and every client extrapolates past the newest. Under host load wine-hosted `etded`
    /// delivers snapshots 10-300 ms late. A fast client clock still fails: it passes the newest
    /// snapshot before the next one is due.
    pub server_overdue: usize,
}

impl ClockStats {
    /// Fraction of evaluated frames inside the snapshot window.
    pub fn within_fraction(&self) -> f64 {
        if self.frames == 0 {
            0.0
        } else {
            self.within as f64 / self.frames as f64
        }
    }
}

/// Decoding sanity of everything the server sent (entity / playerstate events, other players,
/// obituaries, chat, voice chat, `tinfo`), in the server's own dialect.
#[derive(Debug, Default, Clone)]
pub struct DecodeStats {
    /// `EV_*` values outside the server dialect's `entity_event_t`.
    pub unknown_events: BTreeSet<i32>,
    /// Decoded event counts by reference name (`EV_FIRE_WEAPON`, ...).
    pub events: BTreeMap<&'static str, usize>,
    /// Entity numbers of `ET_PLAYER` entities other than the local client.
    pub other_players: BTreeSet<i32>,
    /// `(attacker, victim, MOD_*)` of every kill-feed entry.
    pub obituaries: Vec<(Option<i32>, i32, &'static str)>,
    /// `(client, team_only, text)` of every chat line.
    pub chat: Vec<(Option<i32>, bool, String)>,
    /// `(client, voice id)` of every voice chat.
    pub voice: Vec<(i32, String)>,
    /// Server-command heads received (`tinfo`, `chat`, `cs`, ...).
    pub commands: BTreeMap<String, usize>,
    prev_entity_events: BTreeMap<i32, (i32, i32)>,
    prev_ps_event_sequence: Option<i32>,
}

impl DecodeStats {
    fn event(&mut self, raw: i32, profile: etgold_net::ProtocolProfile) {
        match EntityEvent::from_raw_for_profile(raw, profile) {
            EntityEvent::Unknown(v) => {
                self.unknown_events.insert(v);
            }
            ev => {
                if let Some(name) = ev.reference_name() {
                    *self.events.entry(name).or_default() += 1;
                }
            }
        }
    }

    /// Scan a wire snapshot (before `normalize_snapshot`).
    pub(super) fn snapshot(&mut self, snap: &Snapshot, game: GameProfile) {
        let profile = event_profile(game);
        let base = et_events_base(profile);
        let ps = &snap.player_state;
        if let Some(prev) = self.prev_ps_event_sequence {
            let first = prev.max(ps.event_sequence - MAX_PS_EVENTS as i32);
            for seq in first..ps.event_sequence {
                self.event(ps.events[(seq as usize) & (MAX_PS_EVENTS - 1)], profile);
            }
        }
        self.prev_ps_event_sequence = Some(ps.event_sequence);
        for e in &snap.entities {
            let prev = self
                .prev_entity_events
                .insert(e.number, (e.e_type, e.event));
            if e.e_type >= base {
                if prev != Some((e.e_type, e.event)) {
                    self.event(e.e_type - base, profile);
                }
                continue;
            }
            if e.e_type == ET_PLAYER && e.number != ps.client_num {
                self.other_players.insert(e.number);
            }
            if e.event != 0 && prev.is_none_or(|(_, ev)| ev != e.event) {
                self.event(e.event, profile);
            }
        }
    }

    pub(super) fn output(&mut self, out: &CGameOutput) {
        for k in &out.kill_feed {
            self.obituaries.push((
                k.attacker_client_num,
                k.victim_client_num,
                k.means_of_death.reference_name().unwrap_or("MOD_<unknown>"),
            ));
        }
        for c in &out.chat {
            self.chat.push((c.client_num, c.team_only, c.text.clone()));
        }
        for v in &out.voice_chat {
            self.voice.push((v.client_num, v.voice_id.clone()));
        }
    }

    /// Chat lines that still carry the `\x19` name separator or `[lon]` / `[lof]` markers.
    pub fn unstripped_chat(&self) -> Vec<&str> {
        self.chat
            .iter()
            .map(|(_, _, t)| t.as_str())
            .filter(|t| t.contains('\x19') || t.contains("[lon]") || t.contains("[lof]"))
            .collect()
    }

    /// Human-readable summary.
    pub fn summary(&self) -> String {
        format!(
            "unknown_events={:?} events={:?} other_players={:?} obituaries={:?} chat={:?} \
             voice={:?} commands={:?}",
            self.unknown_events,
            self.events,
            self.other_players,
            self.obituaries,
            self.chat,
            self.voice,
            self.commands
        )
    }
}
