use std::time::Instant;

use etgold_net::EtGoldServerMode;

use crate::bots::{BotTeam, SensoryEvent, SensoryEventKind};
use crate::client::ClientSlotState;
use crate::fingerprint::{
    FingerprintAction, FingerprintPersistWorker, HandshakeSignal, IdentityHints, NetworkSignal,
    PlayerFingerprint,
};
use crate::server::io_helpers::current_unix_epoch_secs;
use crate::server::snapshots::team_from_player_state;
use crate::server::{
    DEFAULT_EVIDENCE_CLIP_WINDOW_MS, DedicatedServer, FINGERPRINT_EVAL_INTERVAL,
    FINGERPRINT_PURGE_INTERVAL, MAX_FINGERPRINT_EVALS_PER_TICK,
};

impl DedicatedServer {
    pub(in crate::server) fn drain_and_evaluate_combat_events(&mut self) {
        let events = self.hosts.active_mut().drain_combat_events();
        let track_bot_senses =
            self.native_bots_enabled() && self.bot_runtime.manager.bot_count() > 0;
        for event in events {
            if track_bot_senses {
                let attacker_ps = self.hosts.active().client_player_state(event.attacker);
                let team = BotTeam::from_entity_team(team_from_player_state(&attacker_ps));
                let kind = if event.indirect {
                    SensoryEventKind::Explosion
                } else if event.hit && event.damage > 0 {
                    SensoryEventKind::IncomingDamage
                } else {
                    SensoryEventKind::Gunfire
                };
                self.bot_runtime.record_sensory_event(SensoryEvent {
                    server_time_ms: event.time_ms,
                    source_id: Some(event.attacker),
                    source_team: (team != BotTeam::Spectator).then_some(team),
                    victim_id: (event.victim >= 0).then_some(event.victim),
                    origin: attacker_ps.origin,
                    kind,
                });
            }
            let attacker_slot = usize::try_from(event.attacker).ok();
            let aimed_at_hidden = if event.hit
                && event.victim >= 0
                && !event.indirect
                && self.state.mode == EtGoldServerMode::Native
            {
                let attacker_team = team_from_player_state(
                    &self.hosts.active().client_player_state(event.attacker),
                );
                let victim_team =
                    team_from_player_state(&self.hosts.active().client_player_state(event.victim));
                if attacker_team.is_enemy_of(victim_team) {
                    attacker_slot.and_then(|slot| {
                        let client = self.state.clients.get(slot)?.as_ref()?;
                        if client.state == ClientSlotState::Active
                            && client.netchan.outgoing_sequence > 1
                            && !client.interest_state.is_enemy_emitted(event.victim)
                        {
                            Some(event.victim)
                        } else {
                            None
                        }
                    })
                } else {
                    None
                }
            } else {
                None
            };

            if self
                .suspicion
                .record_combat_event(&event, None, aimed_at_hidden)
            {
                let player_name = attacker_slot
                    .and_then(|slot| self.state.clients.get(slot))
                    .and_then(Option::as_ref)
                    .map_or_else(
                        || format!("slot_{}", event.attacker),
                        |c| c.name().to_owned(),
                    );
                let score = self.suspicion.score(event.attacker);
                let reason = format!(
                    "auto-flagged: suspicion score {score:.1} (slot {})",
                    event.attacker
                );
                let clip = self.demo_buffer.capture_clip(
                    event.attacker,
                    self.state.world.map_name.clone(),
                    reason.clone(),
                    DEFAULT_EVIDENCE_CLIP_WINDOW_MS,
                );
                let clip_id = self.admin_review.record_flag_with_clip(
                    event.attacker,
                    player_name,
                    score,
                    reason,
                    clip,
                );
                tracing::info!(
                    client_num = event.attacker,
                    score,
                    clip_id,
                    "flagged player for admin review with evidence clip"
                );
            }
        }
    }

    pub(in crate::server) fn periodic_fingerprint_maintenance(&mut self, now: Instant) {
        if !self.state.fingerprint_enabled {
            return;
        }
        let now_epoch = current_unix_epoch_secs();
        if now.saturating_duration_since(self.last_fingerprint_purge_at)
            >= FINGERPRINT_PURGE_INTERVAL
        {
            self.last_fingerprint_purge_at = now;
            let purged = self.fingerprints.purge_expired(now_epoch);
            if purged > 0 {
                self.persist_fingerprints();
            }
        }

        let slot_count = self.state.clients.len();
        if slot_count == 0 {
            return;
        }
        let start = self.fingerprint_eval_cursor % slot_count;
        let mut due_slots = [0usize; MAX_FINGERPRINT_EVALS_PER_TICK];
        let mut due_count = 0usize;
        let mut scanned = 0usize;
        for offset in 0..slot_count {
            scanned = offset + 1;
            let slot_idx = (start + offset) % slot_count;
            if let Some(client) = self.state.clients[slot_idx].as_mut()
                && !client.is_bot
                && client.state == ClientSlotState::Active
                && now.saturating_duration_since(client.last_fingerprint_eval_at)
                    >= FINGERPRINT_EVAL_INTERVAL
            {
                client.last_fingerprint_eval_at = now;
                due_slots[due_count] = slot_idx;
                due_count += 1;
                if due_count >= MAX_FINGERPRINT_EVALS_PER_TICK {
                    break;
                }
            }
        }
        self.fingerprint_eval_cursor = (start + scanned) % slot_count;
        for &slot_idx in &due_slots[..due_count] {
            self.update_client_fingerprint(slot_idx, now_epoch, true);
        }
    }

