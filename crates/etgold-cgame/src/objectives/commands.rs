//! Server command argument parsers (`CG_ParseScores`, `CG_ParseTeamInfo`,
//! `CG_ParseMapEntityInfo`, `CG_VoiceChat`, `tchat` ... in `cg_servercmds.c`).

use super::*;

/// One `sc0` / `sc1` scoreboard row (`CG_ParseScore`, 7 values per client).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScoreEntry {
    /// Client slot.
    pub client_num: i32,
    /// Score / XP.
    pub score: i32,
    /// Ping in ms.
    pub ping: i32,
    /// Time on server in minutes.
    pub time_min: i32,
    /// Powerup bits.
    pub powerups: i32,
    /// Score flags (ready / `SCORE_*`).
    pub score_flags: i32,
    /// Lives left (`-1` = unlimited).
    pub respawns_left: i32,
}

/// Teammate overlay data from `tinfo` (`CG_ParseTeamInfo`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct TeamInfoEntry {
    /// Client slot.
    pub client_num: i32,
    /// Server-side location (`teamState.location`, world units).
    pub location: Vec3,
    /// Health (`0` when dead / limbo).
    pub health: i32,
    /// Powerup bits.
    pub powerups: i32,
    /// Ping in ms.
    pub ping: i32,
}

/// `ME_*` command map entity type (`mapEntityType_t`).
pub mod map_entity_type {
    pub const PLAYER: i32 = 0;
    pub const PLAYER_REVIVE: i32 = 1;
    pub const PLAYER_DISGUISED: i32 = 2;
    pub const PLAYER_OBJECTIVE: i32 = 3;
    pub const CONSTRUCT: i32 = 4;
    pub const DESTRUCT: i32 = 5;
    pub const DESTRUCT_2: i32 = 6;
    pub const LANDMINE: i32 = 7;
    pub const TANK: i32 = 8;
    pub const TANK_DEAD: i32 = 9;
    pub const COMMANDMAP_MARKER: i32 = 10;
    /// ETGold Native only: an enemy player currently seen by a teammate
    /// (`kind x y yaw client`, listed in the enemy team's block). Stock servers never send it.
    pub const NATIVE_RADAR_CONTACT: i32 = 64;
    /// ETGold Native only: an enemy player actively spotted by a teammate (`+activate` / `spot`)
    /// (`kind x y yaw client`, listed in the enemy team's block).
    pub const NATIVE_SPOTTED_ENEMY: i32 = 65;
    /// ETGold Native only: an enemy vehicle currently seen by a teammate
    /// (`kind x y yaw entity_num`, listed in the enemy team's block).
    pub const NATIVE_ENEMY_VEHICLE: i32 = 66;
    /// ETGold Native only: an enemy vehicle actively spotted by a teammate (`+activate` / `spot`)
    /// (`kind x y yaw entity_num`, listed in the enemy team's block).
    pub const NATIVE_SPOTTED_VEHICLE: i32 = 67;
}

/// Command map entity from `entnfo` (`CG_ParseMapEntity`).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct MapEntityInfo {
    /// `ME_*` type (see [`map_entity_type`]).
    pub kind: i32,
    /// Owning team (`Axis` block first, then `Allies`).
    pub team: Team,
    /// World position (sent in 128-unit steps; `z` only with command map layers).
    pub origin: Vec3,
    /// Yaw in degrees (players, landmines; `None` for constructibles, tanks and markers).
    pub yaw: Option<i32>,
    /// Type-specific data (client number, objective index, ...).
    pub data: i32,
}

/// Maximum map entities accepted in a single `entnfo` server command.
const MAX_ENTNFO_ENTITIES: usize = 256;

/// Parse `entnfo <axis_count> <allied_count> <entities...>`; `layers` mirrors `cgs.ccLayers`
/// (an extra `z` per entity).
#[must_use]
pub fn parse_map_entities(args: &[String], layers: bool) -> Vec<MapEntityInfo> {
    let num = |i: usize| args.get(i).map_or(0, |s| atoi(s));
    let min_fields_per_entity = if layers { 4 } else { 3 };
    let max_possible =
        (args.len().saturating_sub(3) / min_fields_per_entity).min(MAX_ENTNFO_ENTITIES);
    let axis = (num(1).max(0) as usize).min(max_possible);
    let allies = (num(2).max(0) as usize).min(max_possible.saturating_sub(axis));
    let mut offset = 3usize;
    let mut out = Vec::with_capacity(axis + allies);
    for (team, count) in [(Team::Axis, axis), (Team::Allies, allies)] {
        for _ in 0..count {
            if offset >= args.len() {
                return out;
            }
            let kind = num(offset);
            offset += 1;
            let x = num(offset).saturating_mul(128);
            let y = num(offset + 1).saturating_mul(128);
            offset += 2;
            let z = if layers {
                offset += 1;
                num(offset - 1).saturating_mul(128)
            } else {
                0
            };
            let yaw = if matches!(
                kind,
                map_entity_type::CONSTRUCT
                    | map_entity_type::DESTRUCT
                    | map_entity_type::DESTRUCT_2
                    | map_entity_type::TANK
                    | map_entity_type::TANK_DEAD
                    | map_entity_type::COMMANDMAP_MARKER
            ) {
                None
            } else {
                offset += 1;
                Some(num(offset - 1))
            };
            let data = num(offset);
            offset += 1;
            out.push(MapEntityInfo {
                kind,
                team,
                origin: Vec3::new(x as f32, y as f32, z as f32),
                yaw,
                data,
            });
        }
    }
    out
}

