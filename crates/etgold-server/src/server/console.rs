mod commands;
mod fingerprint;

use std::time::Instant;

use etgold_cvar::{Cvar, CvarFlags, strip_colors};

use super::engine_bridge::ServerState;
use super::io_helpers::split_console_commands;
use crate::anticheat::DEFAULT_DEMO_BUFFER_MAX_BYTES;

impl super::DedicatedServer {
    /// Execute a console / RCON command string on the server (splitting `;`-chained commands and
    /// enforcing a `vstr` recursion cap), returning human-readable output.
    pub fn execute_console_command(&mut self, line: &str, now: Instant) -> String {
        self.execute_console_command_inner(line, now, 0)
    }

    pub(super) fn execute_console_command_inner(
        &mut self,
        line: &str,
        now: Instant,
        vstr_depth: usize,
    ) -> String {
        let pieces = split_console_commands(line);
        if pieces.is_empty() {
            return String::new();
        }
        let mut out = String::new();
        for piece in pieces {
            let part = self.execute_single_console_command(&piece, now, vstr_depth);
            out.push_str(&part);
        }
        self.sync_master_if_dirty();
        self.sync_runtime_cvars_if_dirty();
        out
    }

    pub(super) fn sync_runtime_cvars_if_dirty(&mut self) {
        self.fingerprint_matcher.auto_kick_high_confidence = self.state.fingerprint_auto_kick;
        if self.pb_host.is_enabled() != self.state.config.sv_punkbuster {
            self.pb_host.set_enabled(self.state.config.sv_punkbuster);
        }
        if self.state.xpsave_cvars_dirty {
            self.state.xpsave_cvars_dirty = false;
            self.xpsave.set_expiry_secs(self.state.xpsave_max_age_secs);
        }
        if self.state.bot_cvars_dirty {
            self.state.bot_cvars_dirty = false;
            self.bot_runtime.sync_from_cvars(&self.state.cvars);
            self.sync_omnibot_compat_config();
        }
        if !self.state.demo_cvars_dirty {
            return;
        }
        self.state.demo_cvars_dirty = false;
        let enabled = self.state.cvars.get_i32("sv_demoRecord").unwrap_or(1) != 0;
        let max_mib = self
            .state
            .cvars
            .get_i32("sv_demoMaxMiB")
            .and_then(|v| usize::try_from(v).ok())
            .unwrap_or(DEFAULT_DEMO_BUFFER_MAX_BYTES / (1024 * 1024))
            .clamp(1, 2048);
        self.demo_buffer.set_enabled(enabled);
        self.demo_buffer
            .set_max_bytes(max_mib.saturating_mul(1024 * 1024));
    }

    pub(super) fn sync_master_if_dirty(&mut self) {
        if !self.state.master_dirty {
            return;
        }
        self.state.master_dirty = false;
        self.master.set_dedicated(self.state.config.dedicated);
        let slots = self.state.config.effective_master_slots();
        for (idx, slot) in slots.iter().enumerate() {
            let _ = self.master.set_slot(idx + 1, slot.as_deref());
        }
    }

    pub(super) fn set_console_cvar(
        &mut self,
        name: &str,
        value: &str,
        extra_flags: CvarFlags,
        latched: bool,
    ) -> String {
        let prev_val = self.state.cvars.get_str(name).map(str::to_owned);
        let prev_flags = self.state.cvars.get(name).map(Cvar::flags);
        let res = if latched {
            self.state.cvars.set_latched(name, value)
        } else {
            self.state.cvars.set_with_flags(name, value, extra_flags)
        };
        match res {
            Ok(cv) => {
                let canonical = cv.name().to_owned();
                let active_val = cv.value().to_owned();
                let pending_latch = cv.latched_value().map(str::to_owned);
                let flags = cv.flags();
                let active_changed = prev_val.as_deref() != Some(active_val.as_str());
                let flags_changed = prev_flags != Some(flags);
                // An explicit setting survives rotation, even if it matches this map's default.
                if canonical.eq_ignore_ascii_case("timelimit") {
                    self.arena_timelimit = false;
                }
                self.state.bot_cvar_overrides.mark(&canonical);
                if active_changed {
                    self.state.sync_config_from_cvar(&canonical, &active_val);
                }
                if (active_changed || flags_changed)
                    && flags.intersects(CvarFlags::SERVERINFO | CvarFlags::SYSTEMINFO)
                {
                    self.state.sync_and_broadcast_info_configstrings(flags);
                }
                if pending_latch.is_some() {
                    format!("\"{canonical}\" will be changed upon restarting.\n")
                } else {
                    format!("\"{canonical}\" set to \"{active_val}\"\n")
                }
            }
            Err(err) => format!("{err}\n"),
        }
    }

    /// Execute any console commands queued by `vstr`, `exec`, or the active game host.
    pub fn drain_pending_console_commands(&mut self, now: Instant) {
        self.process_pending_console_commands(now);
    }

    pub(super) fn process_pending_console_commands(&mut self, now: Instant) {
        const MAX_PENDING_PER_TICK: usize = 4096;
        for _ in 0..MAX_PENDING_PER_TICK {
            let Some(cmd) = self.state.pending_console_cmds.pop_front() else {
                break;
            };
            let output = self.execute_console_command(&cmd, now);
            let trimmed = output.trim();
            if trimmed.starts_with("Unknown command") || trimmed.starts_with("Failed") {
                tracing::warn!(cmd = %cmd, output = %trimmed, "queued console command failed");
            } else if !trimmed.is_empty() {
                tracing::debug!(cmd = %cmd, output = %trimmed, "executed queued console command");
            }
        }
    }

    fn live_client_name(&self, slot: usize) -> Option<&str> {
        let client = self.state.clients.get(slot)?.as_ref()?;
        ServerState::is_live_client_state(client.state).then(|| client.name())
    }

    pub(super) fn resolve_live_client_target(&self, token: &str) -> Option<(usize, String)> {
        let trimmed = token.trim();
        if trimmed.is_empty() {
            return None;
        }
        if let Ok(slot_idx) = trimmed.parse::<usize>()
            && let Some(name) = self.live_client_name(slot_idx)
        {
            return Some((slot_idx, name.to_owned()));
        }
        (0..self.state.clients.len()).find_map(|idx| {
            let name = self.live_client_name(idx)?;
            name.eq_ignore_ascii_case(trimmed)
                .then(|| (idx, name.to_owned()))
        })
    }

    pub(super) fn resolve_kick_target(&self, token: &str) -> Result<(usize, String), &'static str> {
        let target = token.trim();
        if target.is_empty() {
            return Err("Player not found.");
        }
        // Never reinterpret a vacated slot as another player's numeric name.
        if let Ok(slot) = target.parse::<usize>() {
            let name = self.live_client_name(slot).ok_or("Player not found.")?;
            return Ok((slot, name.to_owned()));
        }

        // Older menus send the display name with Quake colors removed.
        let mut matches = (0..self.state.clients.len()).filter_map(|slot| {
            let name = self.live_client_name(slot)?;
            (name.eq_ignore_ascii_case(target)
                || strip_colors(name).trim().eq_ignore_ascii_case(target))
            .then_some((slot, name))
        });
        let (slot, name) = matches.next().ok_or("Player not found.")?;
        if matches.next().is_some() {
            return Err("Multiple players match. Use callvote kick <slot>.");
        }
        Ok((slot, name.to_owned()))
    }
}
