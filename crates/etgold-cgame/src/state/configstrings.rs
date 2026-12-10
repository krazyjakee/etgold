//! Gamestate / configstring application (`CG_ConfigStringModified`, `CG_ParseServerinfo`,
//! `CG_ParseFireteams` in `cg_servercmds.c`).

use etgold_cvar::InfoString;
use etgold_net::{Gamestate, is_vehicle_def_configstring};
use glam::Vec3;

use super::CGameState;
use crate::classes::Team;
use crate::engine_api::CGameShaderRemap;
use crate::objectives::{
    ActiveVote, CS_CHARACTERS, CS_SKINS, CS_STRINGS, ConfigstringDecoder, DecodedConfigstring,
    FireteamInfo, GameStateKind, MAX_CHARACTERS, MAX_CS_SKINS, MAX_CSSTRINGS, ObjectiveMarker,
    ObjectiveState, VOTE_DURATION_MS, parse_charge_times, parse_shader_state, parse_upgrade_range,
};
use crate::profile::GameProfile;

impl CGameState {
    /// Populate all configstrings and `local_client_num` from an initial [`Gamestate`].
    pub fn apply_gamestate(&mut self, gs: &Gamestate) {
        let map_locations = std::mem::take(&mut self.map_locations);
        self.reset();
        self.map_locations = map_locations;
        self.local_client_num = gs.client_num;
        for (&idx, val) in &gs.configstrings {
            self.apply_configstring_inner(idx, val, false);
        }
        if !self.fireteam_configstrings.is_empty() {
            self.parse_fireteams();
        }
        if !self.vehicle_def_configstrings.is_empty() {
            self.rebuild_vehicle_def_wire_entries();
        }
        // `CS_SHADERSTATE` indexes `CS_SHADERS`; resolve once the whole table is known.
        self.refresh_shader_state();
    }

    /// Resolve `CS_SHADERSTATE` against `CS_SHADERS` into [`CGameShaderRemap`]s, recording them
    /// in [`Self::shader_remaps`] (`CG_ShaderStateChanged`).
    pub fn refresh_shader_state(&mut self) -> Vec<CGameShaderRemap> {
        let remaps: Vec<CGameShaderRemap> = parse_shader_state(&self.shader_state)
            .into_iter()
            .filter_map(|(o, n, time_offset)| {
                Some(CGameShaderRemap {
                    old_shader: self.shaders.get(&o)?.clone(),
                    new_shader: self.shaders.get(&n)?.clone(),
                    time_offset,
                })
            })
            .collect();
        for r in &remaps {
            self.shader_remaps
                .insert(r.old_shader.to_ascii_lowercase(), r.clone());
        }
        remaps
    }

    /// Re-detect [`Self::game_profile`] from the server's `gamename` / `fs_game`
    /// ([`GameProfile::detect`]) once either is known. An ETGold Native server
    /// ([`Self::server_etgold_native`]) runs ETGold's own game module in the internal (ET:Legacy)
    /// numbering, whatever mod directory it advertises.
    fn refresh_game_profile(&mut self) {
        if self.server_etgold_native {
            self.game_profile = GameProfile::Legacy;
        } else if self.server_gamename.is_some() || self.server_fs_game.is_some() {
            self.game_profile = GameProfile::detect(
                self.server_gamename.as_deref(),
                self.server_fs_game.as_deref(),
            );
        }
    }

    /// Decode and apply a single Protocol 84 configstring `(index, value)`.
    pub fn apply_configstring(&mut self, index: u16, value: &str) {
        self.apply_configstring_inner(index, value, true);
    }

