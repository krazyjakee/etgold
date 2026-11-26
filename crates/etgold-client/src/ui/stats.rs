//! Player statistics (#97, ET:Legacy `cg_servercmds.c` `ws` / `gstats` / `astats` / `bstats` /
//! `wbstats`, `cg_consolecmds.c` `+stats` / `+topshots` / `+objectives` / `statsdump`).
//!
//! * [`UiServerCommand`]: raw reliable server commands re-emitted for UI parsers (the network
//!   loop writes one per `svc_serverCommand`; the cgame keeps its own copy).
//! * [`PlayerStats`]: `G_createStats` payload (`ws` / `gstats`): per-weapon hits / shots /
//!   kills / deaths / headshots, damage & kill extras, skill points and optional skill rating.
//! * `+stats` (hold) requests `sgstats <client>` and shows accuracy for the local or followed
//!   player; `+topshots` requests `stshots` and shows `wbstats`; `+objectives` lists objectives;
//!   `statsdump` requests `weaponstats` and prints the `ws` reply to the console, formatted
//!   exactly like the in-game `+stats` numbers (both use [`PlayerStats::accuracy`]).

use bevy::prelude::*;
use bevy_egui::{EguiContexts, EguiPrimaryContextPass, egui};
use etgold_cgame::{CGameState, GameStateKind, ObjectiveState, Team as CgTeam, rank_title};
use etgold_cvar::CmdArgs;

use crate::bridge::ClientGameSession;
use crate::bridge::net_loop::LiveFrame;
use crate::cmd::{CommandRegistry, ForwardToServerCommand, LocalCommandEvent};
use crate::ui::command_map::register_local_command;
use crate::ui::console::ConsolePrintEvent;
use crate::ui::state::{UiOverlays, UiScreen};
use crate::ui::theme::{
    egui_colors, et_compact_titlebar, et_ingame_frame, label_quake_colored, monospace_quake_colored,
};

/// A reliable server command line as received (`CL_GetServerCommand`), for UI-side parsers.
#[derive(Message, Debug, Clone, PartialEq, Eq)]
pub struct UiServerCommand(pub String);

/// `aWeaponInfo[WS_MAX]` (ET:Legacy `bg_misc.c`): `(code, name, has_headshots)`.
pub const WEAPON_STATS_INFO: [(&str, &str, bool); 28] = [
    ("KNIF", "Knife", false),
    ("KNKB", "Ka-Bar", false),
    ("LUGR", "Luger", true),
    ("COLT", "Colt", true),
    ("MP40", "MP 40", true),
    ("TMPS", "Thompson", true),
    ("STEN", "Sten", true),
    ("FG42", "FG 42", true),
    ("PNZR", "Panzer", false),
    ("BZKA", "Bazooka", false),
    ("FLAM", "F.Thrower", false),
    ("GRND", "Grenade", false),
    ("MRTR", "Mortar", false),
    ("GRWF", "Granatwerf", false),
    ("DYNA", "Dynamite", false),
    ("ARST", "Airstrike", false),
    ("ARTY", "Artillery", false),
    ("STCH", "Satchel", false),
    ("GRLN", "G.Launchr", false),
    ("LNMN", "Landmine", false),
    ("MG42", "MG 42 Gun", false),
    ("BRNG", "Browning", false),
    ("GARN", "Garand", true),
    ("K-43", "K43 Rifle", true),
    ("SGRN", "Scp.Garand", true),
    ("SK43", "Scp.K43", true),
    ("MP34", "MP 34", true),
    ("SRNG", "Syringe", false),
];

/// `WS_SYRINGE`: has no kill / death columns.
pub const WS_SYRINGE: usize = 27;

/// Vanilla `etmain` 2.60b `aWeaponInfo[WS_MAX]` (`bg_misc.c`, 22 entries, different order).
pub const WEAPON_STATS_INFO_ETMAIN: [(&str, &str, bool); 22] = [
    ("KNIF", "Knife", false),
    ("LUGR", "Luger", true),
    ("COLT", "Colt", true),
    ("MP40", "MP-40", true),
    ("TMPS", "Thompson", true),
    ("STEN", "Sten", true),
    ("FG42", "FG-42", true),
    ("PNZR", "Panzer", true),
    ("FLAM", "F.Thrower", true),
    ("GRND", "Grenade", false),
    ("MRTR", "Mortar", false),
    ("DYNA", "Dynamite", false),
    ("ARST", "Airstrike", false),
    ("ARTY", "Artillery", false),
    ("SRNG", "Syringe", false),
    ("SMOK", "SmokeScrn", false),
    ("STCH", "Satchel", false),
    ("GRLN", "G.Launchr", false),
    ("LNMN", "Landmine", false),
    ("MG42", "MG-42 Gun", true),
    ("GARN", "Garand", true),
    ("K-43", "K43 Rifle", true),
];

/// Vanilla `WS_SYRINGE`.
pub const WS_SYRINGE_ETMAIN: usize = 14;