    pub(in crate::server) fn update_client_fingerprint(
        &mut self,
        slot_idx: usize,
        now_epoch_secs: u64,
        allow_actions: bool,
    ) {
        let Some((record_id, addr, player_name, guid, handshake, clock_skew, input_signature)) =
            self.state
                .clients
                .get(slot_idx)
                .and_then(Option::as_ref)
                .and_then(|c| {
                    let id = c.fingerprint_id.clone()?;
                    let handshake = c
                        .handshake_signal
                        .clone()
                        .unwrap_or_else(|| HandshakeSignal::from_connect(&c.userinfo, 0, 0));
                    let guid = c
                        .userinfo
                        .get("cl_guid")
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(ToOwned::to_owned);
                    Some((
                        id,
                        c.addr,
                        c.name().to_owned(),
                        guid,
                        handshake,
                        c.clock_skew.estimate(),
                        c.input_signature.estimate(),
                    ))
                })
        else {
            return;
        };

        let network = NetworkSignal::new(addr.ip(), None, false);
        let updated = if let Some(existing) = self.fingerprints.get(&record_id).cloned() {
            let mut names = existing.identity.names;
            if !names.iter().any(|n| n.eq_ignore_ascii_case(&player_name)) && names.len() < 16 {
                names.push(player_name.clone());
            }
            PlayerFingerprint {
                network,
                handshake,
                clock_skew: clock_skew.or(existing.clock_skew),
                input_signature: input_signature.or(existing.input_signature),
                identity: IdentityHints {
                    et_guid: guid.or(existing.identity.et_guid),
                    names,
                    auth_account: existing.identity.auth_account,
                },
                last_seen_epoch_secs: now_epoch_secs,
                ban_expires_epoch_secs: existing.ban_expires_epoch_secs,
                evidence_clip_id: existing.evidence_clip_id,
            }
        } else {
            PlayerFingerprint {
                network,
                handshake,
                clock_skew,
                input_signature,
                identity: IdentityHints {
                    et_guid: guid,
                    names: vec![player_name.clone()],
                    auth_account: None,
                },
                last_seen_epoch_secs: now_epoch_secs,
                ban_expires_epoch_secs: None,
                evidence_clip_id: None,
            }
        };

        self.fingerprints.upsert(record_id, updated.clone());

        if allow_actions
            && let Some((matched_id, breakdown)) = self.fingerprints.find_best_match(
                &updated,
                &self.fingerprint_matcher,
                now_epoch_secs,
            )
        {
            match breakdown.action {
                FingerprintAction::AutoKick => {
                    tracing::warn!(
                        client_num = slot_idx,
                        matched_id,
                        score = breakdown.total_score,
                        "queuing AutoKick for active client matching banned fingerprint"
                    );
                    self.state
                        .pending_drops
                        .push((slot_idx, "Banned from server".to_owned()));
                }
                FingerprintAction::FlagForReview => {
                    let already_flagged = self
                        .admin_review
                        .flagged_players()
                        .iter()
                        .any(|e| e.client_num == slot_idx as i32);
                    if !already_flagged {
                        let note = format!(
                            "fingerprint {:?} match against {matched_id} (score {:.2})",
                            breakdown.confidence, breakdown.total_score
                        );
                        let clip = self.demo_buffer.capture_clip(
                            slot_idx as i32,
                            self.state.world.map_name.clone(),
                            note.clone(),
                            DEFAULT_EVIDENCE_CLIP_WINDOW_MS,
                        );
                        let _ = self.admin_review.record_flag_with_clip(
                            slot_idx as i32,
                            player_name,
                            self.suspicion.score(slot_idx as i32),
                            note,
                            clip,
                        );
                    }
                }
                FingerprintAction::None => {}
            }
        }
    }

    pub(in crate::server) fn persist_fingerprints(&mut self) {
        let Some(ref path) = self.fingerprint_store_path else {
            return;
        };
        let worker = self
            .fingerprint_persist_worker
            .get_or_insert_with(FingerprintPersistWorker::spawn);
        worker.enqueue(path.clone(), &self.fingerprints);
    }

    pub(crate) fn flush_fingerprint_persistence(&self) {
        if let Some(worker) = self.fingerprint_persist_worker.as_ref() {
            worker.flush();
        }
    }
}
