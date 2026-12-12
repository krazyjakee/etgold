//! Human-readable bot status formatting (`bot status` / `rollcall`) and `CS_SERVERINFO`
//! `P` / `omnibot_playing` synchronization.

use std::fmt::Write as _;

use etgold_cvar::CvarFlags;
use etgold_net::EtGoldServerMode;

use crate::interest::EntityTeam;
use crate::server::DedicatedServer;
use crate::server::engine_bridge::ServerState;
use crate::server::snapshots::team_from_player_state;

impl DedicatedServer {
    pub(in crate::server) fn format_bot_status(&self) -> String {
        if !self.native_bots_enabled() {
            let omnibot_enable = self.state.cvars.get_i32("omnibot_enable").unwrap_or(0);
            return format!(
                "bots: native_ai=disabled (Classic map uses Omni-Bot; bot_engine={}) bots={} \
                 humans={} omnibot_enable={omnibot_enable}\n",
                self.state.bot_engine.as_str(),
                self.state.active_bot_count(),
                self.state.human_client_count(),
            );
        }
        let cfg = &self.bot_runtime.manager.config;
        let (bot_ax, bot_al) = self.bot_runtime.manager.team_counts();
        let nav_str = self.state.world.navmesh().map_or_else(
            || "none".to_owned(),
            |nav| format!("{} polys", nav.total_polys()),
        );
        let mode_str = if self.territory_engine.is_some() {
            "territory".to_owned()
        } else if let Some(goals) = self.bot_runtime.classic_goals.as_ref() {
            format!(
                "classic({:?}, {} goals)",
                self.bot_runtime.classic_mode,
                goals.goals.len()
            )
        } else {
            "none".to_owned()
        };
        let mut out = format!(
            "bots: total={} (axis={} allies={}) humans={} engine={} enable={} fill={} min={} \
             max={} skill={} moveskill={} balance={} paused={} sleep_when_empty={} nav={} \
             ai_mode={}\n{}\n",
            self.bot_runtime.manager.bot_count(),
            bot_ax,
            bot_al,
            self.state.human_client_count(),
            self.state.bot_engine.as_str(),
            u8::from(cfg.enable),
            self.bot_runtime.fill_mode.as_str(),
            cfg.min_players,
            cfg.max_bots,
            cfg.difficulty_mode.as_i32(),
            cfg.move_skill.as_i32(),
            u8::from(self.bot_runtime.balance_teams),
            u8::from(self.bot_runtime.bots_paused),
            u8::from(self.bot_runtime.scheduler.config.sleep_when_empty),
            nav_str,
            mode_str,
            self.bot_runtime.scheduler.telemetry().summary_line(),
        );
        for agent in self.bot_runtime.manager.agents() {
            let team_label = format!("{:?}", agent.team);
            let class_label = format!("{:?}", agent.class);
            let cid = agent.client_num as i32;
            let ps = self.hosts.active().client_player_state(cid);
            let pos = ps.origin;
            let seat = self
                .hosts
                .active()
                .bot_player_seat(cid)
                .map_or_else(String::new, |s| {
                    format!(
                        " seat={}:{}{}",
                        s.vehicle_entity_num,
                        s.seat_index,
                        self.bot_runtime.debug_vehicle_label(agent.client_num)
                    )
                });
            let path = agent.locomotion.path().map_or_else(
                || "none".to_owned(),
                |p| {
                    let wp = agent
                        .locomotion
                        .current_waypoint()
                        .map_or(-1.0, |w| w.pos.distance(pos));
                    format!(
                        "{}wp{} next={wp:.0}",
                        if p.partial { "partial:" } else { "" },
                        p.waypoints.len()
                    )
                },
            );
            let goal = agent.goal.map_or(-1.0, |g| g.distance(pos));
            let (forward, right) = self
                .state
                .clients
                .get(agent.client_num)
                .and_then(Option::as_ref)
                .map_or((0, 0), |c| {
                    (c.last_usercmd.forward_move, c.last_usercmd.right_move)
                });
            let _ = writeln!(
                out,
                "  slot={:<3} {:<18} team={:<6} class={:<9} vital={:?} hp={} score={} \
                 pos=({:.0},{:.0},{:.0}){seat} job={} goal_dist={goal:.0} path={path} \
                 move=({forward},{right}) speed_xy={:.0} stalled={}",
                agent.client_num,
                agent.name,
                team_label,
                class_label,
                agent.vital,
                ps.stats[0],
                ps.persistant[0],
                pos.x,
                pos.y,
                pos.z,
                self.bot_runtime.debug_job_label(agent.client_num),
                ps.velocity.truncate().length(),
                agent.locomotion.is_stalled(),
            );
        }
        out
    }