/// `skillNames[SK_NUM_SKILLS]`.
pub const SKILL_NAMES: [&str; 7] = [
    "Battle Sense",
    "Engineering",
    "First Aid",
    "Signals",
    "Light Weapons",
    "Heavy Weapons",
    "Covert Ops",
];

/// C `atoi` / `atof` on a token.
fn atoi(s: &str) -> i32 {
    etgold_cgame::objectives::c_atoi(s)
}

fn atof(s: &str) -> f32 {
    let t = s.trim();
    let end = t
        .char_indices()
        .find(|&(i, c)| !(c.is_ascii_digit() || c == '.' || ((c == '-' || c == '+') && i == 0)))
        .map_or(t.len(), |(i, _)| i);
    t[..end].parse().unwrap_or(0.0)
}

/// Strips `^` color codes.
#[must_use]
pub fn strip_colors(s: &str) -> String {
    etgold_cvar::strip_colors(s)
}

/// Sequential `CG_Argv(iArg++)` reader.
struct Tokens<'a> {
    args: &'a CmdArgs,
    i: usize,
}

impl Tokens<'_> {
    fn int(&mut self) -> i32 {
        self.i += 1;
        atoi(self.args.argv(self.i - 1))
    }

    fn float(&mut self) -> f32 {
        self.i += 1;
        atof(self.args.argv(self.i - 1))
    }
}

/// One weapon row of a stats reply.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WeaponStatRow {
    /// `WS_*` index into [`WEAPON_STATS_INFO`].
    pub weapon: usize,
    /// Hits.
    pub hits: i32,
    /// Shots (attempts).
    pub shots: i32,
    /// Kills.
    pub kills: i32,
    /// Deaths.
    pub deaths: i32,
    /// Headshots.
    pub headshots: i32,
    /// `weapon` indexes the vanilla `etmain` table ([`WEAPON_STATS_INFO_ETMAIN`]).
    pub etmain: bool,
}

impl WeaponStatRow {
    fn info(&self) -> Option<&'static (&'static str, &'static str, bool)> {
        if self.etmain {
            WEAPON_STATS_INFO_ETMAIN.get(self.weapon)
        } else {
            WEAPON_STATS_INFO.get(self.weapon)
        }
    }

    /// Display name.
    #[must_use]
    pub fn name(&self) -> &'static str {
        self.info().map_or("?", |w| w.1)
    }

    /// Whether the weapon can score headshots.
    #[must_use]
    pub fn has_headshots(&self) -> bool {
        self.info().is_some_and(|w| w.2)
    }

    /// `WS_SYRINGE` (no kill / death columns).
    #[must_use]
    pub fn is_syringe(&self) -> bool {
        self.weapon
            == if self.etmain {
                WS_SYRINGE_ETMAIN
            } else {
                WS_SYRINGE
            }
    }

    /// Hit percentage (`0` without shots).
    #[must_use]
    pub fn accuracy(&self) -> f32 {
        if self.shots > 0 {
            self.hits as f32 * 100.0 / self.shots as f32
        } else {
            0.0
        }
    }
}

/// Damage / kill extras sent after the weapon rows.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct StatsExtra {
    /// Damage given.
    pub damage_given: i32,
    /// Damage received.
    pub damage_received: i32,
    /// Team damage given.
    pub team_damage_given: i32,
    /// Team damage received.
    pub team_damage_received: i32,
    /// Gibs.
    pub gibs: i32,
    /// Kill assists.
    pub assists: i32,
    /// Self kills.
    pub self_kills: i32,
    /// Team kills.
    pub team_kills: i32,
    /// Team gibs.
    pub team_gibs: i32,
    /// Playtime percentage.
    pub playtime_pct: f32,
}

/// Parsed `ws` / `gstats` payload (`G_createStats`).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct PlayerStats {
    /// Client slot.
    pub client: i32,
    /// Rounds played.
    pub rounds: i32,
    /// Weapons with activity.
    pub weapons: Vec<WeaponStatRow>,
    /// Extras (present whenever any weapon row is).
    pub extra: Option<StatsExtra>,
    /// `(skill index, points)` for skills with points.
    pub skills: Vec<(usize, i32)>,
    /// Skill rating and delta (servers with `FEATURE_RATING`).
    pub rating: Option<(f32, f32)>,
}

impl PlayerStats {
    /// Parses an ET:Legacy `args` from token `start` (`1` for `ws` / `gstats`).
    #[must_use]
    pub fn parse(args: &CmdArgs, start: usize) -> Self {
        Self::parse_for(args, start, true)
    }

