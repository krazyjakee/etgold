//! Server command handling (`CG_ServerCommand` in `cg_servercmds.c`) and chat helpers.

use etgold_cvar::{CmdArgs, atof, atoi};
use glam::Vec3;

use super::{CGameState, PendingComplaint, PortalCameraState};
use crate::classes::Team;
use crate::engine_api::{
    CGameChatMessage, CGameHudAlert, CGameOutput, CGamePrompt, CGameShaderRemap, CGameVoiceChat,
    CGameXpGain, HudAlertChannel, PopupIcon, VoiceChatMode,
};
use crate::locations::LOC_TCHAT;
use crate::objectives::{
    CS_SHADERSTATE, GT_WOLF_LMS, GameStateKind, MAX_CLIENTS_NATIVE, ScoreEntry, TeamInfoEntry,
    chat_localized, parse_jaymod_map_entities, parse_map_entities, parse_team_chat,
    parse_team_info, parse_voice_chat, strip_localization_markers,
};
use crate::profile::GameProfile;

/// HQ system messages for `vschat <client> <msg>` (`HQMessages` in `bg_misc.c`):
/// `(voice script suffix, chat string)`; the script is prefixed with `axis` / `allies`.
pub const HQ_MESSAGES: [(&str, &str); 11] = [
    ("_hq_need_medic", "^7(HQ): ^3We need a Medic!"),
    ("_hq_need_engineer", "^7(HQ): ^3We need an Engineer!"),
    ("_hq_need_fieldops", "^7(HQ): ^3We need an Field Ops!"),
    ("_hq_need_covertops", "^7(HQ): ^3We need an Covert Ops!"),
    ("_hq_men_down", "^7(HQ): ^3We've lost most of our men!"),
    ("_hq_objective_captured", "^7(HQ): ^3Objective captured!"),
    ("_hq_objective_lost", "^7(HQ): ^3Objective lost!"),
    ("_hq_objective_destroyed", "^7(HQ): ^3Objective destroyed!"),
    ("_hq_const_completed", "^7(HQ): ^3Construction complete!"),
    ("_hq_const_failed", "^7(HQ): ^3Construction failed!"),
    ("_hq_const_destroyed", "^7(HQ): ^3Construction destroyed!"),
];

/// `Q_UnescapeUnicode`: replace `\u{N}` (decimal code point) escapes with the character,
/// dropping non-printable (`< 32`) or invalid code points.
#[must_use]
pub fn unescape_unicode(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(pos) = rest.find("\\u{") {
        out.push_str(&rest[..pos]);
        let after = &rest[pos + 3..];
        let Some(close) = after.find('}') else {
            // Unterminated escape: ET:Legacy drops the remainder.
            return out;
        };
        let number = &after[..close];
        if !number.is_empty()
            && let Some(c) = u32::try_from(atoi(number))
                .ok()
                .filter(|&n| n >= 32)
                .and_then(char::from_u32)
        {
            out.push(c);
        }
        rest = &after[close + 1..];
    }
    out.push_str(rest);
    out
}

fn clean_chat(text: &str) -> String {
    // `Q_UnescapeUnicodeInPlace` + `CG_RemoveChatEscapeChar`.
    unescape_unicode(text)
        .chars()
        .filter(|&c| c != '\x19')
        .collect()
}

/// `CG_DecodeQP` (ETJump `enc_chat` / `enc_tchat`): decodes `=XX` quoted-printable hex escapes,
/// passing malformed sequences through unchanged.
fn decode_qp(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'='
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (
                (bytes[i + 1] as char).to_digit(16),
                (bytes[i + 2] as char).to_digit(16),
            )
        {
            out.push(((hi << 4) | lo) as u8);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Maximum decoded byte length accepted from untrusted base64 server commands (ETPro `*`, Jaymod `xm*`).
const MAX_B64_DECODED_BYTES: usize = 4096;

/// Maximum buffered characters per Jaymod chunked text stream (`xmR`/`xpR`/`xcR`/`pmR`/`psR`).
const MAX_JAYMOD_TEXT_BUFFER: usize = 8192;

/// Panic-free bounded base64 decoder (`alt_slash = Some(b'-')` for ETPro's `-`-for-`/` alphabet).
fn decode_base64(input: &str, alt_slash: Option<u8>, max_out: usize) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity((input.len() * 3 / 4).min(max_out));
    let mut buf: u32 = 0;
    let mut bits: u32 = 0;
    for &b in input.as_bytes() {
        if b == b'=' {
            break;
        }
        if b.is_ascii_whitespace() {
            continue;
        }
        let val = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            c if alt_slash == Some(c) => 63,
            _ => return None,
        };
        buf = (buf << 6) | u32::from(val);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            if out.len() >= max_out {
                break;
            }
            out.push(((buf >> bits) & 0xff) as u8);
        }
    }
    Some(out)
}