/// Parse Jaymod's split command-map entity command:
/// `entnfo0 <axis_count> <allied_count> "<space-separated list>"` (resets) or
/// `entnfo1 <axis_count> <allied_count> "<space-separated list>"` (appends).
///
/// In Jaymod (`src/cgame/cg_commandmap.cpp`), player entries (`ME_PLAYER = 0`,
/// `ME_PLAYER_REVIVE = 1`, `ME_PLAYER_DISGUISED = 2`) omit `x`/`y` and send only a hex yaw
/// (`yaw * 24 - 180`) plus `client_num`, while Jaymod's non-player `mapEntityType_t` (`3..=9`,
/// omitting `ME_PLAYER_OBJECTIVE`) map to internal [`map_entity_type`] `4..=10`.
#[must_use]
pub fn parse_jaymod_map_entities(args: &[String], layers: bool) -> Vec<MapEntityInfo> {
    let axis = args
        .get(1)
        .map_or(0, |s| atoi(s).max(0) as usize)
        .min(MAX_ENTNFO_ENTITIES);
    let allies = args
        .get(2)
        .map_or(0, |s| atoi(s).max(0) as usize)
        .min(MAX_ENTNFO_ENTITIES.saturating_sub(axis));
    // Jaymod wraps the entity token list in a single quoted argument (`argv(3)`), though we
    // also tolerate unquoted trailing tokens.
    let list_tokens: Vec<&str> = if let Some(list) = args.get(3) {
        if args.len() == 4 {
            list.split_ascii_whitespace().collect()
        } else {
            args[3..]
                .iter()
                .flat_map(|s| s.split_ascii_whitespace())
                .collect()
        }
    } else {
        return Vec::new();
    };
    let num = |i: usize| list_tokens.get(i).map_or(0, |s| atoi(s));
    let hex_yaw = |i: usize| {
        let raw = list_tokens.get(i).map_or(0, |s| {
            i32::from_str_radix(s.trim(), 16).unwrap_or_else(|_| atoi(s))
        });
        raw.saturating_mul(24).saturating_sub(180)
    };
    let mut offset = 0usize;
    let mut out = Vec::with_capacity((axis + allies).min(list_tokens.len() / 3));
    for (team, count) in [(Team::Axis, axis), (Team::Allies, allies)] {
        for _ in 0..count {
            if offset >= list_tokens.len() {
                return out;
            }
            let raw_kind = num(offset);
            offset += 1;
            if matches!(raw_kind, 0..=2) {
                if offset + 1 >= list_tokens.len() {
                    return out;
                }
                let yaw = hex_yaw(offset);
                let data = num(offset + 1);
                offset += 2;
                out.push(MapEntityInfo {
                    kind: raw_kind,
                    team,
                    origin: Vec3::ZERO,
                    yaw: Some(yaw),
                    data,
                });
                continue;
            }
            // Jaymod omits `ME_PLAYER_OBJECTIVE (3)`, so `3..=9` map to internal `4..=10`.
            let kind = if (3..=9).contains(&raw_kind) {
                raw_kind + 1
            } else {
                raw_kind
            };
            let need = if layers { 4 } else { 3 };
            if offset + need > list_tokens.len() {
                return out;
            }
            let x = num(offset).saturating_mul(128);
            let y = num(offset + 1).saturating_mul(128);
            offset += 2;
            let z = if layers {
                offset += 1;
                num(offset - 1).saturating_mul(128)
            } else {
                0
            };
            let data = num(offset);
            offset += 1;
            out.push(MapEntityInfo {
                kind,
                team,
                origin: Vec3::new(x as f32, y as f32, z as f32),
                yaw: None,
                data,
            });
        }
    }
    out
}