    /// Parses `args` from token `start` in the game dialect's `G_createStats` layout:
    /// ET:Legacy (`legacy`: 28 `WS_*`, 10 extras only with weapon rows, optional rating) or
    /// vanilla `etmain` (22 `WS_*`, always damage given / received / team damage).
    #[must_use]
    pub fn parse_for(args: &CmdArgs, start: usize, legacy: bool) -> Self {
        let mut t = Tokens { args, i: start };
        let client = t.int();
        let rounds = t.int();
        let mask = t.int() as u32;
        let count = if legacy {
            WEAPON_STATS_INFO.len()
        } else {
            WEAPON_STATS_INFO_ETMAIN.len()
        };
        let mut weapons = Vec::new();
        for w in 0..count {
            if mask & (1 << w) != 0 {
                weapons.push(WeaponStatRow {
                    weapon: w,
                    hits: t.int(),
                    shots: t.int(),
                    kills: t.int(),
                    deaths: t.int(),
                    headshots: t.int(),
                    etmain: !legacy,
                });
            }
        }
        if !legacy {
            let (damage_given, damage_received, team_damage_given) = (t.int(), t.int(), t.int());
            let extra = (mask != 0).then_some(StatsExtra {
                damage_given,
                damage_received,
                team_damage_given,
                ..StatsExtra::default()
            });
            let skill_mask = t.int() as u32;
            let skills = (0..SKILL_NAMES.len())
                .filter(|&s| skill_mask & (1 << s) != 0)
                .map(|s| (s, t.int()))
                .collect();
            return Self {
                client,
                rounds,
                weapons,
                extra,
                skills,
                rating: None,
            };
        }
        let extra = (mask != 0).then(|| StatsExtra {
            damage_given: t.int(),
            damage_received: t.int(),
            team_damage_given: t.int(),
            team_damage_received: t.int(),
            gibs: t.int(),
            assists: t.int(),
            self_kills: t.int(),
            team_kills: t.int(),
            team_gibs: t.int(),
            playtime_pct: t.float(),
        });
        let skill_mask = t.int() as u32;
        let skills = (0..SKILL_NAMES.len())
            .filter(|&s| skill_mask & (1 << s) != 0)
            .map(|s| (s, t.int()))
            .collect();
        let rating = (args.argc() >= t.i + 2).then(|| (t.float(), t.float()));
        Self {
            client,
            rounds,
            weapons,
            extra,
            skills,
            rating,
        }
    }

    /// Overall accuracy over headshot-capable weapons (`htRatio`).
    #[must_use]
    pub fn accuracy(&self) -> f32 {
        let (hits, shots) = self
            .weapons
            .iter()
            .filter(|w| w.has_headshots())
            .fold((0, 0), |(h, s), w| (h + w.hits, s + w.shots));
        if shots == 0 {
            0.0
        } else {
            hits as f32 * 100.0 / shots as f32
        }
    }

    /// Headshot percentage of headshot-capable hits (`hsRatio`).
    #[must_use]
    pub fn headshot_pct(&self) -> f32 {
        let hits: i32 = self
            .weapons
            .iter()
            .filter(|w| w.has_headshots())
            .map(|w| w.hits)
            .sum();
        let hs: i32 = self.weapons.iter().map(|w| w.headshots).sum();
        if hits == 0 {
            0.0
        } else {
            hs as f32 * 100.0 / hits as f32
        }
    }

    /// Total kills.
    #[must_use]
    pub fn kills(&self) -> i32 {
        self.weapons.iter().map(|w| w.kills).sum()
    }

    /// Total deaths.
    #[must_use]
    pub fn deaths(&self) -> i32 {
        self.weapons.iter().map(|w| w.deaths).sum()
    }

    /// XP summed from skill points.
    #[must_use]
    pub fn xp(&self) -> i32 {
        self.skills.iter().map(|(_, p)| p).sum()
    }

    /// `CG_parseWeaponStats_cmd` console dump.
    #[must_use]
    pub fn dump_lines(&self, name: &str, rank: &str) -> Vec<String> {
        let mut out = vec![
            String::new(),
            format!(
                "^7Overall stats for: ^3{} ^7(^2{}^7 Round{})",
                strip_colors(name),
                self.rounds,
                if self.rounds == 1 { "" } else { "s" }
            ),
            String::new(),
            "^7Weapon      Acrcy Hits/Shts Kills Deaths Headshots".to_owned(),
            "^7--------------------------------------------------".to_owned(),
        ];
        if self.weapons.is_empty() {
            out.push("^3No weapon info available.".to_owned());
        }
        for w in &self.weapons {
            let mut line = format!("^3{:<10}: ", w.name());
            if w.shots > 0 || w.hits > 0 {
                line.push_str(&format!(
                    "^7{:5.1} ^5{:4}/{:<4} ",
                    w.accuracy(),
                    w.hits,
                    w.shots
                ));
            } else {
                line.push_str(&" ".repeat(16));
            }
            if !w.is_syringe() {
                line.push_str(&format!("^2{:5} ^1{:6}", w.kills, w.deaths));
                if w.has_headshots() {
                    line.push_str(&format!(" ^3{:9}", w.headshots));
                }
            }
            out.push(line);
        }
        if let Some(e) = &self.extra {
            out.push(String::new());
            out.push(format!(
                "^3Damage Given: ^7{:6}     ^3Team Damage Given: ^7{:6}",
                e.damage_given, e.team_damage_given
            ));
            out.push(format!(
                "^3Damage Recvd: ^7{:6}     ^3Team Damage Recvd: ^7{:6}",
                e.damage_received, e.team_damage_received
            ));
            out.push(String::new());
            out.push(format!(
                "^3Kills:   ^7{:3}   ^3Team Kills: ^7{:3}   ^3Accuracy:  ^7{:5.1}%",
                self.kills(),
                e.team_kills,
                self.accuracy()
            ));
            out.push(format!(
                "^3Deaths:  ^7{:3}   ^3Self Kills: ^7{:3}   ^3Headshots: ^7{:5.1}%",
                self.deaths(),
                e.self_kills,
                self.headshot_pct()
            ));
            out.push(format!(
                "^3Gibs:    ^7{:3}   ^3Team Gibs:  ^7{:3}   ^3Playtime:  ^7{:5.1}%",
                e.gibs, e.team_gibs, e.playtime_pct
            ));
            out.push(format!("^3Assists: ^7{:3}", e.assists));
        }
        out.push(String::new());
        out.push(format!("^2Rank: ^7{rank} ({} XP)", self.xp()));
        if let Some((r, d)) = self.rating {
            out.push(format!("^2Skill Rating: ^7{r:5.2}   (^5{d:+5.2}^7)"));
        }
        out.push(String::new());
        out.push("^7Skills         Level/Points".to_owned());
        out.push("^7---------------------------".to_owned());
        if self.skills.is_empty() {
            out.push("^3No skills acquired!".to_owned());
        }
        for (s, pts) in &self.skills {
            out.push(format!("{:<14} ^3{pts}", SKILL_NAMES[*s]));
        }
        out
    }
}

