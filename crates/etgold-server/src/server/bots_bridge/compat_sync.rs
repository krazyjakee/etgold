//! Classic `bot_engine` lifecycle reconciliation and `omni-bot.cfg` compatibility sync.

use std::time::Instant;

use etgold_cvar::CvarFlags;
use etgold_net::EtGoldServerMode;

use crate::bots::{
    BotDifficultyMode, BotFillMode, MAX_BOT_SLOTS, load_omnibot_cfg, load_or_bake_navmesh_from_vfs,
    omnibot_difficulty_to_native, omnibot_max_bots_per_team_cap,
};
use crate::server::DedicatedServer;
use crate::server::engine_bridge::ServerState;

impl DedicatedServer {
    /// Synchronize active [`crate::bots::BotRuntime`] lifecycle with the current `bot_engine` /
    /// server mode whenever `bot_engine` changes on an already-loaded Classic map.
    pub(in crate::server) fn reconcile_bot_engine_state(&mut self) {
        if !self.game_initialized || self.state.mode != EtGoldServerMode::Classic {
            return;
        }
        if self.native_bots_enabled() {
            // Drop any legacy Omni-Bot slots not managed by `BotRuntime` so the two engines
            // never share or fight over Classic client slots.
            let unmanaged_bots: Vec<usize> = self
                .state
                .clients
                .iter()
                .enumerate()
                .filter_map(|(idx, slot)| {
                    let c = slot.as_ref()?;
                    (c.is_bot
                        && ServerState::is_live_client_state(c.state)
                        && self.bot_runtime.manager.agent(idx).is_none())
                    .then_some(idx)
                })
                .collect();
            let now = Instant::now();
            for slot_idx in unmanaged_bots {
                let _ = self.drop_client_slot(slot_idx, "Switched bot_engine to native", now);
            }
            if self.bot_runtime.classic_goals.is_none() && self.territory_engine.is_none() {
                let map_name = self.state.world.map_name.clone();
                let navmesh = load_or_bake_navmesh_from_vfs(
                    &self.state.vfs,
                    &self.state.config.fs_homepath,
                    &map_name,
                );
                if let Some(ref nav) = navmesh {
                    tracing::info!(
                        map = %map_name,
                        polys = nav.total_polys(),
                        offmesh = nav.offmesh_links.len(),
                        "loaded ENAV1 navmesh for Classic native bot AI"
                    );
                }
                self.state.world.set_navmesh(navmesh);
                let entity_string = self.state.world.collision().entity_string().to_owned();
                let gametype = self.state.config.gametype;
                self.bot_runtime.on_map_change_with_world(
                    &map_name,
                    &entity_string,
                    gametype,
                    false,
                    &self.state.vfs,
                    Some(self.state.world.collision()),
                );
                self.sync_native_serverinfo_status();
            }
        } else if self.bot_runtime.manager.bot_count() > 0
            || self.bot_runtime.classic_goals.is_some()
        {
            let native_slots: Vec<usize> = self
                .bot_runtime
                .manager
                .agents()
                .map(|a| a.client_num)
                .collect();
            let now = Instant::now();
            for slot_idx in native_slots {
                if !self.drop_client_slot(slot_idx, "Switched bot_engine away from native", now) {
                    self.bot_runtime.on_bot_removed(slot_idx);
                }
            }
            self.state.world.set_navmesh(None);
            self.bot_runtime.reset_for_classic_map();
            self.state
                .sync_and_broadcast_info_configstrings(CvarFlags::SERVERINFO);
        }
    }

