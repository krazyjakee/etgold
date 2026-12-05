//! DedicatedServer integration for built-in XP save (24-hour disconnect expiration,
//! map/restart preservation, periodic crash-recovery checkpointing, and console commands).

use std::fmt::Write as _;
use std::time::Instant;

use super::engine_bridge::ServerState;
use super::io_helpers::current_unix_epoch_secs;
use super::{DedicatedServer, XPSAVE_MAINTENANCE_INTERVAL};
use crate::game_abi::GameEngineBridge;
use crate::xpsave::{XpSavePersistWorker, normalize_xp_guid, total_skill_xp};

/// Minimum timestamp advance (seconds) before periodic checkpointing rewrites an unchanged record.
const XPSAVE_CHECKPOINT_TIMESTAMP_STEP_SECS: u64 = 60;

impl DedicatedServer {
    /// Register an accepted human client connection with [`Self::xpsave`], purging any stale
    /// offline record that had already expired before marking the GUID online.
    pub(in crate::server) fn xpsave_on_client_connect(&mut self, slot_idx: usize) {
        let Some(guid) = self
            .state
            .clients
            .get(slot_idx)
            .and_then(Option::as_ref)
            .filter(|c| !c.is_bot)
            .and_then(|c| c.xp_guid.clone())
        else {
            return;
        };
        let now_epoch = current_unix_epoch_secs();
        let purged = self.xpsave.on_connect(&guid, now_epoch);
        if purged {
            tracing::info!(
                client_num = slot_idx,
                guid = %guid,
                "expired saved XP for reconnecting player (>= {}s disconnected)",
                self.xpsave.expiry_secs()
            );
            self.persist_xpsave();
        }
    }

    /// Restore saved XP onto `slot_idx` right after `GAME_CLIENT_BEGIN` when `sv_xpSave` is
    /// enabled and the player has a valid non-expired record.
    pub(in crate::server) fn xpsave_on_client_begin(&mut self, slot_idx: usize) {
        if !self.state.xpsave_enabled || !self.game_initialized {
            return;
        }
        let Some((guid, already_announced)) = self
            .state
            .clients
            .get(slot_idx)
            .and_then(Option::as_ref)
            .filter(|c| !c.is_bot)
            .and_then(|c| Some((c.xp_guid.clone()?, c.xp_restore_announced)))
        else {
            return;
        };
        let now_epoch = current_unix_epoch_secs();
        let Some(skill_xp) = self
            .xpsave
            .get_valid(&guid, now_epoch)
            .map(|rec| rec.skill_xp)
        else {
            return;
        };
        let total_xp = total_skill_xp(&skill_xp);
        if total_xp <= 0 {
            return;
        }
        if self.hosts.active_mut().restore_client_skill_xp(
            slot_idx as i32,
            skill_xp,
            &mut self.state,
        ) {
            if let Some(client) = self.state.clients[slot_idx].as_mut() {
                client.score = total_xp;
                client.xp_restore_announced = true;
            }
            self.state.invalidate_oob_cache();
            if !already_announced {
                self.state.send_server_command(
                    slot_idx as i32,
                    &format!("cpm \"^2XP Save: Restored {total_xp} XP\""),
                );
            }
            tracing::debug!(
                client_num = slot_idx,
                guid = %guid,
                total_xp,
                "restored saved XP for client"
            );
        }
    }

    /// Save a disconnecting human client's live XP (starting its 24-hour disconnect expiration
    /// window) and decrement its online GUID refcount.
    pub(in crate::server) fn xpsave_on_client_disconnect(&mut self, slot_idx: usize) {
        let Some((guid, name)) = self
            .state
            .clients
            .get(slot_idx)
            .and_then(Option::as_ref)
            .filter(|c| !c.is_bot)
            .and_then(|c| Some((c.xp_guid.clone()?, c.name().to_owned())))
        else {
            return;
        };
        let skill_xp = if self.game_initialized && self.state.xpsave_enabled {
            self.hosts.active().client_skill_xp(slot_idx as i32)
        } else {
            None
        };
        let now_epoch = current_unix_epoch_secs();
        let dirty = self.xpsave.on_disconnect(&guid, &name, skill_xp, now_epoch);
        if dirty {
            self.persist_xpsave();
        }
    }