/// One `wbstats` / `bstats` entry: `(weapon+1, client, hits, atts, kills, deaths, headshots)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TopShot {
    /// `WS_*` index.
    pub weapon: usize,
    /// Client slot.
    pub client: i32,
    /// Hits.
    pub hits: i32,
    /// Shots.
    pub shots: i32,
    /// Kills.
    pub kills: i32,
    /// Deaths.
    pub deaths: i32,
    /// Headshots.
    pub headshots: i32,
}

impl TopShot {
    /// Hit percentage.
    #[must_use]
    pub fn accuracy(&self) -> f32 {
        if self.shots > 0 {
            self.hits as f32 * 100.0 / self.shots as f32
        } else {
            0.0
        }
    }
}

/// `CG_topshotsParse_cmd` / `CG_parseBestShotsStats_cmd`: zero-terminated weapon list.
#[must_use]
pub fn parse_topshots(args: &CmdArgs) -> Vec<TopShot> {
    let mut out = Vec::new();
    let mut i = 1;
    loop {
        let weap = atoi(args.argv(i));
        if weap <= 0 || i >= args.argc() || out.len() >= WEAPON_STATS_INFO.len() * 2 {
            return out;
        }
        let v = |k: usize| atoi(args.argv(i + k));
        out.push(TopShot {
            weapon: (weap - 1) as usize,
            client: v(1),
            hits: v(2),
            shots: v(3),
            kills: v(4),
            deaths: v(5),
            headshots: v(6),
        });
        i += 7;
    }
}

/// `+stats` / `+topshots` / `+objectives` overlay state.
#[derive(Resource, Debug, Default)]
pub struct StatsState {
    /// `+stats` held.
    pub show_stats: bool,
    /// `+topshots` held.
    pub show_topshots: bool,
    /// `+objectives` held.
    pub show_objectives: bool,
    /// Latest `gstats` reply.
    pub gamestats: Option<PlayerStats>,
    /// Latest `wbstats` reply.
    pub topshots: Vec<TopShot>,
    /// Latest `ws` reply (also used by the debriefing).
    pub last_ws: Option<PlayerStats>,
    next_stats_request: f64,
    next_topshots_request: f64,
    next_dump_request: f64,
}

/// Commands handled by [`handle_stats_commands_system`].
pub const STATS_COMMANDS: &[(&str, &str)] = &[
    (
        "+stats",
        "Shows your (or the followed player's) statistics while held.",
    ),
    ("-stats", "Hides the statistics window."),
    ("+topshots", "Shows the match top shots while held."),
    ("-topshots", "Hides the top shots window."),
    ("+objectives", "Shows the objectives while held."),
    ("-objectives", "Hides the objectives window."),
    ("statsdump", "Prints your weapon statistics to the console."),
];

/// `Startup`: registers [`STATS_COMMANDS`].
pub fn register_stats_commands_system(registry: Option<ResMut<CommandRegistry>>) {
    if let Some(mut reg) = registry {
        for (name, desc) in STATS_COMMANDS {
            register_local_command(&mut reg, name, desc);
        }
    }
}

/// Throttle helper (`requestTime < cg.time`, 2 s).
fn throttle(next: &mut f64, now: f64) -> bool {
    if now < *next {
        return false;
    }
    *next = now + 2.0;
    true
}