    /// Synchronize standard ET:Legacy Omni-Bot configuration (`omnibot_enable`, `omnibot_path`,
    /// and `omni-bot.cfg`) into ETGold's native [`crate::bots::BotRuntime`] for any fields that
    /// were not explicitly overridden via `bot_*` cvars.
    pub(in crate::server) fn sync_omnibot_compat_config(&mut self) {
        self.reconcile_bot_engine_state();
        let Some(omnibot_enable) = self.state.cvars.get_i32("omnibot_enable") else {
            return;
        };
        let overrides = self.state.bot_cvar_overrides;
        let prev_min = self.bot_runtime.manager.config.min_players;
        let prev_floor = self.bot_runtime.omnibot_min_bots;
        let prev_max = self.bot_runtime.manager.config.max_bots;
        let prev_diff = self.bot_runtime.manager.config.difficulty;
        let prev_fill = self.bot_runtime.fill_mode;
        let prev_enable = self.bot_runtime.manager.config.enable;
        let prev_sleep = self.bot_runtime.scheduler.config.sleep_when_empty;

        if omnibot_enable == 0 {
            if self.bot_runtime.omnibot_cfg_applied {
                self.bot_runtime.omnibot_cfg_applied = false;
                if !overrides.min_players {
                    self.bot_runtime.manager.config.min_players = 0;
                    self.bot_runtime.omnibot_min_bots = 0;
                    let _ = self.state.cvars.force_set("bot_minplayers", "0");
                }
                if !overrides.fill_mode {
                    self.bot_runtime.fill_mode = BotFillMode::MinPlayers;
                    let mode_str = BotFillMode::MinPlayers.as_str();
                    let _ = self.state.cvars.force_set("bot_fill_mode", mode_str);
                }
                self.bot_runtime.quota_dirty = true;
                self.state
                    .sync_and_broadcast_info_configstrings(CvarFlags::SERVERINFO);
            }
            return;
        }

        let omnibot_path = self.state.cvars.get_str("omnibot_path");
        let loaded = load_omnibot_cfg(
            omnibot_path,
            &self.state.config.fs_basepath,
            &self.state.config.fs_homepath,
            &self.state.config.fs_game,
        );
        let Some((cfg_path, omni)) = loaded else {
            tracing::debug!(
                omnibot_path = omnibot_path.unwrap_or(""),
                "omnibot_enable is active but no omni-bot.cfg was found for native bot fallback"
            );
            return;
        };

        if !overrides.enable {
            self.bot_runtime.manager.config.enable = true;
            let _ = self.state.cvars.force_set("bot_enable", "1");
        }

        let omni_max = omni.max_bots.unwrap_or(-1);
        let omni_min = omni.min_bots.unwrap_or(-1);
        if !overrides.min_players {
            if omni_max > 0 {
                let target = (omni_max as usize).min(MAX_BOT_SLOTS);
                self.bot_runtime.manager.config.min_players = target;
                self.bot_runtime.omnibot_min_bots = if omni_min > 0 {
                    (omni_min as usize).min(MAX_BOT_SLOTS)
                } else {
                    0
                };
                if !overrides.fill_mode {
                    self.bot_runtime.fill_mode = BotFillMode::MinPlayers;
                    let mode_str = BotFillMode::MinPlayers.as_str();
                    let _ = self.state.cvars.force_set("bot_fill_mode", mode_str);
                }
                let target_str = target.to_string();
                let _ = self.state.cvars.force_set("bot_minplayers", &target_str);
            } else if omni_min > 0 {
                let target = (omni_min as usize).min(MAX_BOT_SLOTS);
                self.bot_runtime.manager.config.min_players = target;
                self.bot_runtime.omnibot_min_bots = target;
                if !overrides.fill_mode {
                    self.bot_runtime.fill_mode = BotFillMode::Fixed;
                    let mode_str = BotFillMode::Fixed.as_str();
                    let _ = self.state.cvars.force_set("bot_fill_mode", mode_str);
                }
                let target_str = target.to_string();
                let _ = self.state.cvars.force_set("bot_minplayers", &target_str);
            } else {
                self.bot_runtime.manager.config.min_players = 0;
                self.bot_runtime.omnibot_min_bots = 0;
                let _ = self.state.cvars.force_set("bot_minplayers", "0");
            }
        }

        if !overrides.max_bots
            && let Some(per_team) = omni.max_bots_per_team
            && let Some(cap) = omnibot_max_bots_per_team_cap(per_team)
        {
            self.bot_runtime.max_bots_per_team = Some((per_team as usize).min(MAX_BOT_SLOTS / 2));
            self.bot_runtime.manager.config.max_bots = cap;
            let _ = self.state.cvars.force_set("bot_maxbots", &cap.to_string());
        }

        if let Some(balance) = omni.balance_teams {
            self.bot_runtime.balance_teams = balance;
        }

        if !overrides.difficulty
            && let Some(raw_diff) = omni.current_difficulty
            && let Some(native_diff) = omnibot_difficulty_to_native(raw_diff)
        {
            self.bot_runtime.manager.config.difficulty = native_diff;
            self.bot_runtime.manager.config.difficulty_mode = BotDifficultyMode::Fixed(native_diff);
            let diff_str = native_diff.as_i32().to_string();
            let _ = self.state.cvars.force_set("bot_difficulty", &diff_str);
            let _ = self.state.cvars.force_set("bot_skill", &diff_str);
        }

        if !overrides.move_skill
            && let Some(ms) = omni.combat_movement.resolved_move_skill()
        {
            self.bot_runtime.set_move_skill(ms);
            let ms_str = ms.as_i32().to_string();
            let _ = self.state.cvars.force_set("bot_moveskill", &ms_str);
        }

        if !overrides.sleep_when_empty
            && let Some(sleep_bots) = omni.sleep_bots
        {
            self.bot_runtime.scheduler.config.sleep_when_empty = sleep_bots;
            let sleep_str = if sleep_bots { "1" } else { "0" };
            let _ = self
                .state
                .cvars
                .force_set("bot_sleep_when_empty", sleep_str);
        }

        self.bot_runtime
            .weapon_restrictions
            .apply_omnibot_heavy_weapons(&omni.heavy_weapons);

        let changed = self.bot_runtime.manager.config.min_players != prev_min
            || self.bot_runtime.omnibot_min_bots != prev_floor
            || self.bot_runtime.manager.config.max_bots != prev_max
            || self.bot_runtime.manager.config.difficulty != prev_diff
            || self.bot_runtime.fill_mode != prev_fill
            || self.bot_runtime.manager.config.enable != prev_enable
            || self.bot_runtime.scheduler.config.sleep_when_empty != prev_sleep;
        if changed || !self.bot_runtime.omnibot_cfg_applied {
            tracing::info!(
                path = %cfg_path.display(),
                min_players = self.bot_runtime.manager.config.min_players,
                min_bots_floor = self.bot_runtime.omnibot_min_bots,
                fill_mode = self.bot_runtime.fill_mode.as_str(),
                difficulty = self.bot_runtime.manager.config.difficulty.as_i32(),
                sleep_when_empty = self.bot_runtime.scheduler.config.sleep_when_empty,
                "applied omni-bot.cfg settings to native bot runtime"
            );
            self.bot_runtime.quota_dirty = true;
            if self.native_bots_enabled() {
                self.state
                    .sync_and_broadcast_info_configstrings(CvarFlags::SERVERINFO);
            }
        }
        self.bot_runtime.omnibot_cfg_applied = true;
    }
}