    /// Keep `CS_SERVERINFO` status cvars (`P`, `omnibot_playing`) accurate whenever ETGold's
    /// built-in bot runtime owns the active map (both Classic `qagame` and Native `.egw` maps),
    /// ensuring server browsers and `getstatus` reflect live bot counts and team slots.
    pub(in crate::server) fn sync_native_serverinfo_status(&mut self) {
        if !self.native_bots_enabled() || !self.game_initialized {
            return;
        }
        let mut changed = false;
        let is_classic = self.state.mode == EtGoldServerMode::Classic;
        let bot_str = self.state.active_bot_count().to_string();
        if self.state.cvars.get("omnibot_playing").is_none() && is_classic {
            let _ = self.state.cvars.register(
                "omnibot_playing",
                &bot_str,
                CvarFlags::SERVERINFO_NOUPDATE | CvarFlags::ROM,
            );
            changed = true;
        } else if self.state.cvars.get("omnibot_playing").is_some()
            && self.state.cvars.get_str("omnibot_playing") != Some(bot_str.as_str())
        {
            let _ = self.state.cvars.force_set("omnibot_playing", &bot_str);
            changed = true;
        }
        let team_map = self.build_native_team_map_string();
        if self.state.cvars.get("P").is_none() && is_classic {
            let _ = self.state.cvars.register(
                "P",
                &team_map,
                CvarFlags::SERVERINFO_NOUPDATE | CvarFlags::ROM,
            );
            changed = true;
        } else if self.state.cvars.get("P").is_some()
            && self.state.cvars.get_str("P") != Some(team_map.as_str())
        {
            let _ = self.state.cvars.force_set("P", &team_map);
            changed = true;
        }
        if changed {
            let serverinfo = self.state.build_serverinfo().to_wire_string();
            self.state.world.set_configstring(0, &serverinfo);
            self.state.invalidate_oob_cache();
        }
    }

    /// Compute ET's compact `P` team-map string (`-` empty, `1` Axis, `2` Allies, `3` Spectator)
    /// across active slots up to the highest connected client slot.
    fn build_native_team_map_string(&self) -> String {
        let mut last_live = None;
        for (idx, slot) in self.state.clients.iter().enumerate() {
            if slot
                .as_ref()
                .is_some_and(|c| ServerState::is_live_client_state(c.state))
            {
                last_live = Some(idx);
            }
        }
        let Some(last) = last_live else {
            return String::new();
        };
        let mut out = String::with_capacity(last + 1);
        for slot_idx in 0..=last {
            let Some(client) = self.state.clients[slot_idx].as_ref() else {
                out.push('-');
                continue;
            };
            if !ServerState::is_live_client_state(client.state) {
                out.push('-');
                continue;
            }
            let ps = self.hosts.active().client_player_state(slot_idx as i32);
            let ch = match team_from_player_state(&ps) {
                EntityTeam::Axis => '1',
                EntityTeam::Allies => '2',
                EntityTeam::Neutral => '3',
            };
            out.push(ch);
        }
        out
    }
}