/// Handles `+stats`, `+topshots`, `+objectives` and `statsdump`.
pub fn handle_stats_commands_system(
    mut reader: MessageReader<LocalCommandEvent>,
    time: Res<Time<Real>>,
    session: Res<ClientGameSession>,
    mut stats: ResMut<StatsState>,
    mut forward: MessageWriter<ForwardToServerCommand>,
    mut console: MessageWriter<ConsolePrintEvent>,
) {
    let now = time.elapsed_secs_f64();
    let connected = session.is_connected();
    for ev in reader.read() {
        match ev.name().as_str() {
            "+stats" => {
                let ps = session.cgame.prediction.predicted_player_state();
                let team = ps.persistant.get(3).copied().map_or(3, i32::from);
                if team == 3 && ps.client_num == session.cgame.state.local_client_num {
                    console.write(ConsolePrintEvent(
                        "You must be a player or following a player to use +stats".to_owned(),
                    ));
                    continue;
                }
                stats.show_stats = true;
                if connected && throttle(&mut stats.next_stats_request, now) {
                    forward.write(ForwardToServerCommand(format!("sgstats {}", ps.client_num)));
                }
            }
            "-stats" => stats.show_stats = false,
            "+topshots" => {
                stats.show_topshots = true;
                if connected && throttle(&mut stats.next_topshots_request, now) {
                    forward.write(ForwardToServerCommand("stshots".to_owned()));
                }
            }
            "-topshots" => stats.show_topshots = false,
            "+objectives" => stats.show_objectives = true,
            "-objectives" => stats.show_objectives = false,
            "statsdump" => {
                if !connected {
                    console.write(ConsolePrintEvent("Not connected to a server.".to_owned()));
                } else if throttle(&mut stats.next_dump_request, now) {
                    forward.write(ForwardToServerCommand("weaponstats".to_owned()));
                }
            }
            _ => {}
        }
    }
}

/// Requests `statsdump` (used by `cg_autoAction & 4` at intermission).
pub fn request_statsdump(
    stats: &mut StatsState,
    now: f64,
    forward: &mut MessageWriter<ForwardToServerCommand>,
) {
    if throttle(&mut stats.next_dump_request, now) {
        forward.write(ForwardToServerCommand("weaponstats".to_owned()));
    }
}

fn player_name(state: &CGameState, client: i32) -> String {
    state
        .players
        .get(&client)
        .map_or_else(|| format!("#{client}"), |p| p.name.clone())
}

fn player_rank(state: &CGameState, client: i32) -> &'static str {
    state
        .players
        .get(&client)
        .map_or("", |p| rank_title(p.team, p.rank))
}

/// Parses `ws`, `gstats`, `wbstats`, `astats(b)` and `bstats(b)` server commands.
pub fn parse_stats_server_commands_system(
    mut reader: MessageReader<UiServerCommand>,
    session: Res<ClientGameSession>,
    mut stats: ResMut<StatsState>,
    mut console: MessageWriter<ConsolePrintEvent>,
) {
    let state = &session.cgame.state;
    let legacy = state.game_profile.is_legacy();
    for UiServerCommand(text) in reader.read() {
        let args = CmdArgs::tokenize(text);
        match args.argv(0) {
            "ws" => {
                let ps = PlayerStats::parse_for(&args, 1, legacy);
                let name = player_name(state, ps.client);
                for line in ps.dump_lines(&name, player_rank(state, ps.client)) {
                    console.write(ConsolePrintEvent(line));
                }
                stats.last_ws = Some(ps);
            }
            "gstats" => stats.gamestats = Some(PlayerStats::parse_for(&args, 1, legacy)),
            "wbstats" => stats.topshots = parse_topshots(&args),
            head @ ("bstats" | "bstatsb") => {
                let top = head == "bstats";
                let shots = parse_topshots(&args);
                if shots.is_empty() {
                    console.write(ConsolePrintEvent(format!(
                        "^3No qualifying {}shot info available.",
                        if top { "top" } else { "bottom" }
                    )));
                    continue;
                }
                console.write(ConsolePrintEvent(format!(
                    "^2{} Match Accuracies:",
                    if top { "BEST" } else { "WORST" }
                )));
                console.write(ConsolePrintEvent(
                    "^3WP   Acrcy Hits/Shts Kills Deaths HdShts Player".to_owned(),
                ));
                for s in shots {
                    let (code, _, hs) = WEAPON_STATS_INFO
                        .get(s.weapon)
                        .copied()
                        .unwrap_or(("????", "", false));
                    console.write(ConsolePrintEvent(format!(
                        "^3{code} ^7{:5.1} ^5{:4}/{:<4} ^2{:5} ^1{:6} ^3{} ^7{}",
                        s.accuracy(),
                        s.hits,
                        s.shots,
                        s.kills,
                        s.deaths,
                        if hs {
                            format!("{:6}", s.headshots)
                        } else {
                            " ".repeat(6)
                        },
                        strip_colors(&player_name(state, s.client))
                    )));
                }
            }
            "astats" | "astatsb" => {
                let clients = atoi(args.argv(1)).max(0) as usize;
                let weapon = atoi(args.argv(2)).max(0) as usize;
                console.write(ConsolePrintEvent(format!(
                    "Weapon accuracies for: ^3{}",
                    WEAPON_STATS_INFO.get(weapon).map_or("UNKNOWN", |w| w.1)
                )));
                console.write(ConsolePrintEvent(
                    "^3  Acc Hits/Shts Kills Deaths HeadShots Player".to_owned(),
                ));
                if clients == 0 {
                    console.write(ConsolePrintEvent(
                        "NO QUALIFYING WEAPON INFO AVAILABLE.".to_owned(),
                    ));
                }
                for c in 0..clients {
                    let v = |k: usize| atoi(args.argv(4 + c * 6 + k));
                    let s = TopShot {
                        weapon,
                        client: v(0),
                        hits: v(1),
                        shots: v(2),
                        kills: v(3),
                        deaths: v(4),
                        headshots: v(5),
                    };
                    console.write(ConsolePrintEvent(format!(
                        "^7{:5.1} ^5{:4}/{:<4} ^2{:5} ^1{:6} ^3{:9} ^7{}",
                        s.accuracy(),
                        s.hits,
                        s.shots,
                        s.kills,
                        s.deaths,
                        s.headshots,
                        strip_colors(&player_name(state, s.client))
                    )));
                }
            }
            _ => {}
        }
    }
}

