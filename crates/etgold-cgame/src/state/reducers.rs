//! Configstring, gamestate, and server-command reducers for [`CGameState`].

use std::collections::BTreeMap;

use etgold_cvar::CmdArgs;
use etgold_net::Gamestate;
use glam::Vec3;

use super::{CGameState, HQ_MESSAGES, MAX_KILL_FEED_ENTRIES, PendingComplaint, clean_chat};
use crate::classes::Team;
use crate::engine_api::{
    CGameChatMessage, CGameHudAlert, CGameKillFeedEntry, CGameOutput, CGamePrompt,
    CGameShaderRemap, CGameVoiceChat, CGameXpGain, HudAlertChannel, PopupIcon, VoiceChatMode,
};
use crate::events::game_sound;
use crate::locations::LOC_TCHAT;
use crate::objectives::{
    ActiveVote, CS_CHARACTERS, CS_SHADERSTATE, CS_SKINS, CS_STRINGS, ConfigstringDecoder,
    DecodedConfigstring, FireteamInfo, GT_WOLF_LMS, GameStateKind, MAX_CHARACTERS, MAX_CLIENTS,
    MAX_CS_SKINS, MAX_CSSTRINGS, ObjectiveMarker, ObjectiveState, PlayerInfo, ScoreEntry,
    VOTE_DURATION_MS, c_atof, c_atoi, chat_localized, parse_map_entities, parse_shader_state,
    parse_team_chat, parse_team_info, parse_voice_chat, strip_localization_markers,
};
use crate::profile::GameProfile;

impl CGameState {
    /// Create an empty [`CGameState`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Reset all level-scoped state (players, objectives, models, sounds, votes).
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    /// Look up a `CS_MODELS` path by model index in O(1).
    #[must_use]
    pub fn model_path(&self, index: usize) -> Option<&str> {
        self.models.get(index).and_then(Option::as_deref)
    }

    /// Store or clear a `CS_MODELS` entry.
    pub fn set_model_path(&mut self, index: usize, path: Option<String>) {
        set_dense_slot(&mut self.models, index, path);
    }

    /// Store or clear a `CS_SOUNDS` entry.
    pub fn set_sound_path(&mut self, index: usize, path: Option<String>) {
        set_dense_slot(&mut self.sounds, index, path);
    }