    fn apply_configstring_inner(&mut self, index: u16, value: &str, update_fireteams: bool) {
        self.cast.apply_configstring(index, value);
        self.objective_cs.apply_configstring(index, value);
        self.apply_territory_configstring(index, value);
        if is_vehicle_def_configstring(index) {
            if value.is_empty() {
                self.vehicle_def_configstrings.remove(&index);
            } else {
                self.vehicle_def_configstrings
                    .insert(index, value.to_owned());
            }
            if update_fireteams {
                self.rebuild_vehicle_def_wire_entries();
            }
            return;
        }
        if index == crate::objectives::CS_MODINFO {
            self.skill_rating.apply_modinfo(value);
        }
        for (base, len, table) in [
            (CS_SKINS, MAX_CS_SKINS, &mut self.model_skins),
            (CS_CHARACTERS, MAX_CHARACTERS, &mut self.characters),
        ] {
            if (base..base + len).contains(&index) {
                if value.trim().is_empty() {
                    table.remove(&(index - base));
                } else {
                    table.insert(index - base, value.trim().to_owned());
                }
            }
        }
        if (CS_STRINGS..CS_STRINGS + MAX_CSSTRINGS).contains(&index) {
            let slot = i32::from(index - CS_STRINGS);
            if value.is_empty() {
                self.cs_strings.remove(&slot);
            } else {
                self.cs_strings.insert(slot, value.to_owned());
            }
        }
        // Mod-specific low configstring layouts that differ from ET:Legacy:
        // - No Quarter (`nq` `bg_public.h`): `CS_REINFSEEDS = 28`, `CS_CHARGETIMES = 35`,
        //   `CS_NOQUARTERINFO = 37`, `CS_SKILLLEVELS = 38`, `CS_CONFIGNAME = 41`.
        // - ETJump (`etjump` `bg_public.h`): `CS_CHARGETIMES = 36`.
        match (self.game_profile, index) {
            (GameProfile::NoQuarter, 28) => {
                self.match_info.apply_reinforcement_seeds(value);
                return;
            }
            (GameProfile::NoQuarter, 35) | (GameProfile::Etjump, 36) => {
                self.team_charge_times = Some(parse_charge_times(value));
                return;
            }
            (GameProfile::NoQuarter, 37) => {
                let info = InfoString::parse(value);
                if let Some(dj) = info.get("D").and_then(|s| s.parse::<i32>().ok()) {
                    self.mod_flags.double_jump = dj != 0;
                }
                if let Some(djh) = info
                    .get("DH")
                    .and_then(|s| s.parse::<f32>().ok())
                    .filter(|h| h.is_finite() && *h >= 1.0 && *h <= 2.5)
                {
                    self.mod_flags.double_jump_height = djh;
                }
                return;
            }
            (GameProfile::NoQuarter, 38) => {
                self.skill_levels = Some(parse_upgrade_range(value));
                return;
            }
            (GameProfile::NoQuarter, 41) => {
                self.config_name = value.to_owned();
                return;
            }
            _ => {}
        }
        match ConfigstringDecoder::decode(index, value) {
            DecodedConfigstring::ServerInfo(info) => {
                self.server_gamename = Some(info.get("gamename").unwrap_or_default().to_owned());
                self.refresh_game_profile();
                if let Some(m) = info.get("mapname") {
                    self.match_info.map_name = m.to_owned();
                }
                if let Some(h) = info.get("sv_hostname") {
                    self.match_info.hostname = h.to_owned();
                }
                if let Some(tl) = info.get("timelimit").and_then(|v| v.parse::<f32>().ok()) {
                    self.match_info.time_limit_min = tl;
                }
                if let Some(v) = info
                    .get("g_redlimbotime")
                    .and_then(|s| s.parse::<i32>().ok())
                {
                    self.match_info.axis_reinforce_interval_ms = v;
                }
                if let Some(v) = info
                    .get("g_bluelimbotime")
                    .and_then(|s| s.parse::<i32>().ok())
                {
                    self.match_info.allies_reinforce_interval_ms = v;
                }
                if let Some(v) = info
                    .get("g_soldierChargeTime")
                    .and_then(|s| s.parse::<i32>().ok())
                {
                    self.match_info.charge_config.soldier_ms = v;
                }
                if let Some(v) = info
                    .get("g_medicChargeTime")
                    .and_then(|s| s.parse::<i32>().ok())
                {
                    self.match_info.charge_config.medic_ms = v;
                }
                if let Some(v) = info
                    .get("g_engineerChargeTime")
                    .and_then(|s| s.parse::<i32>().ok())
                {
                    self.match_info.charge_config.engineer_ms = v;
                }
                if let Some(v) = info
                    .get("g_LTChargeTime")
                    .and_then(|s| s.parse::<i32>().ok())
                {
                    self.match_info.charge_config.fieldops_ms = v;
                }
                if let Some(v) = info
                    .get("g_covertopschargeTime")
                    .and_then(|s| s.parse::<i32>().ok())
                {
                    self.match_info.charge_config.covertops_ms = v;
                }
                if let Some(v) = info.get("g_gametype").and_then(|s| s.parse::<i32>().ok()) {
                    self.match_info.gametype = v;
                }
                // Mod-specific serverinfo flags (ETPro, Jaymod, silEnT, N!tmod).
                if let Some(ver) = info
                    .get("mod_version")
                    .or_else(|| info.get("etpro_version"))
                    .filter(|s| !s.trim().is_empty())
                {
                    self.mod_flags.mod_version = Some(ver.trim().to_owned());
                }
                if let Some(ac) = info.get("b_anticheat").and_then(|s| s.parse::<i32>().ok()) {
                    self.mod_flags.b_anticheat = ac != 0;
                }
                if let Some(fp) = info
                    .get("b_fixedphysics")
                    .and_then(|s| s.parse::<i32>().ok())
                {
                    self.mod_flags.b_fixedphysics = Some(fp != 0);
                }
                if let Some(fps) = info
                    .get("b_fixedphysicsfps")
                    .and_then(|s| s.parse::<i32>().ok())
                    .filter(|&f| (20..=333).contains(&f))
                {
                    self.mod_flags.b_fixedphysics_fps = Some(fps);
                }
                if let Some(hs) = info
                    .get("b_sv_hitsounds")
                    .and_then(|s| s.parse::<i32>().ok())
                {
                    self.mod_flags.b_sv_hitsounds = hs != 0;
                }
                // Jaymod / silEnT / N!tmod `g_misc` double-jump flag (`0x20` = 32).
                if let Some(misc) = info.get("g_misc").and_then(|s| s.parse::<i32>().ok()) {
                    self.mod_flags.double_jump = (misc & 0x20) != 0;
                }
                if let Some(djh) = info
                    .get("g_doubleJumpHeight")
                    .and_then(|s| s.parse::<f32>().ok())
                    .filter(|h| h.is_finite() && *h >= 1.0 && *h <= 2.5)
                {
                    self.mod_flags.double_jump_height = djh;
                }
                if let Some(insanity) = info.get("jp_insanity").and_then(|s| s.parse::<i32>().ok())
                {
                    self.mod_flags.nq_insanity = insanity;
                }
            }
            DecodedConfigstring::SystemInfo(info) => {
                self.server_fs_game = Some(info.get("fs_game").unwrap_or_default().to_owned());
                self.server_etgold_native = info
                    .get("etgold_profile")
                    .is_some_and(|p| p.trim().eq_ignore_ascii_case("native"));
                self.refresh_game_profile();
                if let Some(fps) = info
                    .get("sv_fps")
                    .and_then(|v| v.parse::<i32>().ok())
                    .filter(|&f| f > 0)
                {
                    self.match_info.sv_fps = fps;
                }
                if let Some(pure) = info.get("sv_pure").and_then(|v| v.parse::<i32>().ok()) {
                    self.match_info.sv_pure = pure != 0;
                }
            }
            DecodedConfigstring::MapMessage(msg) => {
                self.match_info.map_message = msg;
            }
            DecodedConfigstring::WarmupEndTime(t) => {
                self.match_info.warmup_end_time_ms = t;
            }
            DecodedConfigstring::VoteTime(start_time_ms) => {
                if start_time_ms <= 0 {
                    self.active_vote = None;
                } else {
                    let vote = self.active_vote.get_or_insert_with(|| ActiveVote {
                        start_time_ms,
                        vote_string: String::new(),
                        yes_votes: 0,
                        no_votes: 0,
                        duration_ms: VOTE_DURATION_MS,
                    });
                    vote.start_time_ms = start_time_ms;
                }
            }
            DecodedConfigstring::VoteString(text) => {
                let vote = self.active_vote.get_or_insert_with(|| ActiveVote {
                    start_time_ms: self.server_time_ms,
                    vote_string: String::new(),
                    yes_votes: 0,
                    no_votes: 0,
                    duration_ms: VOTE_DURATION_MS,
                });
                vote.vote_string = text;
            }
            DecodedConfigstring::VoteYes(yes) => {
                if let Some(vote) = &mut self.active_vote {
                    vote.yes_votes = yes;
                }
            }
            DecodedConfigstring::VoteNo(no) => {
                if let Some(vote) = &mut self.active_vote {
                    vote.no_votes = no;
                }
            }
            DecodedConfigstring::GameVersion(ver) => {
                self.match_info.game_version = ver;
            }
            DecodedConfigstring::LevelStartTime(t) => {
                self.match_info.level_start_time_ms = t;
            }
            DecodedConfigstring::Intermission(active) => {
                if active {
                    self.match_info.game_state = GameStateKind::Intermission;
                } else if self.match_info.game_state == GameStateKind::Intermission {
                    self.match_info.game_state = GameStateKind::Playing;
                }
            }
            DecodedConfigstring::MultiInfo {
                defender,
                num_objectives,
            } => {
                self.match_info.defender_team = defender;
                self.match_info.num_objectives = num_objectives;
            }
            DecodedConfigstring::MapWinner(winner) => {
                self.match_info.winner = winner;
            }
            DecodedConfigstring::WolfInfo {
                game_state,
                axis_offset_ms,
                allies_offset_ms,
            } => {
                let prev_state = self.match_info.game_state;
                self.match_info.game_state = game_state;
                let reset_kd = matches!(
                    game_state,
                    GameStateKind::Warmup | GameStateKind::WarmupCountdown | GameStateKind::Reset
                ) || (game_state == GameStateKind::Playing
                    && matches!(
                        prev_state,
                        GameStateKind::Warmup
                            | GameStateKind::WarmupCountdown
                            | GameStateKind::WaitingForPlayers
                            | GameStateKind::Reset
                    ));
                if reset_kd && prev_state != game_state {
                    for p in self.players.values_mut() {
                        p.kills = 0;
                        p.deaths = 0;
                    }
                }
                if let Some(v) = axis_offset_ms {
                    self.match_info.axis_reinforce_offset_ms = v;
                }
                if let Some(v) = allies_offset_ms {
                    self.match_info.allies_reinforce_offset_ms = v;
                }
            }
            DecodedConfigstring::MainAxisObjective(idx) => {
                self.match_info.main_axis_objective = idx;
            }
            DecodedConfigstring::MainAlliesObjective(idx) => {
                self.match_info.main_allies_objective = idx;
            }
            DecodedConfigstring::Model { index, path } => {
                self.set_model_path(index, (!path.is_empty()).then_some(path));
            }
            DecodedConfigstring::Sound { index, path } => {
                self.set_sound_path(index, (!path.is_empty()).then_some(path));
            }
            DecodedConfigstring::Player { client_num, info } => {
                let prev_team = self.players.get(&client_num).map(|p| p.team);
                let new_team = info.as_ref().map(|p| p.team);
                if let Some(mut p) = info {
                    if let Some(prev) = self.players.get(&client_num) {
                        p.score = prev.score;
                        p.ping = prev.ping;
                        p.kills = prev.kills;
                        p.deaths = prev.deaths;
                        p.fireteam_id = prev.fireteam_id;
                    }
                    self.players.insert(client_num, p);
                } else {
                    self.players.remove(&client_num);
                }
                // Fireteam names / teams follow the leader's team (`CG_ParseFireteams`).
                if update_fireteams
                    && prev_team != new_team
                    && !self.fireteam_configstrings.is_empty()
                {
                    self.parse_fireteams();
                }
            }
            DecodedConfigstring::SpawnTarget { index, spawn } => {
                if let Some(s) = spawn {
                    self.spawn_points.insert(index, s);
                } else {
                    self.spawn_points.remove(&index);
                }
            }
            DecodedConfigstring::OidTrigger { index, name } => {
                if name.is_empty() {
                    self.objectives.remove(&index);
                } else {
                    let entry = self
                        .objectives
                        .entry(index)
                        .or_insert_with(|| ObjectiveMarker {
                            index,
                            name: String::new(),
                            owner: Team::Free,
                            origin: Vec3::ZERO,
                            state: ObjectiveState::Active,
                            constructible_stage: 0,
                        });
                    entry.name = name;
                }
            }
            DecodedConfigstring::OidData {
                index,
                owner,
                origin,
                state,
                stage,
            } => {
                let entry = self
                    .objectives
                    .entry(index)
                    .or_insert_with(|| ObjectiveMarker {
                        index,
                        name: format!("Objective {}", index + 1),
                        owner,
                        origin,
                        state,
                        constructible_stage: stage,
                    });
                entry.owner = owner;
                entry.origin = origin;
                entry.state = state;
                entry.constructible_stage = stage;
            }
            DecodedConfigstring::Fireteam { id, .. } => {
                if value.is_empty() {
                    self.fireteam_configstrings.remove(&id);
                } else {
                    self.fireteam_configstrings.insert(id, value.to_owned());
                }
                if update_fireteams {
                    self.parse_fireteams();
                }
            }
            DecodedConfigstring::Shader { index, name } => {
                if name.is_empty() {
                    self.shaders.remove(&index);
                } else {
                    self.shaders.insert(index, name);
                }
            }
            DecodedConfigstring::ShaderState(raw) => self.shader_state = raw,
            DecodedConfigstring::TeamRestrictions(r) => self.team_restrictions = r,
            DecodedConfigstring::UpgradeRange(table) => self.skill_levels = Some(table),
            DecodedConfigstring::ConfigName(name) => self.config_name = name,
            DecodedConfigstring::VersionInfo(v) => self.version_info = v,
            DecodedConfigstring::ChargeTimes(times) => self.team_charge_times = Some(times),
            DecodedConfigstring::TagConnect {
                entity_num,
                tag_parent,
                tag_name,
            } => {
                self.tag_parents.insert(entity_num, tag_parent);
                self.tag_names.insert(entity_num, tag_name);
            }
            DecodedConfigstring::ScreenFade(fade) => self.screen_fade = fade,
            DecodedConfigstring::TargetEffect(shader) => self.target_effect = shader,
            DecodedConfigstring::Dlight { slot, style } => {
                match style {
                    Some(style) => self.dlight_styles.insert(slot, style),
                    None => self.dlight_styles.remove(&slot),
                };
                self.dlight_revision = self.dlight_revision.wrapping_add(1);
            }
            DecodedConfigstring::Other { index, .. } => {
                if index == crate::objectives::CS_REINFSEEDS {
                    self.match_info.apply_reinforcement_seeds(value);
                }
            }
        }
    }

    /// `CG_ParseFireteams`: rebuild [`Self::fireteams`] and every player's `fireteam_id` from
    /// the raw `CS_FIRETEAMS` strings, resolving each fireteam's team from its leader.
    pub fn parse_fireteams(&mut self) {
        for p in self.players.values_mut() {
            p.fireteam_id = None;
        }
        self.fireteams.clear();
        for (&slot, raw) in &self.fireteam_configstrings {
            let players = &self.players;
            let team_of = |c: i32| players.get(&c).map(|p| p.team);
            if let Some(ft) = FireteamInfo::parse_configstring_for(slot, raw, team_of) {
                self.fireteams.insert(slot, ft);
            }
        }
        for ft in self.fireteams.values() {
            for member in &ft.members {
                if let Some(player) = self.players.get_mut(member) {
                    player.fireteam_id = Some(ft.id);
                }
            }
        }
    }
}