/// `tinfo` (`CG_ParseTeamInfo`). ET:Legacy sends `tinfo <n> (client x y z health powerups
/// ping)*`; vanilla `etmain` (`g_team.c`, `NUMARGS 5`) sends `tinfo <n> (client x y health
/// powerups)*`, so its entries have `z = 0` and `ping = 0` (the caller keeps the scoreboard
/// ping). Parsing stops at the first out-of-range client, like the reference.
#[must_use]
pub fn parse_team_info(args: &CmdArgs, legacy: bool) -> Vec<TeamInfoEntry> {
    let n = atoi(args.argv(1));
    let stride = if legacy { 7 } else { 5 };
    if !(0..=i32::from(MAX_CLIENTS_NATIVE)).contains(&n) || args.argc() < 2 + (n as usize) * stride
    {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(n as usize);
    for i in 0..n as usize {
        let v = |k: usize| atoi(args.argv(i * stride + 2 + k));
        let client_num = v(0);
        if !(0..i32::from(MAX_CLIENTS_NATIVE)).contains(&client_num) {
            break;
        }
        out.push(if legacy {
            TeamInfoEntry {
                client_num,
                location: Vec3::new(v(1) as f32, v(2) as f32, v(3) as f32),
                health: v(4),
                powerups: v(5),
                ping: v(6),
            }
        } else {
            TeamInfoEntry {
                client_num,
                location: Vec3::new(v(1) as f32, v(2) as f32, 0.0),
                health: v(3),
                powerups: v(4),
                ping: 0,
            }
        });
    }
    out
}

/// `CG_VoiceChat` for `vchat` / `vtchat` / `vbchat` (`mode` must not be
/// [`VoiceChatMode::Hq`]).
///
/// * ET:Legacy: `cmd voiceOnly client id [x y z] random vsayNum "custom"`;
/// * vanilla `etmain` (`G_VoiceTo`): `cmd voiceOnly client color id [x y z]`, the variant being
///   picked client-side (`rand() % numSounds`); `random` (`0.0..1.0`) stands in for that.
///
/// `custom_message` is returned raw (not unescaped).
#[must_use]
pub fn parse_voice_chat(
    args: &CmdArgs,
    mode: VoiceChatMode,
    legacy: bool,
    random: f32,
) -> CGameVoiceChat {
    let id_arg = if legacy { 3 } else { 4 };
    let origin = (mode != VoiceChatMode::All).then(|| {
        let v = |i: usize| atoi(args.argv(id_arg + i)) as f32;
        Vec3::new(v(1), v(2), v(3))
    });
    let mut chat = CGameVoiceChat {
        mode,
        client_num: atoi(args.argv(2)),
        voice_id: args.argv(id_arg).to_owned(),
        voice_only: atoi(args.argv(1)) != 0,
        origin,
        random,
        vsay_num: -1,
        custom_message: String::new(),
    };
    if legacy {
        let skip = if origin.is_some() { 3 } else { 0 };
        chat.random = atof(args.argv(4 + skip));
        chat.vsay_num = atoi(args.argv(5 + skip));
        args.argv(6 + skip).clone_into(&mut chat.custom_message);
    }
    chat
}

/// Sender context of a `tchat` line.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TeamChatArgs {
    /// Sending client (`argv 2`).
    pub client_num: i32,
    /// Sender origin for the location string (`None` on vanilla, whose text already carries
    /// the location).
    pub origin: Option<Vec3>,
    /// The text has `[lon]` / `[lof]` markers to strip ([`strip_localization_markers`]).
    pub localize: bool,
}

/// `tchat` argument layouts, told apart by argument count:
///
/// * ET:Legacy 2.84+: `tchat "^Cmsg" client x y z` (6 args);
/// * ET:Legacy 2.83.x: `tchat "^Cmsg" client localize x y z` (7 args, origin in argv 4-6);
/// * vanilla `etmain`: `tchat "[lof](name^7) (loc): ^Cmsg" client localize` (4 args).
#[must_use]
pub fn parse_team_chat(args: &CmdArgs) -> TeamChatArgs {
    let v = |i: usize| atoi(args.argv(i)) as f32;
    let (origin, localize) = match args.argc() {
        argc if argc >= 7 => (Some(Vec3::new(v(4), v(5), v(6))), atoi(args.argv(3)) != 0),
        6 => (Some(Vec3::new(v(3), v(4), v(5))), false),
        _ => (None, atoi(args.argv(3)) != 0),
    };
    TeamChatArgs {
        client_num: atoi(args.argv(2)),
        origin,
        localize,
    }
}

/// Whether a `chat "text" client [localize]` line asks for [`strip_localization_markers`]
/// (vanilla and ET:Legacy 2.83 send the flag in argv 3; 2.84+ send no flag).
#[must_use]
pub fn chat_localized(args: &CmdArgs) -> bool {
    atoi(args.argv(3)) != 0
}

/// `CG_LocalizeServerCommand`: remove the `[lon]` / `[lof]` (localize on / off) markers servers
/// embed in `print`, `cpm`, `cp` and localized `chat` / `tchat` text. etgold does not translate,
/// so every segment is kept verbatim (vanilla behaviour; ET:Legacy additionally drops text
/// before the first marker, which its own server never sends).
#[must_use]
pub fn strip_localization_markers(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(pos) = rest.find('[') {
        out.push_str(&rest[..pos]);
        let tail = &rest[pos..];
        if tail.starts_with("[lon]") || tail.starts_with("[lof]") {
            rest = &tail[5..];
        } else {
            out.push('[');
            rest = &tail[1..];
        }
    }
    out.push_str(rest);
    out
}