    /// Snapshot live XP for every connected human player before a map change or `map_restart`
    /// without marking them disconnected.
    pub(in crate::server) fn xpsave_checkpoint_all_live_clients(&mut self) {
        if !self.state.xpsave_enabled || !self.game_initialized {
            return;
        }
        let now_epoch = current_unix_epoch_secs();
        let dirty = self.checkpoint_live_clients_inner(now_epoch, 0);
        if dirty {
            self.persist_xpsave();
        }
    }

    fn checkpoint_live_clients_inner(&mut self, now_epoch: u64, min_ts_delta: u64) -> bool {
        let mut dirty = false;
        let slot_count = self.state.clients.len();
        for slot_idx in 0..slot_count {
            let Some((guid, name)) = self.state.clients[slot_idx]
                .as_ref()
                .filter(|c| !c.is_bot && ServerState::is_live_client_state(c.state))
                .and_then(|c| Some((c.xp_guid.clone()?, c.name().to_owned())))
            else {
                continue;
            };
            let Some(skill_xp) = self.hosts.active().client_skill_xp(slot_idx as i32) else {
                continue;
            };
            if self
                .xpsave
                .checkpoint_connected(&guid, &name, skill_xp, now_epoch, min_ts_delta)
            {
                dirty = true;
            }
        }
        dirty
    }

    /// Periodic maintenance (every 60 s): checkpoint online players for crash resilience and
    /// purge any offline records that have been disconnected for at least `sv_xpSaveMaxAge`.
    pub(in crate::server) fn periodic_xpsave_maintenance(&mut self, now: Instant) {
        if now.saturating_duration_since(self.last_xpsave_maintenance_at)
            < XPSAVE_MAINTENANCE_INTERVAL
        {
            return;
        }
        self.last_xpsave_maintenance_at = now;
        if !self.state.xpsave_enabled {
            return;
        }
        let now_epoch = current_unix_epoch_secs();
        let mut dirty = false;
        if self.game_initialized {
            dirty |= self
                .checkpoint_live_clients_inner(now_epoch, XPSAVE_CHECKPOINT_TIMESTAMP_STEP_SECS);
        }
        let purged = self.xpsave.purge_expired(now_epoch);
        if purged > 0 {
            tracing::info!(
                purged,
                remaining = self.xpsave.len(),
                "purged expired XP save records"
            );
            dirty = true;
        }
        if dirty {
            self.persist_xpsave();
        }
    }

    /// Enqueue an asynchronous atomic disk write of [`Self::xpsave`] if a homepath store path is
    /// configured.
    pub(in crate::server) fn persist_xpsave(&mut self) {
        let Some(ref path) = self.xpsave_store_path else {
            return;
        };
        let worker = self
            .xpsave_persist_worker
            .get_or_insert_with(XpSavePersistWorker::spawn);
        worker.enqueue(path.clone(), &self.xpsave);
    }

    /// Wait for any pending background XP save write to complete (used on shutdown and tests).
    pub(crate) fn flush_xpsave_persistence(&self) {
        if let Some(worker) = self.xpsave_persist_worker.as_ref() {
            worker.flush();
        }
    }

    /// Format the `xpsave_list` / `xpsave_status` console command output.
    pub(in crate::server) fn execute_xpsave_list(&self) -> String {
        let now_epoch = current_unix_epoch_secs();
        let expiry = self.xpsave.expiry_secs();
        let mut entries: Vec<_> = self.xpsave.iter().collect();
        entries
            .sort_by(|(ga, a), (gb, b)| b.total_xp().cmp(&a.total_xp()).then_with(|| ga.cmp(gb)));
        let mut out = format!(
            "XP Save: {} (expiry={}s / {:.1}h, stored={}, online_guids={})\n",
            if self.state.xpsave_enabled {
                "enabled"
            } else {
                "disabled"
            },
            expiry,
            expiry as f64 / 3600.0,
            entries.len(),
            self.xpsave.connected_guid_count(),
        );
        for (guid, rec) in entries {
            let status = if self.xpsave.is_connected(guid) {
                "online".to_owned()
            } else {
                let rem = self.xpsave.remaining_secs(guid, now_epoch).unwrap_or(0);
                format!("offline, expires in {}h{}m", rem / 3600, (rem % 3600) / 60)
            };
            let _ = writeln!(
                out,
                "  {guid} xp={} skills=[{:.0},{:.0},{:.0},{:.0},{:.0},{:.0},{:.0}] ({status}) {}",
                rec.total_xp(),
                rec.skill_xp[0],
                rec.skill_xp[1],
                rec.skill_xp[2],
                rec.skill_xp[3],
                rec.skill_xp[4],
                rec.skill_xp[5],
                rec.skill_xp[6],
                rec.last_name,
            );
        }
        out
    }