/// Convert Jaymod `ETDevice` binary text bytes into ET-colored UTF-8 text.
///
/// Jaymod encodes colors as `0x80..=0x9f` (`^<char('0' + (b - 0x80))>`), pseudo-colors as
/// `0xa0..=0xaf`, and stack/layout manipulators (push/pop/indent/newline) at `>= 0xb0`.
fn decode_jaymod_text_bytes(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len());
    for &b in bytes {
        match b {
            0x20..=0x7e | b'\n' | b'\t' => out.push(b as char),
            0x80..=0x9f => {
                out.push('^');
                out.push((b'0' + ((b - 0x80) & 31)) as char);
            }
            // High manipulator / formatting bytes (`MANIP_COLOR_*`, `MANIP_CPUSH`/`CPOP`, indents).
            _ => {}
        }
    }
    out
}

/// Most candidates accepted in a silEnT / N!tmod map-vote list.
const MAX_MAP_VOTE_CANDIDATES: usize = 32;

/// One map-vote candidate; `index` is its position in the server's list, which is what
/// `mapvote <index>` sends back. `None` for an empty map name.
fn map_vote_candidate(index: usize, raw: &str, votes: u32) -> Option<super::MapVoteCandidate> {
    let name = raw.trim();
    (!name.is_empty()).then(|| super::MapVoteCandidate {
        index,
        map_name: name.to_owned(),
        display_name: name.to_owned(),
        votes,
    })
}