/// Draws the `+stats`, `+topshots` and `+objectives` hold-to-show windows.
pub fn render_stats_overlays_system(
    mut contexts: EguiContexts,
    screen: Res<State<UiScreen>>,
    overlays: Res<UiOverlays>,
    frame: Res<LiveFrame>,
    session: Res<ClientGameSession>,
    stats: Res<StatsState>,
) {
    if *screen.get() != UiScreen::InGame || overlays.show_limbo || !frame.active {
        return;
    }
    if !(stats.show_stats || stats.show_topshots || stats.show_objectives) {
        return;
    }
    let Ok(ctx) = contexts.ctx_mut() else {
        return;
    };
    let state = &session.cgame.state;

    if stats.show_stats {
        egui::Area::new(egui::Id::new("etgold_stats_overlay"))
            .anchor(egui::Align2::RIGHT_CENTER, egui::vec2(-12.0, 0.0))
            .order(egui::Order::Foreground)
            .interactable(false)
            .show(ctx, |ui| {
                et_ingame_frame().show(ui, |ui| match &stats.gamestats {
                    None => {
                        et_compact_titlebar(ui, "STATS", |_| {});
                        ui.add_space(4.0);
                        ui.label(
                            egui::RichText::new("Waiting for stats...")
                                .color(egui_colors::TEXT_MUTED),
                        );
                    }
                    Some(gs) => render_player_stats(ui, state, gs),
                });
            });
    }

    if stats.show_topshots {
        egui::Area::new(egui::Id::new("etgold_topshots_overlay"))
            .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
            .order(egui::Order::Foreground)
            .interactable(false)
            .show(ctx, |ui| {
                et_ingame_frame().show(ui, |ui| {
                    et_compact_titlebar(ui, "TOPSHOTS", |_| {});
                    ui.add_space(4.0);
                    egui::Grid::new("topshots_grid")
                        .striped(true)
                        .show(ui, |ui| {
                            for h in [
                                "Weapon",
                                "Acc",
                                "Hits/Shts",
                                "Kills",
                                "Deaths",
                                "HS",
                                "Player",
                            ] {
                                ui.label(egui::RichText::new(h).color(egui_colors::TEXT_MUTED));
                            }
                            ui.end_row();
                            for s in &stats.topshots {
                                ui.label(WEAPON_STATS_INFO.get(s.weapon).map_or("?", |w| w.1));
                                ui.label(format!("{:5.1}", s.accuracy()));
                                ui.label(format!("{}/{}", s.hits, s.shots));
                                ui.label(s.kills.to_string());
                                ui.label(s.deaths.to_string());
                                ui.label(s.headshots.to_string());
                                label_quake_colored(ui, &player_name(state, s.client));
                                ui.end_row();
                            }
                        });
                    if stats.topshots.is_empty() {
                        ui.label(
                            egui::RichText::new("No qualifying topshot info.")
                                .color(egui_colors::TEXT_MUTED),
                        );
                    }
                });
            });
    }

    if stats.show_objectives {
        egui::Area::new(egui::Id::new("etgold_objectives_overlay"))
            .anchor(egui::Align2::CENTER_TOP, egui::vec2(0.0, 60.0))
            .order(egui::Order::Foreground)
            .interactable(false)
            .show(ctx, |ui| {
                et_ingame_frame().show(ui, |ui| {
                    et_compact_titlebar(ui, "OBJECTIVES", |_| {});
                    ui.add_space(4.0);
                    if !state.match_info.map_message.is_empty() {
                        label_quake_colored(ui, &state.match_info.map_message);
                    }
                    for o in state.objectives.values() {
                        let (mark, color) = match o.state {
                            ObjectiveState::Active => ("-", egui_colors::TEXT_PARCHMENT),
                            _ => ("x", egui_colors::ACCENT_COMPATIBLE),
                        };
                        ui.horizontal(|ui| {
                            ui.label(egui::RichText::new(mark).monospace().color(color));
                            label_quake_colored(ui, &o.name);
                            ui.label(
                                egui::RichText::new(o.owner.display_name())
                                    .size(11.0)
                                    .color(crate::ui::command_map::team_color(o.owner)),
                            );
                        });
                    }
                });
            });
    }
}