    /// `CG_GetGameSound(index)` for this server's dialect ([`game_sound`]): ET:Legacy sound
    /// indices count the `GAMESOUND_MAX` cached sounds first.
    #[must_use]
    pub fn game_sound(&self, index: i32) -> Option<&str> {
        game_sound(&self.sounds, self.game_profile.is_legacy(), index)
    }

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
    /// ([`GameProfile::detect`]) once either is known.
    fn refresh_game_profile(&mut self) {
        if self.server_gamename.is_some() || self.server_fs_game.is_some() {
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
            }
            DecodedConfigstring::SystemInfo(info) => {
                self.server_fs_game = Some(info.get("fs_game").unwrap_or_default().to_owned());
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
                self.match_info.game_state = game_state;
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

    /// Process a reliable `svc_serverCommand` string (`cs`, `scores`, `sc0`/`sc1`, `cp`, `cpm`,
    /// `print`, `bp`, `chat`, `tchat`, `gamechat`, `vchat` family, `tinfo`, `entnfo`,
    /// `remapShader`, `xpgain`, `complaint`, `reqforcespawn`, spawn point commands, `authMsg`),
    /// tokenized with `Cmd_TokenizeString` semantics.
    pub fn apply_server_command(&mut self, command: &str, out: &mut CGameOutput) {
        self.apply_server_args(&CmdArgs::tokenize(command), out);
    }

    /// Process an already tokenized reliable server command (`CG_ServerCommand`).
    pub fn apply_server_args(&mut self, args: &CmdArgs, out: &mut CGameOutput) {
        match args.argv(0) {
            "cs" => {
                // `CL_ConfigstringModified` stores `Cmd_ArgsFrom(2)`.
                if let Ok(idx) = args.argv(1).parse::<u16>() {
                    self.apply_configstring(idx, &args.args_from(2));
                    if idx == CS_SHADERSTATE {
                        out.shader_remaps.extend(self.refresh_shader_state());
                    }
                }
            }
            head @ ("sc0" | "sc1") => self.parse_scores(args, head == "sc0"),
            "tinfo" => self.parse_team_info(args),
            "entnfo" => {
                self.map_entities = parse_map_entities(args.tokens(), self.command_map_layers);
            }
            head @ ("vchat" | "vtchat" | "vbchat") => {
                let mode = match head {
                    "vtchat" => VoiceChatMode::Team,
                    "vbchat" => VoiceChatMode::Fireteam,
                    _ => VoiceChatMode::All,
                };
                // Vanilla picks the variant client-side (`rand()`): derive one from the clock.
                let random = (self.server_time_ms.unsigned_abs() % 997) as f32 / 997.0;
                let mut chat = parse_voice_chat(args, mode, self.game_profile.is_legacy(), random);
                chat.custom_message = clean_chat(&chat.custom_message);
                out.voice_chat.push(chat);
            }
            "vschat" => {
                let client_num = c_atoi(args.argv(1));
                let Some(&(script, chat)) = usize::try_from(c_atoi(args.argv(2)))
                    .ok()
                    .and_then(|i| HQ_MESSAGES.get(i))
                else {
                    return;
                };
                let team = self.players.get(&client_num).map(|p| p.team);
                let prefix = if team == Some(Team::Axis) {
                    "axis"
                } else {
                    "allies"
                };
                out.voice_chat.push(CGameVoiceChat {
                    mode: VoiceChatMode::Hq,
                    client_num,
                    voice_id: format!("{prefix}{script}"),
                    voice_only: false,
                    origin: None,
                    random: 0.0,
                    vsay_num: -1,
                    custom_message: chat.to_owned(),
                });
                push_chat(out, Some(client_num), chat.to_owned(), false, None, None);
            }
            "gamechat" => {
                // `gamechat "<text>" 1`: attributed to the local client.
                let text = clean_chat(args.argv(1));
                push_chat(out, Some(self.local_client_num), text, false, None, None);
            }
            "remapShader" => {
                if args.argc() == 4 {
                    let remap = CGameShaderRemap {
                        old_shader: args.argv(1).to_owned(),
                        new_shader: args.argv(2).to_owned(),
                        time_offset: c_atof(args.argv(3)),
                    };
                    self.shader_remaps
                        .insert(remap.old_shader.to_ascii_lowercase(), remap.clone());
                    out.shader_remaps.push(remap);
                }
            }
            "bp" => {
                let text = args.argv(1).to_owned();
                self.banner_print = Some(text.clone());
                out.alerts.push(CGameHudAlert {
                    channel: HudAlertChannel::Banner,
                    message: text,
                    team: None,
                    duration_ms: 10_000,
                    icon: None,
                });
            }
            "xpgain" => out.xp_gains.push(CGameXpGain {
                skill: c_atoi(args.argv(1)),
                points: c_atof(args.argv(2)),
                reason: args.argv(3).to_owned(),
            }),
            "complaint" => {
                if self.match_info.game_state != GameStateKind::Playing {
                    return;
                }
                let client_num = c_atoi(args.argv(1));
                let expires_at_ms =
                    self.server_time_ms + if client_num < 0 { 10_000 } else { 20_000 };
                self.complaint = Some(PendingComplaint {
                    client_num,
                    expires_at_ms,
                });
                let message = match client_num {
                    n if n >= 0 => {
                        out.prompts.push(CGamePrompt::Complaint {
                            client_num: n,
                            expires_at_ms,
                        });
                        return;
                    }
                    -1 => "Your complaint has been filed",
                    -2 => "Complaint dismissed",
                    -3 => "Server Host cannot be complained against",
                    // `CG_DrawTeamInfo` compares the negative code with the last attacker, so
                    // ET:Legacy always shows "team-bled" here.
                    -4 => "You were team-bled by the Server Host",
                    -5 => "You were team-bled by a bot.",
                    _ => "",
                };
                out.prompts.push(CGamePrompt::ComplaintStatus {
                    code: client_num,
                    message: message.to_owned(),
                });
            }
            "reqforcespawn" => {
                if self.instant_tapout || self.match_info.game_state != GameStateKind::Playing {
                    out.client_commands.push("forcetapout".to_owned());
                } else {
                    out.prompts.push(CGamePrompt::TapOut {
                        last_man_standing: self.match_info.gametype == GT_WOLF_LMS,
                    });
                }
            }
            "spawnserver" => self.server_respawning = true,
            "getspawnpt" => {
                self.limbo.selected_spawn_point = c_atoi(args.argv(1)).clamp(0, 255) as u8;
                self.resolved_spawn_point = c_atoi(args.argv(3));
            }
            "setspawnpt" => {
                self.limbo.selected_spawn_point =
                    c_atoi(args.argv(1)).saturating_add(1).clamp(0, 255) as u8;
            }
            "authMsg" => {
                let text = args.argv(1).to_owned();
                self.last_center_print = Some(text.clone());
                out.alerts.push(CGameHudAlert {
                    channel: HudAlertChannel::CenterPrint,
                    message: text,
                    team: None,
                    duration_ms: 20_000,
                    icon: None,
                });
            }
            "scores" => {
                // W:ET format: `scores <num_players> <team1_score> <team2_score> (<client> <score> <ping> ...)`
                let toks = &args.tokens()[1..];
                if let Some(count) = toks.first().and_then(|s| s.parse::<usize>().ok()) {
                    let mut i = 3usize;
                    for _ in 0..count {
                        if i + 2 >= toks.len() {
                            break;
                        }
                        if let (Ok(cid), Ok(score), Ok(ping)) = (
                            toks[i].parse::<i32>(),
                            toks[i + 1].parse::<i32>(),
                            toks[i + 2].parse::<i32>(),
                        ) && let Some(p) = self.players.get_mut(&cid)
                        {
                            p.score = score;
                            p.ping = ping;
                        }
                        // Standard W:ET `scores` sends 13 tokens per player; fallback to stride 3
                        // for compact synthetic test commands when remaining length is small.
                        if i + 13 <= toks.len() && count * 13 + 3 <= toks.len() {
                            i += 13;
                        } else {
                            i += 3;
                        }
                    }
                }
            }
            "cp" => {
                // `cp <text> [priority] [prefix]`: with 4 args the prefix is prepended.
                let msg = if args.argc() == 4 {
                    format!(
                        "{}{}",
                        args.argv(3),
                        strip_localization_markers(args.argv(1))
                    )
                } else {
                    strip_localization_markers(args.argv(1))
                };
                self.last_center_print = Some(msg.clone());
                out.alerts.push(CGameHudAlert {
                    channel: HudAlertChannel::CenterPrint,
                    message: msg,
                    team: None,
                    duration_ms: 3000,
                    icon: None,
                });
            }
            "cpm" => {
                // `cpm "text" [iconType]` (`popupMessageType_t`, default `PM_MESSAGE`).
                out.alerts.push(CGameHudAlert {
                    channel: HudAlertChannel::Popup,
                    message: strip_localization_markers(args.argv(1)),
                    team: None,
                    duration_ms: 4000,
                    icon: Some(PopupIcon::for_cpm(args.argv(1), args.argv(2))),
                });
            }
            "print" => {
                out.alerts.push(CGameHudAlert {
                    channel: HudAlertChannel::Chat,
                    message: strip_localization_markers(args.argv(1)),
                    team: None,
                    duration_ms: 5000,
                    icon: None,
                });
            }
            "chat" => {
                // `chat <text> [clientNum]`.
                let client_num = (args.argc() >= 3)
                    .then(|| c_atoi(args.argv(2)))
                    .filter(|&n| n >= 0);
                let mut text = clean_chat(args.argv(1));
                if chat_localized(args) {
                    text = strip_localization_markers(&text);
                }
                push_chat(out, client_num, text, false, None, None);
            }
            "tchat" => {
                // `parse_team_chat`: 2.84+ `text client x y z`, 2.83 `text client localize x y
                // z`, vanilla `text client localize` (location already in the text). The
                // location is built from the origin unless the text (after its 2-char colour)
                // starts with `[nol]`.
                let tchat = parse_team_chat(args);
                let client_num = tchat.client_num;
                let mut text = clean_chat(args.argv(1));
                if tchat.localize {
                    text = strip_localization_markers(&text);
                }
                let no_location = text.get(2..).is_some_and(|t| t.starts_with("[nol]"));
                let local = self.local_client_num;
                let local_origin = self
                    .team_info
                    .get(&local)
                    .map_or(Vec3::ZERO, |t| t.location);
                let location = tchat.origin.filter(|_| !no_location).map(|origin| {
                    self.map_locations.build_location_string(
                        client_num,
                        origin,
                        LOC_TCHAT,
                        (local, local_origin),
                    )
                });
                let client_num = Some(client_num).filter(|&n| n >= 0);
                push_chat(out, client_num, text, true, tchat.origin, location);
            }
            _ => {}
        }
    }

    /// `sc0 <axis> <allies> <n> (7 values)*` resets the scoreboard; `sc1 <n> (7 values)*`
    /// appends (`CG_ParseScore`).
    fn parse_scores(&mut self, args: &CmdArgs, first: bool) {
        let offset = if first {
            self.scores.clear();
            self.team_scores = [c_atoi(args.argv(1)), c_atoi(args.argv(2))];
            4
        } else {
            2
        };
        let count = c_atoi(args.argv(offset - 1)).clamp(0, i32::from(MAX_CLIENTS)) as usize;
        for j in 0..count {
            let v = |k: usize| c_atoi(args.argv(offset + k + j * 7));
            let mut client_num = v(0);
            if !(0..i32::from(MAX_CLIENTS)).contains(&client_num) {
                client_num = 0;
            }
            let entry = ScoreEntry {
                client_num,
                score: v(1),
                ping: v(2),
                time_min: v(3),
                powerups: v(4),
                score_flags: v(5),
                respawns_left: v(6),
            };
            if let Some(p) = self.players.get_mut(&client_num) {
                p.score = entry.score;
                p.ping = entry.ping;
            }
            self.scores.push(entry);
        }
    }

    /// `tinfo` (`CG_ParseTeamInfo`, [`parse_team_info`]): 7 fields per player on ET:Legacy, 5
    /// (no z / ping) on vanilla `etmain`.
    fn parse_team_info(&mut self, args: &CmdArgs) {
        let legacy = self.game_profile.is_legacy();
        for entry in parse_team_info(args, legacy) {
            if legacy && let Some(p) = self.players.get_mut(&entry.client_num) {
                p.ping = entry.ping;
            }
            self.team_info.insert(entry.client_num, entry);
        }
    }

    /// Borrow the local player's [`PlayerInfo`], if present in `CS_PLAYERS`.
    #[must_use]
    pub fn local_player(&self) -> Option<&PlayerInfo> {
        self.players.get(&self.local_client_num)
    }

    /// Build a scoreboard view sorted by team (`Axis`, `Allies`, `Spectator`) and descending score.
    #[must_use]
    pub fn scoreboard_sorted(&self) -> Vec<&PlayerInfo> {
        let mut list: Vec<&PlayerInfo> = self.players.values().collect();
        list.sort_by(|a, b| {
            a.team
                .cmp(&b.team)
                .then_with(|| b.score.cmp(&a.score))
                .then_with(|| a.client_num.cmp(&b.client_num))
        });
        list
    }

    /// Build a map of `client_num -> clean_name` for obituary / event dispatch.
    #[must_use]
    pub fn player_name_map(&self) -> BTreeMap<i32, String> {
        self.players
            .iter()
            .map(|(&cid, p)| (cid, p.clean_name.clone()))
            .collect()
    }

    /// Push new killfeed entries into the bounded rolling HUD history.
    pub fn record_kill_feed(&mut self, entries: &[CGameKillFeedEntry]) {
        for entry in entries {
            if self.kill_feed.len() >= MAX_KILL_FEED_ENTRIES {
                self.kill_feed.pop_front();
            }
            self.kill_feed.push_back(entry.clone());
        }
    }
}

/// Store or clear `table[index]`, growing the dense table only on insertion.
pub(super) fn set_dense_slot<T>(table: &mut Vec<Option<T>>, index: usize, value: Option<T>) {
    match value {
        Some(v) => {
            if index >= table.len() {
                table.resize_with(index + 1, || None);
            }
            table[index] = Some(v);
        }
        None => {
            if let Some(slot) = table.get_mut(index) {
                *slot = None;
            }
        }
    }
}

/// Queue a chat line as both a HUD chat alert and a [`CGameChatMessage`] (`CG_AddToTeamChat`).
pub(super) fn push_chat(
    out: &mut CGameOutput,
    client_num: Option<i32>,
    text: String,
    team_only: bool,
    origin: Option<Vec3>,
    location: Option<String>,
) {
    out.alerts.push(CGameHudAlert {
        channel: HudAlertChannel::Chat,
        message: text.clone(),
        team: None,
        duration_ms: 5000,
        icon: None,
    });
    out.chat.push(CGameChatMessage {
        client_num,
        text,
        team_only,
        origin,
        location,
    });
}