impl CGameState {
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
            "sra" => {
                self.skill_rating.parse_sra(args, false);
                self.skill_rating.sync_from_scores(&self.scores);
            }
            "sr" => {
                self.skill_rating.parse_sra(args, true);
                self.skill_rating.sync_from_scores(&self.scores);
            }
            "imsr" => self.skill_rating.parse_imsr(args),
            "tinfo" => self.parse_team_info(args),
            "entnfo" => {
                self.map_entities = parse_map_entities(args.tokens(), self.command_map_layers);
            }
            "entnfo0" => {
                self.map_entities =
                    parse_jaymod_map_entities(args.tokens(), self.command_map_layers);
            }
            "entnfo1" => {
                let extra = parse_jaymod_map_entities(args.tokens(), self.command_map_layers);
                let remaining = 256usize.saturating_sub(self.map_entities.len());
                self.map_entities.extend(extra.into_iter().take(remaining));
            }
            "portalcampos" => {
                if args.argc() >= 9 {
                    self.portal_camera = Some(PortalCameraState {
                        objective: atoi(args.argv(1)),
                        origin: Vec3::new(
                            atof(args.argv(2)),
                            atof(args.argv(3)),
                            atof(args.argv(4)),
                        ),
                        angles: Vec3::new(
                            atof(args.argv(5)),
                            atof(args.argv(6)),
                            atof(args.argv(7)),
                        ),
                        portal_ent: atoi(args.argv(8)),
                    });
                }
            }
            "rws" => {
                self.weapon_stats_shots = atoi(args.argv(1));
                self.weapon_stats_hits = atoi(args.argv(2));
            }
            "pr" => {
                self.prestige = args
                    .tokens()
                    .iter()
                    .skip(1)
                    .take(usize::from(MAX_CLIENTS_NATIVE))
                    .map(|s| atoi(s))
                    .collect();
            }
            "impr" => {
                self.intermission_prestige.clear();
                for (slot, tok) in args
                    .tokens()
                    .iter()
                    .skip(1)
                    .take(usize::from(MAX_CLIENTS_NATIVE))
                    .enumerate()
                {
                    let val = atoi(tok);
                    if val != 0 {
                        self.intermission_prestige.insert(slot as i32, val);
                    }
                }
            }
            "sdbg" => {
                // Server stats debug stream (`CG_StatsDebugAddText` in ET:Legacy, ETPro, Jaymod).
            }
            head @ ("xmr" | "xmR" | "xpr" | "xpR" | "xcr" | "xcR" | "pmr" | "pmR" | "psr"
            | "psR") => {
                self.handle_jaymod_text_cmd(head, args.argv(1), out);
            }
            "ksmsg" => {
                // Jaymod killing spree announcement: `ksmsg "<message>" <level> "<sound>"`.
                let msg = strip_localization_markers(args.argv(1));
                if !msg.is_empty() {
                    out.alerts.push(CGameHudAlert {
                        channel: HudAlertChannel::Popup,
                        message: msg,
                        team: None,
                        duration_ms: 4000,
                        icon: Some(PopupIcon::Message),
                    });
                }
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
                let client_num = atoi(args.argv(1));
                let Some(&(script, chat)) = usize::try_from(atoi(args.argv(2)))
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
                        time_offset: atof(args.argv(3)),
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
                skill: atoi(args.argv(1)),
                points: atof(args.argv(2)),
                reason: args.argv(3).to_owned(),
            }),
            "complaint" => {
                if self.match_info.game_state != GameStateKind::Playing {
                    return;
                }
                let client_num = atoi(args.argv(1));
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
                self.limbo.selected_spawn_point = atoi(args.argv(1)).clamp(0, 255) as u8;
                self.resolved_spawn_point = atoi(args.argv(3));
            }
            "setspawnpt" => {
                self.limbo.selected_spawn_point =
                    atoi(args.argv(1)).saturating_add(1).clamp(0, 255) as u8;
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
            "cp" | "cpnl" | "announce" => {
                // `cp <text> [priority] [prefix]` (also ETJump `cpnl` and No Quarter `announce`):
                // with 4 args the prefix is prepended.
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
            "cpm" | "cpm_map" => {
                // `cpm "text" [iconType]` (`popupMessageType_t`, default `PM_MESSAGE`);
                // No Quarter also sends map events via `cpm_map`.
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
            head @ ("chat" | "enc_chat") => {
                // `chat <text> [clientNum]` (ETJump `enc_chat` quoted-printable encodes `<text>`).
                let client_num = (args.argc() >= 3)
                    .then(|| atoi(args.argv(2)))
                    .filter(|&n| n >= 0);
                let raw = if head == "enc_chat" {
                    decode_qp(args.argv(1))
                } else {
                    args.argv(1).to_owned()
                };
                let mut text = clean_chat(&raw);
                if chat_localized(args) {
                    text = strip_localization_markers(&text);
                }
                push_chat(out, client_num, text, false, None, None);
            }
            head @ ("tchat" | "enc_tchat") => {
                // `parse_team_chat`: 2.84+ `text client x y z`, 2.83 `text client localize x y
                // z`, vanilla `text client localize` (location already in the text). The
                // location is built from the origin unless the text (after its 2-char colour)
                // starts with `[nol]`. ETJump `enc_tchat` quoted-printable encodes `argv(1)`.
                let tchat = parse_team_chat(args);
                let client_num = tchat.client_num;
                let raw = if head == "enc_tchat" {
                    decode_qp(args.argv(1))
                } else {
                    args.argv(1).to_owned()
                };
                let mut text = clean_chat(&raw);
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
            // Map voting is a silEnT / N!tmod feature: other servers' `mapvote` text is ignored
            // so they cannot pop a vote window (ETGold's own vote uses `immaplist`).
            "mapvote" | "mv" if !self.game_profile.capabilities().supports_map_voting => {}
            "mapvote" => {
                // Intermission map vote list: `mapvote <map0> <map1> ...`.
                self.parse_mod_map_vote_names(args);
            }
            "mv" => {
                // Intermission map vote list with tallies: `mv <count> <map0> <votes0> ...`.
                self.parse_mod_map_vote_pairs(args);
            }
            "mvt" | "mapvotetally" if self.game_profile.capabilities().supports_map_voting => {
                // silEnT / N!tmod live vote tally update: `mvt <votes0> <votes1> ...`.
                for (idx, tok) in args.tokens().iter().skip(1).enumerate() {
                    if let Some(cand) = self.map_vote.candidates.get_mut(idx)
                        && let Ok(v) = tok.parse::<u32>()
                    {
                        cand.votes = v;
                    }
                }
            }
            "pm" | "priv" => {
                // silEnT / N!tmod private message: `pm "<text>"`
                let text = clean_chat(args.argv(1));
                if !text.is_empty() {
                    push_chat(out, None, format!("^5[PM] ^7{text}"), false, None, None);
                }
            }
            "c" if self.game_profile == GameProfile::Etpro => {
                // ETPro public chat: `c <clientNum> "<text>"`.
                let client_num = Some(atoi(args.argv(1))).filter(|&n| n >= 0);
                let text = clean_chat(args.argv(2));
                push_chat(out, client_num, text, false, None, None);
            }
            "tc" if self.game_profile == GameProfile::Etpro => {
                // ETPro team chat: `tc <clientNum> "<text>" [<x> <y> <z>]`.
                let client_num = atoi(args.argv(1));
                let text = clean_chat(args.argv(2));
                let origin = (args.argc() >= 6).then(|| {
                    Vec3::new(
                        atoi(args.argv(3)) as f32,
                        atoi(args.argv(4)) as f32,
                        atoi(args.argv(5)) as f32,
                    )
                });
                let local = self.local_client_num;
                let local_origin = self
                    .team_info
                    .get(&local)
                    .map_or(Vec3::ZERO, |t| t.location);
                let location = origin.map(|orig| {
                    self.map_locations.build_location_string(
                        client_num,
                        orig,
                        LOC_TCHAT,
                        (local, local_origin),
                    )
                });
                push_chat(
                    out,
                    Some(client_num).filter(|&n| n >= 0),
                    text,
                    true,
                    origin,
                    location,
                );
            }
            "b" if self.game_profile == GameProfile::Etpro => {
                // ETPro banner / message: `b <location> "<text>"`
                // (`8` = chat, `32` = centerprint, `128` = popup, default/`4` = banner).
                let loc = atoi(args.argv(1));
                let msg = strip_localization_markers(args.argv(2));
                let (channel, duration_ms, icon) = match loc {
                    8 => (HudAlertChannel::Chat, 5000, None),
                    32 => {
                        self.last_center_print = Some(msg.clone());
                        (HudAlertChannel::CenterPrint, 3000, None)
                    }
                    128 => (HudAlertChannel::Popup, 4000, Some(PopupIcon::Message)),
                    _ => {
                        self.banner_print = Some(msg.clone());
                        (HudAlertChannel::Banner, 10_000, None)
                    }
                };
                out.alerts.push(CGameHudAlert {
                    channel,
                    message: msg,
                    team: None,
                    duration_ms,
                    icon,
                });
            }
            "csum" if self.game_profile == GameProfile::Etpro => {
                // ETPro checksum challenge; handled cleanly without triggering unhandled warnings.
            }
            head if self.game_profile == GameProfile::Etpro && head.starts_with('*') => {
                self.handle_etpro_compressed_cmd(&head[1..]);
            }
            head => {
                if self.ignored_server_commands.len() < super::MAX_IGNORED_SERVER_COMMANDS {
                    self.ignored_server_commands.push(head.to_owned());
                }
            }
        }
    }

    /// `mapvote <map0> <map1> ...`: silEnT / N!tmod intermission map-vote candidates. An empty
    /// list closes the vote.
    fn parse_mod_map_vote_names(&mut self, args: &CmdArgs) {
        let toks = args.tokens().get(1..).unwrap_or_default();
        let candidates = toks
            .iter()
            .take(MAX_MAP_VOTE_CANDIDATES)
            .enumerate()
            .filter_map(|(index, raw)| map_vote_candidate(index, raw, 0))
            .collect();
        self.set_map_vote_candidates(candidates);
    }

    /// `mv <count> (<map> <votes>){count}`: candidates with their current tallies. A count of
    /// `0` closes the vote; a malformed list is ignored rather than shown with wrong indices.
    fn parse_mod_map_vote_pairs(&mut self, args: &CmdArgs) {
        let toks = args.tokens().get(1..).unwrap_or_default();
        let Some(count) = toks.first().and_then(|c| c.trim().parse::<usize>().ok()) else {
            return;
        };
        let pairs = toks.get(1..).unwrap_or_default();
        if count > MAX_MAP_VOTE_CANDIDATES || pairs.len() < count * 2 {
            return;
        }
        let mut candidates = Vec::with_capacity(count);
        let (pairs, _) = pairs.as_chunks::<2>();
        for (index, [map, votes]) in pairs.iter().take(count).enumerate() {
            let Ok(votes) = votes.trim().parse::<u32>() else {
                return;
            };
            let Some(cand) = map_vote_candidate(index, map, votes) else {
                return;
            };
            candidates.push(cand);
        }
        self.set_map_vote_candidates(candidates);
    }

    fn set_map_vote_candidates(&mut self, candidates: Vec<super::MapVoteCandidate>) {
        self.map_vote.active = !candidates.is_empty();
        self.map_vote.candidates = candidates;
        self.map_vote.local_vote = None;
    }

    /// `sc0 <axis> <allies> <n> (7 values)*` resets the scoreboard; `sc1 <n> (7 values)*`
    /// appends (`CG_ParseScore`).
    fn parse_scores(&mut self, args: &CmdArgs, first: bool) {
        let offset = if first {
            self.scores.clear();
            self.team_scores = [atoi(args.argv(1)), atoi(args.argv(2))];
            4
        } else {
            2
        };
        let count = atoi(args.argv(offset - 1)).clamp(0, i32::from(MAX_CLIENTS_NATIVE)) as usize;
        for j in 0..count {
            if self.scores.len() >= usize::from(MAX_CLIENTS_NATIVE) {
                break;
            }
            let v = |k: usize| atoi(args.argv(offset + k + j * 7));
            let mut client_num = v(0);
            if !(0..i32::from(MAX_CLIENTS_NATIVE)).contains(&client_num) {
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
        self.skill_rating.sync_from_scores(&self.scores);
    }

    /// Decode Jaymod's chunked base64 text commands (`xmr`/`xmR`, `xpr`/`xpR`, `xcr`/`xcR`,
    /// `pmr`/`pmR`, `psr`/`psR`). Uppercase `R` accumulates into the channel buffer; lowercase `r`
    /// flushes, decodes, and emits to the corresponding HUD/chat channel.
    fn handle_jaymod_text_cmd(&mut self, head: &str, chunk: &str, out: &mut CGameOutput) {
        let slot = match head.as_bytes().get(..2) {
            Some(b"xm") => 0,
            Some(b"xp") => 1,
            Some(b"xc") => 2,
            Some(b"pm") => 3,
            Some(b"ps") => 4,
            _ => return,
        };
        let buf = &mut self.jaymod_text_buffers[slot];
        if buf.len().saturating_add(chunk.len()) <= MAX_JAYMOD_TEXT_BUFFER {
            buf.push_str(chunk);
        }
        if head.ends_with('R') {
            return;
        }
        let encoded = std::mem::take(buf);
        let Some(bytes) = decode_base64(&encoded, None, MAX_B64_DECODED_BYTES) else {
            return;
        };
        let text = decode_jaymod_text_bytes(&bytes);
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return;
        }
        if slot == 0 {
            out.alerts.push(CGameHudAlert {
                channel: HudAlertChannel::Popup,
                message: trimmed.to_owned(),
                team: None,
                duration_ms: 4000,
                icon: Some(PopupIcon::Message),
            });
        } else {
            push_chat(out, None, trimmed.to_owned(), false, None, None);
        }
    }

    /// Decode ETPro's compact `*<base64>` binary server command (`-` substituted for `/`).
    fn handle_etpro_compressed_cmd(&mut self, payload: &str) {
        let Some(bytes) = decode_base64(payload, Some(b'-'), MAX_B64_DECODED_BYTES) else {
            return;
        };
        let Some(&opcode) = bytes.first() else {
            return;
        };
        // Opcode 5: compact single-client `tinfo` delta `[5, client_num, flags, health?]`.
        if opcode == 5 && bytes.len() >= 3 {
            let client_num = i32::from(bytes[1]);
            if (0..64).contains(&client_num) {
                let health = bytes.get(3).map_or(0, |&h| i32::from(h));
                let entry = self
                    .team_info
                    .entry(client_num)
                    .or_insert_with(|| TeamInfoEntry {
                        client_num,
                        ..TeamInfoEntry::default()
                    });
                entry.health = health;
            }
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
}

/// Queue a chat line as both a HUD chat alert and a [`CGameChatMessage`] (`CG_AddToTeamChat`).
fn push_chat(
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