fn render_player_stats(ui: &mut egui::Ui, state: &CGameState, gs: &PlayerStats) {
    et_compact_titlebar(ui, "PLAYER STATS", |ui| {
        ui.label(
            egui::RichText::new(format!(
                "{} round{}",
                gs.rounds,
                if gs.rounds == 1 { "" } else { "s" }
            ))
            .size(11.0)
            .color(egui_colors::TEXT_MUTED),
        );
    });
    ui.add_space(4.0);
    ui.horizontal(|ui| {
        label_quake_colored(ui, &player_name(state, gs.client));
        ui.label(
            egui::RichText::new(format!(
                "•  {}  •  {} XP",
                player_rank(state, gs.client),
                gs.xp()
            ))
            .color(egui_colors::TEXT_PARCHMENT),
        );
    });
    ui.separator();
    egui::Grid::new("stats_weapons")
        .striped(true)
        .show(ui, |ui| {
            for h in ["Weapon", "Acrcy", "Hits/Shts", "Kills", "Deaths", "HS"] {
                ui.label(egui::RichText::new(h).color(egui_colors::TEXT_MUTED));
            }
            ui.end_row();
            for w in &gs.weapons {
                ui.label(w.name());
                if w.shots > 0 || w.hits > 0 {
                    ui.label(format!("{:5.1}", w.accuracy()));
                    ui.label(format!("{}/{}", w.hits, w.shots));
                } else {
                    ui.label("");
                    ui.label("");
                }
                if w.is_syringe() {
                    ui.label("");
                    ui.label("");
                } else {
                    ui.label(w.kills.to_string());
                    ui.label(w.deaths.to_string());
                }
                ui.label(if w.has_headshots() {
                    w.headshots.to_string()
                } else {
                    String::new()
                });
                ui.end_row();
            }
        });
    if let Some(e) = &gs.extra {
        ui.separator();
        for line in [
            format!(
                "^3Damage Given: ^7{}    ^3Team Damage Given: ^7{}",
                e.damage_given, e.team_damage_given
            ),
            format!(
                "^3Damage Recvd: ^7{}    ^3Team Damage Recvd: ^7{}",
                e.damage_received, e.team_damage_received
            ),
            format!(
                "^3Kills: ^7{}   ^3Team Kills: ^7{}   ^3Accuracy: ^7{:5.1}%",
                gs.kills(),
                e.team_kills,
                gs.accuracy()
            ),
            format!(
                "^3Deaths: ^7{}   ^3Self Kills: ^7{}   ^3Headshots: ^7{:5.1}%",
                gs.deaths(),
                e.self_kills,
                gs.headshot_pct()
            ),
            format!(
                "^3Gibs: ^7{}   ^3Team Gibs: ^7{}   ^3Playtime: ^7{:5.1}%",
                e.gibs, e.team_gibs, e.playtime_pct
            ),
            format!("^3Assists: ^7{}", e.assists),
        ] {
            monospace_quake_colored(ui, &line, 11.5);
        }
    }
    if !gs.skills.is_empty() {
        ui.separator();
        for (s, pts) in &gs.skills {
            ui.label(format!("{:<14} {pts}", SKILL_NAMES[*s]));
        }
    }
}

/// Whether `team` is a playing team.
#[must_use]
pub const fn is_playing_team(team: CgTeam) -> bool {
    matches!(team, CgTeam::Axis | CgTeam::Allies)
}

/// Whether the match is at intermission.
#[must_use]
pub fn at_intermission(state: &CGameState) -> bool {
    state.match_info.game_state == GameStateKind::Intermission
}

/// Bevy plugin for the stats commands and overlays.
pub struct StatsPlugin;

