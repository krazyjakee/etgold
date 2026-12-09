use std::fmt::Write as _;
use std::fs;
use std::time::Instant;

use etgold_cvar::{CmdArgs, CvarFlags};

use crate::bots::{
    BotCommand, BotDebugConfig, BotTeam, bot_class_to_omnibot_id, parse_bot_command,
};
use crate::client::ClientSlotState;
use crate::fingerprint::{SECS_PER_DAY, SharedBanEntry};
use crate::game_abi::GameEngineBridge;
use crate::server::engine_bridge::ServerState;
use crate::server::io_helpers::{current_unix_epoch_secs, strip_cfg_line_comment};
use crate::server::{DEFAULT_FP_BAN_DAYS, DedicatedServer, MAX_VSTR_DEPTH};

impl DedicatedServer {
    pub(super) fn execute_single_console_command(
        &mut self,
        trimmed: &str,
        now: Instant,
        vstr_depth: usize,
    ) -> String {
        if trimmed.is_empty() {
            return String::new();
        }
        let args = CmdArgs::tokenize(trimmed);
        let cmd = args.argv(0).to_owned();
        if cmd.eq_ignore_ascii_case("status") {
            let map_display = if self.state.world.map_name.is_empty() {
                "empty"
            } else {
                &self.state.world.map_name
            };
            let mut out = format!(
                "map: {map_display} (mode: {})\nnum score ping name address\n",
                self.state.mode
            );
            for client in self.state.clients.iter().flatten() {
                if matches!(
                    client.state,
                    ClientSlotState::Connected | ClientSlotState::Primed | ClientSlotState::Active
                ) {
                    let addr_display = if client.is_bot {
                        "BOT".to_owned()
                    } else {
                        client.addr.to_string()
                    };
                    out.push_str(&format!(
                        "{:<3} {:<5} {:<4} {} {}\n",
                        client.client_num,
                        client.score,
                        client.ping_ms,
                        client.name(),
                        addr_display
                    ));
                }
            }
            return out;
        }
        if cmd.to_ascii_lowercase().starts_with("pb_sv_") {
            let output = self.pb_host.handle_console_command(&args);
            let pb_enabled = self.pb_host.is_enabled();
            if self.state.config.sv_punkbuster != pb_enabled {
                self.state.config.sv_punkbuster = pb_enabled;
                let _ = self
                    .state
                    .cvars
                    .force_set("sv_punkbuster", if pb_enabled { "1" } else { "0" });
                self.state.sync_info_configstrings();
                self.state.invalidate_oob_cache();
            }
            return output;
        }
        if cmd.eq_ignore_ascii_case("say") && args.argc() > 1 {
            let msg = args.args_from(1).replace('"', "'");
            self.state
                .send_server_command(-1, &format!("chat \"console: {msg}\""));
            return format!("console: {msg}\n");
        }
        if cmd.eq_ignore_ascii_case("kick") && args.argc() >= 2 {
            let target = args.argv(1);
            let matches: Vec<(usize, String)> = self
                .state
                .clients
                .iter()
                .enumerate()
                .filter_map(|(idx, slot)| {
                    let c = slot.as_ref()?;
                    if !matches!(
                        c.state,
                        ClientSlotState::Connected
                            | ClientSlotState::Primed
                            | ClientSlotState::Active
                    ) {
                        return None;
                    }
                    if c.name().eq_ignore_ascii_case(target) || c.client_num.to_string() == target {
                        Some((idx, c.name().to_owned()))
                    } else {
                        None
                    }
                })
                .collect();
            let mut kicked = Vec::new();
            for (slot_idx, name) in matches {
                if self.drop_client_slot(slot_idx, "was kicked", now) {
                    kicked.push(name);
                }
            }
            if kicked.is_empty() {
                return format!("Player '{target}' is not on the server.\n");
            }
            return format!("Kicked: {}\n", kicked.join(", "));
        }
        if cmd.eq_ignore_ascii_case("clientkick") && args.argc() >= 2 {
            let raw_slot = args.argv(1);
            let reason = if args.argc() >= 3 {
                args.args_from(2)
            } else {
                "was kicked".to_owned()
            };
            if let Ok(slot_idx) = raw_slot.parse::<usize>()
                && self.drop_client_slot(slot_idx, &reason, now)
            {
                return format!("Kicked client {slot_idx}\n");
            }
            return format!("Client slot '{raw_slot}' is not active.\n");
        }
        if cmd.eq_ignore_ascii_case("kickall") {
            let reason = if args.argc() >= 2 {
                args.args_from(1)
            } else {
                "was kicked".to_owned()
            };
            let slots: Vec<usize> = self
                .state
                .clients
                .iter()
                .enumerate()
                .filter_map(|(idx, slot)| {
                    let c = slot.as_ref()?;
                    matches!(
                        c.state,
                        ClientSlotState::Connected
                            | ClientSlotState::Primed
                            | ClientSlotState::Active
                    )
                    .then_some(idx)
                })
                .collect();
            let mut count = 0usize;
            for slot_idx in slots {
                if self.drop_client_slot(slot_idx, &reason, now) {
                    count += 1;
                }
            }
            return format!("Kicked {count} client(s).\n");
        }
        if cmd.eq_ignore_ascii_case("cvarlist") {
            let prefix = if args.argc() >= 2 {
                args.argv(1).to_ascii_lowercase()
            } else {
                String::new()
            };
            let mut out = String::new();
            let mut count = 0usize;
            for cvar in self.state.cvars.iter() {
                if !prefix.is_empty() && !cvar.name().to_ascii_lowercase().starts_with(&prefix) {
                    continue;
                }
                let f = cvar.flags();
                let s = if f.contains(CvarFlags::SERVERINFO) {
                    'S'
                } else {
                    ' '
                };
                let u = if f.contains(CvarFlags::USERINFO) {
                    'U'
                } else {
                    ' '
                };
                let r = if f.contains(CvarFlags::ROM) { 'R' } else { ' ' };
                let i = if f.contains(CvarFlags::INIT) {
                    'I'
                } else {
                    ' '
                };
                let a = if f.contains(CvarFlags::ARCHIVE) {
                    'A'
                } else {
                    ' '
                };
                let l = if f.contains(CvarFlags::LATCH) {
                    'L'
                } else {
                    ' '
                };
                let c = if f.contains(CvarFlags::CHEAT) {
                    'C'
                } else {
                    ' '
                };
                out.push_str(&format!(
                    "{s}{u}{r}{i}{a}{l}{c} {} \"{}\"\n",
                    cvar.name(),
                    cvar.value()
                ));
                count += 1;
            }
            out.push_str(&format!("{count} total cvars\n"));
            return out;
        }
        if cmd.eq_ignore_ascii_case("reset") && args.argc() >= 2 {
            let name = args.argv(1).to_owned();
            let prev_val = self.state.cvars.get_str(&name).map(str::to_owned);
            return match self.state.cvars.reset(&name) {
                Ok(cv) => {
                    let canonical = cv.name().to_owned();
                    let active_val = cv.value().to_owned();
                    let pending_latch = cv.latched_value().map(str::to_owned);
                    let flags = cv.flags();
                    if prev_val.as_deref() != Some(active_val.as_str()) {
                        self.state.bot_cvar_overrides.clear(&canonical);
                        self.state.sync_config_from_cvar(&canonical, &active_val);
                        if flags.intersects(CvarFlags::SERVERINFO | CvarFlags::SYSTEMINFO) {
                            self.state.sync_and_broadcast_info_configstrings(flags);
                        }
                    } else {
                        self.state.bot_cvar_overrides.clear(&canonical);
                        if canonical.is_char_boundary(4)
                            && canonical[..4].eq_ignore_ascii_case("bot_")
                        {
                            self.state.bot_cvars_dirty = true;
                        }
                    }
                    if pending_latch.is_some() {
                        format!("\"{canonical}\" will be reset upon restarting.\n")
                    } else {
                        format!("\"{canonical}\" reset to \"{active_val}\"\n")
                    }
                }
                Err(err) => format!("{err}\n"),
            };
        }
        if cmd.eq_ignore_ascii_case("serverinfo") {
            let info = self.state.build_serverinfo();
            let mut out = String::from("Server info settings:\n");
            for (k, v) in info.iter() {
                out.push_str(&format!("{k:<24} {v}\n"));
            }
            return out;
        }
        if cmd.eq_ignore_ascii_case("systeminfo") {
            let info = self.state.build_systeminfo();
            let mut out = String::from("System info settings:\n");
            for (k, v) in info.iter() {
                out.push_str(&format!("{k:<24} {v}\n"));
            }
            return out;
        }
        if cmd.eq_ignore_ascii_case("dumpuser") && args.argc() >= 2 {
            let target = args.argv(1);
            let found = self.state.clients.iter().flatten().find(|c| {
                matches!(
                    c.state,
                    ClientSlotState::Connected | ClientSlotState::Primed | ClientSlotState::Active
                ) && (c.client_num.to_string() == target || c.name().eq_ignore_ascii_case(target))
            });
            let Some(client) = found else {
                return format!("Player '{target}' is not on the server.\n");
            };
            let mut out = String::from("userinfo\n--------\n");
            for (k, v) in client.userinfo.iter() {
                out.push_str(&format!("{k:<20} {v}\n"));
            }
            return out;
        }
        if (cmd.eq_ignore_ascii_case("map") || cmd.eq_ignore_ascii_case("devmap"))
            && args.argc() >= 2
        {
            let cheats = cmd.eq_ignore_ascii_case("devmap");
            self.state.cvars.set_cheats_enabled(cheats);
            let _ = self
                .state
                .cvars
                .force_set("sv_cheats", if cheats { "1" } else { "0" });
            let map_name = args.argv(1).to_owned();
            return match self.load_map_by_name(&map_name) {
                Ok(()) => format!("Loaded map {map_name}\n"),
                Err(err) => format!("Failed to load map {map_name}: {err}\n"),
            };
        }
        if cmd.eq_ignore_ascii_case("map_restart") {
            // Match ET:Legacy `SV_MapRestart_f` (`com_frameTime == sv.serverId` guard): ignore a
            // second `map_restart` queued during the same server frame (e.g. `G_configSet`
            // re-emitting `map_restart 0 5` inside `GAME_INIT(..., restart = qtrue)`).
            if self.last_restart_frame == Some(self.frame_count) {
                return String::new();
            }
            let delay_secs = if args.argc() >= 2 {
                args.argv(1).parse::<i32>().unwrap_or(0)
            } else {
                0
            };
            if delay_secs > 0 {
                self.restart_time_ms = Some(
                    self.state
                        .level_time_ms
                        .saturating_add(delay_secs.saturating_mul(1000)),
                );
                self.state.send_server_command(
                    -1,
                    &format!("cp \"Restarting in {delay_secs} seconds...\n\""),
                );
                return format!("Scheduled map_restart in {delay_secs}s\n");
            }
            let cur_gs = self.state.cvars.get_i32("gamestate").unwrap_or(-1);
            let has_gs_arg = args.argc() > 2;
            let req_gs = if has_gs_arg {
                args.argv(2).parse::<i32>().unwrap_or(0)
            } else {
                0
            };
            let target_gs = if has_gs_arg {
                if req_gs == 0 && cur_gs == 3 {
                    Some(2)
                } else if req_gs == cur_gs && req_gs != 0 {
                    None
                } else {
                    let not_warmup = req_gs != 2;
                    if ((cur_gs == 4 || cur_gs == 3) || (cur_gs == 5 && req_gs != 4)) && not_warmup
                    {
                        None
                    } else if req_gs == 5 {
                        Some(2)
                    } else {
                        Some(req_gs)
                    }
                }
            } else if cur_gs == 3 {
                Some(2)
            } else if cur_gs == 4 || cur_gs == 5 {
                None
            } else {
                Some(0)
            };
            let Some(new_gs) = target_gs else {
                return String::new();
            };
            let _ = self.state.cvars.force_set("gamestate", &new_gs.to_string());
            self.restart_time_ms = None;
            return match self.perform_map_restart(now) {
                Ok(()) => "Map restarted.\n".to_owned(),
                Err(err) => format!("Failed to restart map: {err}\n"),
            };
        }
        if cmd.eq_ignore_ascii_case("quit") {
            self.shutdown(now);
            return "Server shutting down.\n".to_owned();
        }
        if (cmd.eq_ignore_ascii_case("set")
            || cmd.eq_ignore_ascii_case("seta")
            || cmd.eq_ignore_ascii_case("sets")
            || cmd.eq_ignore_ascii_case("setu")
            || cmd.eq_ignore_ascii_case("setl"))
            && args.argc() >= 3
        {
            let name = args.argv(1).to_owned();
            let value = args.args_from(2);
            let extra_flags = if cmd.eq_ignore_ascii_case("seta") {
                CvarFlags::ARCHIVE
            } else if cmd.eq_ignore_ascii_case("sets") {
                CvarFlags::SERVERINFO
            } else if cmd.eq_ignore_ascii_case("setu") {
                CvarFlags::USERINFO
            } else {
                CvarFlags::empty()
            };
            let latched = cmd.eq_ignore_ascii_case("setl");
            return self.set_console_cvar(&name, &value, extra_flags, latched);
        }
        if cmd.eq_ignore_ascii_case("vstr") && args.argc() >= 2 {
            if vstr_depth >= MAX_VSTR_DEPTH {
                tracing::warn!(depth = vstr_depth, "aborted recursive vstr expansion");
                return "vstr recursion limit exceeded\n".to_owned();
            }
            let name = args.argv(1);
            if let Some(val) = self.state.cvars.get_str(name).map(str::to_owned) {
                return self.execute_console_command_inner(&val, now, vstr_depth + 1);
            }
            return format!("Cvar \"{name}\" not found\n");
        }
        if cmd.eq_ignore_ascii_case("exec") && args.argc() >= 2 {
            let raw_name = args.argv(1);
            let cfg_name = if raw_name.to_ascii_lowercase().ends_with(".cfg") {
                raw_name.to_owned()
            } else {
                format!("{raw_name}.cfg")
            };
            let bytes = self
                .state
                .resolve_home_file_path(&cfg_name)
                .filter(|p| p.is_file())
                .and_then(|p| fs::read(p).ok())
                // Configs run with full server-console trust (`rconPassword`, `map`, ...): only
                // loose files and the stock paks may supply them, never a community map pak
                // that happens to ship `autoexec.cfg` or `mapconfigs/<map>.cfg`.
                .or_else(|| self.state.vfs.read_loose_bytes(&cfg_name).ok())
                .or_else(|| self.state.vfs.read_base_bytes(&cfg_name).ok());
            let Some(bytes) = bytes else {
                return format!("couldn't exec {cfg_name}\n");
            };
            let text = etgold_vfs::decode_et_text(&bytes);
            let lines: Vec<&str> = text
                .lines()
                .map(strip_cfg_line_comment)
                .filter(|line| !line.trim().is_empty())
                .collect();
            // `EXEC_INSERT` (1): insert in reverse so nested `exec` runs before later lines.
            for line in lines.into_iter().rev() {
                self.state.send_console_command(1, line);
            }
            return format!("execing {cfg_name}\n");
        }
        if cmd.eq_ignore_ascii_case("nextmap") {
            if let Some(next_cmd) = self
                .state
                .cvars
                .get_str("nextmap")
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
            {
                if vstr_depth >= MAX_VSTR_DEPTH {
                    return "vstr recursion limit exceeded\n".to_owned();
                }
                return self.execute_console_command_inner(&next_cmd, now, vstr_depth + 1);
            }
            if !self.state.config.map_rotation.is_empty() {
                let current = &self.state.world.map_name;
                let next_idx = self
                    .state
                    .config
                    .map_rotation
                    .iter()
                    .position(|m| m.name.eq_ignore_ascii_case(current))
                    .map_or(0, |i| (i + 1) % self.state.config.map_rotation.len());
                let next_name = self.state.config.map_rotation[next_idx].name.clone();
                return match self.load_map_by_name(&next_name) {
                    Ok(()) => format!("Loaded map {next_name}\n"),
                    Err(err) => format!("Failed to load map {next_name}: {err}\n"),
                };
            }
            return "No nextmap configured.\n".to_owned();
        }
        if cmd.eq_ignore_ascii_case("review") || cmd.eq_ignore_ascii_case("review_list") {
            let flagged = self.admin_review.flagged_players();
            if flagged.is_empty() {
                return "No flagged players in review queue.\n".to_owned();
            }
            let mut out = String::from("slot score  clips reports name\n");
            for entry in flagged {
                let clips: Vec<String> = entry.clip_ids.iter().map(u64::to_string).collect();
                let _ = writeln!(
                    out,
                    "{:<4} {:<6.1} [{}] ({}) {}",
                    entry.client_num,
                    entry.suspicion_score,
                    clips.join(","),
                    entry.reports.len(),
                    entry.player_name
                );
            }
            return out;
        }
        if cmd.eq_ignore_ascii_case("review_clip") {
            if args.argc() < 2 {
                return "Usage: review_clip <clip_id> [save]\n".to_owned();
            }
            let Ok(clip_id) = args.argv(1).parse::<u64>() else {
                return "Invalid clip_id.\n".to_owned();
            };
            let Some(clip) = self.admin_review.clip(clip_id) else {
                return format!("Evidence clip #{clip_id} not found.\n");
            };
            let mut out = format!(
                "Clip #{}: slot={} map={} window={}..{}ms frames={} bytes={} reason=\"{}\"\n",
                clip.clip_id,
                clip.subject_client,
                clip.map_name,
                clip.start_time_ms,
                clip.end_time_ms,
                clip.frames.len(),
                clip.estimated_bytes(),
                clip.reason
            );
            if args.argc() >= 3
                && args.argv(2).eq_ignore_ascii_case("save")
                && let Some(home_dir) = self.state.home_game_dir()
            {
                let path = home_dir
                    .join("evidence_clips")
                    .join(format!("clip_{clip_id}.egcl"));
                let _ = clip.flush_to_path_async(path.clone());
                let _ = writeln!(out, "Queued async clip flush to {}", path.display());
            }
            return out;
        }
        if cmd.eq_ignore_ascii_case("review_clear") {
            if args.argc() < 2 {
                return "Usage: review_clear <slot>\n".to_owned();
            }
            let Ok(target_slot) = args.argv(1).parse::<i32>() else {
                return "Invalid client slot.\n".to_owned();
            };
            let cleared = self.admin_review.clear_flag(target_slot);
            self.suspicion.clear_flag(target_slot);
            return if cleared {
                format!("Cleared review flag for client {target_slot}.\n")
            } else {
                format!("Client {target_slot} was not flagged.\n")
            };
        }
        if cmd.eq_ignore_ascii_case("spectate_flag") {
            if args.argc() < 2 {
                return "Usage: spectate_flag <admin_slot> [target_slot|next|off]\n".to_owned();
            }
            let Ok(admin_slot) = args.argv(1).parse::<i32>() else {
                return "Invalid admin slot.\n".to_owned();
            };
            let target = if args.argc() < 3 || args.argv(2).eq_ignore_ascii_case("off") {
                None
            } else if args.argv(2).eq_ignore_ascii_case("next") {
                self.admin_review
                    .flagged_players()
                    .first()
                    .map(|entry| entry.client_num)
            } else {
                match args.argv(2).parse::<i32>() {
                    Ok(t) => Some(t),
                    Err(_) => return "Invalid target slot.\n".to_owned(),
                }
            };
            self.admin_review
                .set_first_person_spectate(admin_slot, target);
            return match target {
                Some(t) => format!("Admin {admin_slot} now spectating flagged client {t}.\n"),
                None => format!("Cleared first-person spectate target for admin {admin_slot}.\n"),
            };
        }
        if cmd.eq_ignore_ascii_case("fp_list") || cmd.eq_ignore_ascii_case("fp_bans") {
            let now_epoch = current_unix_epoch_secs();
            let bans = self.fingerprints.active_bans(now_epoch);
            let mut out = format!(
                "Fingerprints stored: {} (active bans: {})\n",
                self.fingerprints.len(),
                bans.len()
            );
            for (id, fp) in bans {
                let _ = writeln!(
                    out,
                    "  {id} subnet={} expires={} clip={:?} names=[{}]",
                    fp.network.subnet.to_bucket_string(),
                    fp.ban_expires_epoch_secs.unwrap_or(0),
                    fp.evidence_clip_id,
                    fp.identity.names.join(", ")
                );
            }
            return out;
        }
        if cmd.eq_ignore_ascii_case("fp_ban") {
            if args.argc() < 2 {
                return "Usage: fp_ban <slot_or_record_id> [days] [clip_id]\n".to_owned();
            }
            let target = args.argv(1).to_owned();
            let days = if args.argc() >= 3 {
                args.argv(2)
                    .parse::<u64>()
                    .unwrap_or(DEFAULT_FP_BAN_DAYS)
                    .clamp(1, 3650)
            } else {
                DEFAULT_FP_BAN_DAYS
            };
            let clip_id = if args.argc() >= 4 {
                args.argv(3).parse::<u64>().ok()
            } else {
                None
            };
            let now_epoch = current_unix_epoch_secs();
            let expires = now_epoch.saturating_add(days.saturating_mul(SECS_PER_DAY));
            let resolved_slot = target.parse::<usize>().ok().filter(|&idx| {
                self.state
                    .clients
                    .get(idx)
                    .and_then(Option::as_ref)
                    .is_some_and(|c| ServerState::is_live_client_state(c.state))
            });
            let record_id = if let Some(slot_idx) = resolved_slot {
                self.update_client_fingerprint(slot_idx, now_epoch, false);
                self.state.clients[slot_idx]
                    .as_ref()
                    .and_then(|c| c.fingerprint_id.clone())
            } else {
                Some(target.clone())
            };
            let Some(record_id) = record_id else {
                return format!("No fingerprint record associated with '{target}'.\n");
            };
            if !self
                .fingerprints
                .set_ban(&record_id, Some(expires), clip_id)
            {
                return format!("Fingerprint record '{record_id}' not found.\n");
            }
            self.persist_fingerprints();
            if let Some(slot_idx) = resolved_slot {
                let _ = self.drop_client_slot(slot_idx, "Banned from server", now);
            }
            return format!("Banned fingerprint '{record_id}' for {days} day(s).\n");
        }
        if cmd.eq_ignore_ascii_case("fp_unban") {
            if args.argc() < 2 {
                return "Usage: fp_unban <record_id>\n".to_owned();
            }
            let record_id = args.argv(1).to_owned();
            if !self.fingerprints.set_ban(&record_id, None, None) {
                return format!("Fingerprint record '{record_id}' not found.\n");
            }
            self.persist_fingerprints();
            return format!("Cleared ban on fingerprint '{record_id}'.\n");
        }
        if cmd.eq_ignore_ascii_case("fp_export") {
            if args.argc() < 3 {
                return "Usage: fp_export <record_id> <shared_secret> [reason]\n".to_owned();
            }
            let record_id = args.argv(1);
            let secret = args.argv(2);
            let reason = if args.argc() >= 4 {
                args.args_from(3)
            } else {
                "banned".to_owned()
            };
            let Some(fp) = self.fingerprints.get(record_id) else {
                return format!("Fingerprint record '{record_id}' not found.\n");
            };
            let expires = fp.ban_expires_epoch_secs.unwrap_or_else(|| {
                current_unix_epoch_secs().saturating_add(DEFAULT_FP_BAN_DAYS * SECS_PER_DAY)
            });
            let entry = SharedBanEntry::from_fingerprint(fp, secret.as_bytes(), reason, expires);
            return format!(
                "SharedBanEntry record={record_id} subnet_hash={} handshake_hash={} \
                 clock_skew={} input_step={} clip={:?} expires={}\n",
                entry.subnet_hash,
                entry.handshake_hash,
                entry.clock_skew_hashes.is_some(),
                entry.input_step_hashes.is_some(),
                entry.evidence_clip_id,
                entry.expires_epoch_secs
            );
        }
        if cmd.eq_ignore_ascii_case("fp_purge") {
            let purged = self.fingerprints.purge_expired(current_unix_epoch_secs());
            if purged > 0 {
                self.persist_fingerprints();
            }
            return format!("Purged {purged} expired fingerprint record(s).\n");
        }
        if cmd.eq_ignore_ascii_case("xpsave_list") || cmd.eq_ignore_ascii_case("xpsave_status") {
            return self.execute_xpsave_list();
        }
        if cmd.eq_ignore_ascii_case("xpsave_purge") {
            return self.execute_xpsave_purge();
        }
        if cmd.eq_ignore_ascii_case("xpsave_reset") {
            let target = if args.argc() >= 2 { args.argv(1) } else { "" };
            return self.execute_xpsave_reset(target);
        }

        if cmd.eq_ignore_ascii_case("bot") && self.native_bots_enabled() {
            return self.execute_omnibot_console_command(&args, now);
        }
        if cmd.eq_ignore_ascii_case("addbot") || cmd.eq_ignore_ascii_case("kickbots") {
            if !self.native_bots_enabled() {
                if self.state.cvars.get_i32("omnibot_enable").unwrap_or(0) != 0 {
                    let forwarded = if cmd.eq_ignore_ascii_case("kickbots") {
                        "bot kickall".to_owned()
                    } else {
                        match parse_bot_command(trimmed) {
                            Ok(BotCommand::AddBot { team, class, name }) => {
                                let mut fwd = String::from("bot addbot");
                                if let Some(t) = team {
                                    let tid = match t {
                                        BotTeam::Axis => "1",
                                        BotTeam::Allies => "2",
                                        BotTeam::Spectator => "3",
                                    };
                                    let _ = write!(fwd, " {tid}");
                                    if let Some(c) = class {
                                        let _ = write!(fwd, " {}", bot_class_to_omnibot_id(c));
                                        if let Some(n) = name {
                                            let _ = write!(fwd, " {n}");
                                        }
                                    }
                                }
                                fwd
                            }
                            _ => format!("bot {trimmed}"),
                        }
                    };
                    self.state.cmd_args = CmdArgs::tokenize(&forwarded);
                    return match self.hosts.active_mut().console_command(&mut self.state) {
                        Ok(true) => String::new(),
                        Ok(false) => "Omni-Bot did not handle forwarded bot command.\n".to_owned(),
                        Err(err) => format!("Game error: {err}\n"),
                    };
                }
                self.state.cmd_args = args;
                return match self.hosts.active_mut().console_command(&mut self.state) {
                    Ok(true) => String::new(),
                    Ok(false) => "Native bots are disabled on Classic maps; enable Omni-Bot \
                         (omnibot_enable 1) or use 'bot ...' instead.\n"
                        .to_owned(),
                    Err(err) => format!("Game error: {err}\n"),
                };
            }
            let parsed = match parse_bot_command(trimmed) {
                Ok(c) => c,
                Err(err) => return format!("{err}\n"),
            };
            return self.execute_native_bot_command(parsed, now);
        }
        if cmd.eq_ignore_ascii_case("bot_status") {
            return self.format_bot_status();
        }
        if cmd.eq_ignore_ascii_case("bot_debug") {
            if !self.native_bots_enabled() {
                return "Native bot debug is disabled on Classic maps; bots are managed by \
                        Omni-Bot.\n"
                    .to_owned();
            }
            if args.argc() >= 2 {
                let raw = args.args_from(1);
                match BotDebugConfig::parse_command_arg(&raw) {
                    Ok(cfg) => {
                        self.bot_runtime.scheduler.config.debug = cfg;
                        let _ = self
                            .state
                            .cvars
                            .force_set("bot_debug", &cfg.mask.to_string());
                        return format!(
                            "bot_debug set to 0x{:x} ({})\n",
                            cfg.mask,
                            self.bot_runtime.scheduler.telemetry().summary_line()
                        );
                    }
                    Err(err) => return format!("{err}\n"),
                }
            }
            let mask = self.bot_runtime.scheduler.config.debug.mask;
            let telem = self.bot_runtime.scheduler.telemetry();
            let mut out = format!("bot_debug mask=0x{mask:x}\n{}\n", telem.summary_line());
            for ev in telem.stuck_events().iter().rev().take(8) {
                let _ = writeln!(
                    out,
                    "  stuck tick={} slot={} tier={} pos=({:.0},{:.0},{:.0})",
                    ev.tick, ev.client_num, ev.recovery_tier, ev.pos.x, ev.pos.y, ev.pos.z
                );
            }
            return out;
        }

        // Delegate to game host console command handler.
        self.state.cmd_args = args;
        match self.hosts.active_mut().console_command(&mut self.state) {
            Ok(true) => String::new(),
            Ok(false) => {
                if let Some(cv) = self.state.cvars.get(&cmd) {
                    if self.state.cmd_args.argc() == 1 {
                        let canonical = cv.name().to_owned();
                        let val = cv.value().to_owned();
                        let def = cv.reset_value().to_owned();
                        if let Some(latched) = cv.latched_value() {
                            return format!(
                                "\"{canonical}\" is:\"{val}\" default:\"{def}\" latched:\"{latched}\"\n"
                            );
                        }
                        return format!("\"{canonical}\" is:\"{val}\" default:\"{def}\"\n");
                    }
                    let val = self.state.cmd_args.args_from(1);
                    return self.set_console_cvar(&cmd, &val, CvarFlags::empty(), false);
                }
                format!("Unknown command \"{cmd}\"\n")
            }
            Err(err) => format!("Game error: {err}\n"),
        }
    }
}