    /// Execute `xpsave_purge`: remove expired disconnected records and persist if any changed.
    pub(in crate::server) fn execute_xpsave_purge(&mut self) -> String {
        let purged = self.xpsave.purge_expired(current_unix_epoch_secs());
        if purged > 0 {
            self.persist_xpsave();
        }
        format!("Purged {purged} expired XP save record(s).\n")
    }

    /// Execute `xpsave_reset <all|slot|guid>`: wipe saved XP (and live in-game XP for matching
    /// connected players) and persist.
    pub(in crate::server) fn execute_xpsave_reset(&mut self, target: &str) -> String {
        let trimmed = target.trim();
        if trimmed.is_empty() {
            return "Usage: xpsave_reset <all|slot|guid>\n".to_owned();
        }
        if trimmed.eq_ignore_ascii_case("all") {
            let cleared = self.xpsave.clear();
            let mut reset_live = 0usize;
            if self.game_initialized {
                let slot_count = self.state.clients.len();
                for slot_idx in 0..slot_count {
                    let is_human_live = self.state.clients[slot_idx]
                        .as_ref()
                        .is_some_and(|c| !c.is_bot && ServerState::is_live_client_state(c.state));
                    if !is_human_live {
                        continue;
                    }
                    if self
                        .hosts
                        .active_mut()
                        .reset_client_skill_xp(slot_idx as i32, &mut self.state)
                    {
                        if let Some(client) = self.state.clients[slot_idx].as_mut() {
                            client.score = 0;
                        }
                        reset_live += 1;
                    }
                }
                if reset_live > 0 {
                    self.state.invalidate_oob_cache();
                }
            }
            self.persist_xpsave();
            return format!(
                "Reset all saved XP ({cleared} stored record(s), {reset_live} active player(s)).\n"
            );
        }

        if let Ok(slot_idx) = trimmed.parse::<usize>()
            && let Some(Some(client)) = self.state.clients.get(slot_idx)
            && ServerState::is_live_client_state(client.state)
        {
            if client.is_bot {
                return format!("Client slot {slot_idx} is a bot (bots do not use XP save).\n");
            }
            let guid = client.xp_guid.clone();
            let name = client.name().to_owned();
            let removed = guid
                .as_deref()
                .is_some_and(|g| self.xpsave.remove(g).is_some());
            let reset_live = if self.game_initialized {
                let ok = self
                    .hosts
                    .active_mut()
                    .reset_client_skill_xp(slot_idx as i32, &mut self.state);
                if ok {
                    if let Some(c) = self.state.clients[slot_idx].as_mut() {
                        c.score = 0;
                    }
                    self.state.invalidate_oob_cache();
                }
                ok
            } else {
                false
            };
            if removed {
                self.persist_xpsave();
            }
            return format!(
                "Reset XP for slot {slot_idx} \
                 ({name}, stored_removed={removed}, live_reset={reset_live}).\n"
            );
        }

        let Some(guid) = normalize_xp_guid(Some(trimmed)) else {
            return format!("Invalid slot or GUID '{trimmed}'.\n");
        };
        let removed = self.xpsave.remove(&guid).is_some();
        let mut reset_live = 0usize;
        if self.game_initialized {
            let slot_count = self.state.clients.len();
            for slot_idx in 0..slot_count {
                let matches_guid = self.state.clients[slot_idx].as_ref().is_some_and(|c| {
                    !c.is_bot
                        && ServerState::is_live_client_state(c.state)
                        && c.xp_guid.as_deref() == Some(guid.as_str())
                });
                if !matches_guid {
                    continue;
                }
                if self
                    .hosts
                    .active_mut()
                    .reset_client_skill_xp(slot_idx as i32, &mut self.state)
                {
                    if let Some(c) = self.state.clients[slot_idx].as_mut() {
                        c.score = 0;
                    }
                    reset_live += 1;
                }
            }
            if reset_live > 0 {
                self.state.invalidate_oob_cache();
            }
        }
        if removed {
            self.persist_xpsave();
        }
        if !removed && reset_live == 0 {
            return format!("No saved or active XP record found for GUID '{guid}'.\n");
        }
        format!("Reset XP for GUID '{guid}' (stored_removed={removed}, live_reset={reset_live}).\n")
    }
}