impl Plugin for StatsPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<StatsState>()
            .add_message::<UiServerCommand>()
            .add_systems(Startup, register_stats_commands_system)
            .add_systems(
                Update,
                (
                    handle_stats_commands_system.after(crate::cmd::CmdSystems::Execute),
                    parse_stats_server_commands_system,
                ),
            )
            .add_systems(EguiPrimaryContextPass, render_stats_overlays_system);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Captured from etlded (`weaponstats` reply): MP40 (WS 4) and grenade (WS 11) used,
    /// Battle Sense + Light Weapons points.
    const WS_LINE: &str =
        "ws 3 1 2064 40 160 7 4 11 0 3 1 0 0 1450 980 25 0 2 3 0 1 0 87.5 17 12 30";

    #[test]
    fn ws_line_parses_per_weapon_accuracy_and_headshots() {
        let args = CmdArgs::tokenize(WS_LINE);
        let ps = PlayerStats::parse(&args, 1);
        assert_eq!(ps.client, 3);
        assert_eq!(ps.rounds, 1);
        assert_eq!(ps.weapons.len(), 2);
        let mp40 = ps.weapons[0];
        assert_eq!(mp40.name(), "MP 40");
        assert_eq!(
            (
                mp40.hits,
                mp40.shots,
                mp40.kills,
                mp40.deaths,
                mp40.headshots
            ),
            (40, 160, 7, 4, 11)
        );
        assert!((mp40.accuracy() - 25.0).abs() < 1e-4);
        let nade = ps.weapons[1];
        assert_eq!(nade.name(), "Grenade");
        assert_eq!((nade.kills, nade.deaths), (1, 0));
        let extra = ps.extra.unwrap();
        assert_eq!(extra.damage_given, 1450);
        assert_eq!(extra.team_kills, 1);
        assert!((extra.playtime_pct - 87.5).abs() < 1e-4);
        assert_eq!(ps.skills, vec![(0, 12), (4, 30)]);
        assert_eq!(ps.xp(), 42);
        assert_eq!(ps.rating, None);
        // Only headshot-capable weapons count towards overall accuracy / headshot ratio.
        assert!((ps.accuracy() - 25.0).abs() < 1e-4);
        assert!((ps.headshot_pct() - 27.5).abs() < 1e-4);
        assert_eq!(ps.kills(), 8);
    }

    #[test]
    fn statsdump_matches_overlay_accuracy() {
        let ps = PlayerStats::parse(&CmdArgs::tokenize(WS_LINE), 1);
        let lines = ps.dump_lines("^1Bob", "Corporal");
        assert!(lines.iter().any(|l| l.contains("Overall stats for: ^3Bob")));
        assert!(lines.iter().any(|l| l.contains("Accuracy:  ^7 25.0%")));
        assert!(
            lines
                .iter()
                .any(|l| l.starts_with("^3MP 40     : ^7 25.0 ^5  40/160"))
        );
        assert!(lines.iter().any(|l| l.contains("Rank: ^7Corporal (42 XP)")));
    }

    #[test]
    fn empty_and_rated_stats() {
        let ps = PlayerStats::parse(&CmdArgs::tokenize("gstats 5 0 0 0"), 1);
        assert!(ps.weapons.is_empty() && ps.extra.is_none() && ps.skills.is_empty());
        assert!(
            ps.dump_lines("x", "Private")
                .iter()
                .any(|l| l.contains("No weapon info"))
        );
        let rated = PlayerStats::parse(&CmdArgs::tokenize("gstats 5 0 0 0 23.50 -0.25"), 1);
        assert_eq!(rated.rating, Some((23.5, -0.25)));
    }

    #[test]
    fn topshots_parse_until_terminator() {
        let shots = parse_topshots(&CmdArgs::tokenize(
            "wbstats 5 2 30 100 4 1 9 23 7 10 20 2 0 5 0",
        ));
        assert_eq!(shots.len(), 2);
        assert_eq!(shots[0].weapon, 4);
        assert_eq!(shots[0].client, 2);
        assert!((shots[0].accuracy() - 30.0).abs() < 1e-4);
        assert_eq!(shots[1].weapon, 22);
        assert_eq!(shots[1].headshots, 5);
        assert!(parse_topshots(&CmdArgs::tokenize("wbstats 0")).is_empty());
    }

    #[test]
    fn vanilla_ws_uses_etmain_table_and_three_damage_fields() {
        // #236: vanilla `G_createStats`: MP40 (WS 3) and syringe (WS 14), then damage given /
        // received / team damage, then Battle Sense + Light Weapons points.
        let line = "ws 3 1 16392 40 160 7 4 11 5 5 0 0 0 1450 980 25 17 12 30";
        let ps = PlayerStats::parse_for(&CmdArgs::tokenize(line), 1, false);
        assert_eq!(ps.weapons.len(), 2);
        let mp40 = ps.weapons[0];
        assert_eq!(mp40.name(), "MP-40");
        assert_eq!((mp40.hits, mp40.shots, mp40.headshots), (40, 160, 11));
        assert!(mp40.has_headshots());
        let syringe = ps.weapons[1];
        assert_eq!(syringe.name(), "Syringe");
        assert!(syringe.is_syringe());
        let extra = ps.extra.unwrap();
        assert_eq!(
            (
                extra.damage_given,
                extra.damage_received,
                extra.team_damage_given
            ),
            (1450, 980, 25)
        );
        assert_eq!(extra.gibs, 0);
        assert_eq!(ps.skills, vec![(0, 12), (4, 30)]);
        assert_eq!(ps.rating, None);

        // No weapon rows: the server still sends the three damage fields.
        let idle = PlayerStats::parse_for(&CmdArgs::tokenize("gstats 2 0 0 0 0 0 1 40"), 1, false);
        assert!(idle.weapons.is_empty() && idle.extra.is_none());
        assert_eq!(idle.skills, vec![(0, 40)]);
    }

    #[test]
    fn atof_matches_c() {
        assert!((atof("87.5") - 87.5).abs() < 1e-6);
        assert!((atof("-0.25x") + 0.25).abs() < 1e-6);
        assert_eq!(atof("abc"), 0.0);
    }
}
