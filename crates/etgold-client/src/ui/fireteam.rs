//! Fireteams (#96, ET:Legacy `cg_fireteamoverlay.c`, `cg_fireteams.c`, `cg_servercmds.c`,
//! `cg_draw.c` `CG_DrawVote`, `cg_players.c` fireteam sprites).
//!
//! * Live fireteam overlay from `CS_FIRETEAMS` + `tinfo`: health, area names from the
//!   [`crate::ui::command_map::LocationTable`] (location files / `target_location`, grid
//!   fallback), `cg_fireteamOverlayStyle` `FT_*` flags, `cg_fireteamNameMaxChars` /
//!   `cg_fireteamNameAlign`, `cg_locations` / `cg_locationMaxChars`.
//! * `invitation` / `proposition` / `application` / `aft` / `aftc` / `aftj` prompts answered with
//!   `vote yes` / `vote no` (the vote keys, keyboard-only), and their status replies.
//! * `mp_fireteammsg` / `mp_fireteamadmin`: keyboard menus (`cg_fireteams.c` `ftMenuMode`,
//!   letters or `cg_quickMessageAlt` digits) drawn by the quick-message wheel, which also
//!   takes mouse clicks: `vsay_buddy` messages to the selected members (and the
//!   `wm_ftquickmessage[Alt]` voice menu), create / apply / leave / disband / privacy / invite /
//!   propose / kick / warn / admin. `mp_fireteamwindow` toggles the equivalent mouse-driven
//!   window.
//! * `selectbuddy <0..7|-1|-2>` selection and overhead fireteam sprites (`cg_fireteamSprites`,
//!   `cg_fireteamSpritesColor`, `cg_fireteamSpritesColorSelected`).

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::hash::{Hash, Hasher};

use bevy::prelude::*;
use bevy_egui::{EguiContexts, EguiPrimaryContextPass, egui};
use etgold_cgame::{
    CGameModule, CGameState, CS_FIRETEAMS, FireteamInfo, PlayerClass as CgClass, PlayerInfo,
    Team as CgTeam,
};
use etgold_cvar::{CmdArgs, CvarFlags, strip_colors};
use glam::Vec3;

use crate::bridge::ClientGameSession;
use crate::bridge::net_loop::LiveFrame;
use crate::bridge::viewmodels::ui_class;
use crate::cmd::{CommandRegistry, ForwardToServerCommand, LocalCommandEvent};
use crate::input::{InputKey, KeyBindTable};
use crate::ui::command_map::{CommandMapData, LocationTable, register_local_command};
use crate::ui::console::ConsolePrintEvent;
use crate::ui::hud_layout::HudLayout;
use crate::ui::quickmessage::{QmAction, QmItem, QmMenu, QuickMessageMenu};
use crate::ui::state::{CvarStore, FireteamViewModel, HudViewModel, UiOverlays, UiScreen};
use crate::ui::stats::UiServerCommand;
use crate::ui::theme::{
    egui_colors, et_button, et_cancel_button, et_ingame_frame, et_primary_button, et_subwindow,
    et_titlebar, quake_colored_layout_job,
};
use crate::ui::vfs_assets::{
    UiVfsImages, class_icon_path, egui_texture, fireteam_icon_path, register_egui_image,
};
use crate::ui::virtual_screen::{VRect, VirtualScreen};

/// Compact `fireteam` HUD component rectangle (640x480 virtual; auto-fits active members, #318).
pub const FIRETEAM_RECT: VRect = VRect::new(10.0, 10.0, 210.0, 76.0);
/// Stock `votetext` rectangle, also used for fireteam prompts.
pub const PROMPT_RECT: VRect = VRect::new(4.0, 202.0, 278.0, 28.0);
/// `MAX_FIRETEAM_MEMBERS` (ET:Legacy).
pub const MAX_FIRETEAM_MEMBERS: usize = 8;

/// `FT_LATCHED_CLASS`: show the class the member will respawn as.
pub const FT_LATCHED_CLASS: i32 = 1;
/// `FT_NO_HEADER`.
pub const FT_NO_HEADER: i32 = 1 << 1;
/// `FT_COLORLESS_NAME`.
pub const FT_COLORLESS_NAME: i32 = 1 << 2;
/// `FT_STATUS_COLOR_NAME`: name coloured by health status.
pub const FT_STATUS_COLOR_NAME: i32 = 1 << 3;
/// `FT_STATUS_COLOR_ROW`: row background coloured by health status.
pub const FT_STATUS_COLOR_ROW: i32 = 1 << 4;
/// `FT_SPAWN_POINT`: selected spawn point (local player).
pub const FT_SPAWN_POINT: i32 = 1 << 5;
/// `FT_SPAWN_POINT_LOC`: spawn point instead of the location.
pub const FT_SPAWN_POINT_LOC: i32 = 1 << 6;
/// `FT_HEALTH_TEXT`.
pub const FT_HEALTH_TEXT: i32 = 1 << 8;
/// `FT_MINI_HEALTH_BAR`.
pub const FT_MINI_HEALTH_BAR: i32 = 1 << 9;

/// `STAT_HEALTH`.
const STAT_HEALTH: usize = 0;
/// `ET_PLAYER`.
const ET_PLAYER: i32 = 1;
/// `EF_DEAD`.
const EF_DEAD: i32 = 0x0000_0001;

/// One overlay row.
#[derive(Debug, Clone, PartialEq)]
pub struct FireteamRow {
    /// Client slot.
    pub client: i32,
    /// Name (color codes).
    pub name: String,
    /// Current class.
    pub class: CgClass,
    /// Class after respawn.
    pub latched_class: CgClass,
    /// Health (`tinfo`), `<= 0` = wounded / dead.
    pub health: i32,
    /// Area / grid text.
    pub location: String,
    /// Fireteam leader.
    pub leader: bool,
    /// `selectbuddy` selected.
    pub selected: bool,
    /// Local player.
    pub is_local: bool,
}

/// `MAX_FIRETEAMS`.
pub const MAX_FIRETEAMS: u16 = 12;

/// `bg_fireteamNamesAllies`.
pub const FIRETEAM_NAMES_ALLIES: [&str; 6] = ["Able", "Baker", "Charlie", "Dog", "Easy", "Fox"];
/// `bg_fireteamNamesAxis`.
pub const FIRETEAM_NAMES_AXIS: [&str; 6] = ["Anton", "Bruno", "Casar", "Dora", "Emil", "Fritz"];

/// Parses one `CS_FIRETEAMS` slot. ET:Legacy servers send
/// `\id\<ident-1>\l\<leader>\p\<private>\c\<16 hex digit member bitmask>` (`id -1` = unused);
/// the name comes from the leader's team (`bg_fireteamNames*`). Other layouts fall back to
/// [`FireteamInfo::parse_configstring`].
#[must_use]
pub fn parse_fireteam_cs(
    slot: u8,
    raw: &str,
    players: &BTreeMap<i32, PlayerInfo>,
) -> Option<FireteamInfo> {
    let info = etgold_cvar::InfoString::parse(raw);
    let Some(mask) = info.get("c") else {
        return FireteamInfo::parse_configstring(slot, raw);
    };
    let atoi = |k: &str| info.get(k).map(etgold_cgame::objectives::c_atoi);
    let id = atoi("id")?;
    if id < 0 {
        return None;
    }
    let leader = atoi("l")?;
    let word = |range: std::ops::Range<usize>| {
        mask.get(range)
            .and_then(|h| u32::from_str_radix(h, 16).ok())
            .unwrap_or(0)
    };
    let (high, low) = (word(0..8), word(8..16));
    let members: Vec<i32> = (0..64)
        .filter(|&j| {
            if j < 32 {
                low & (1 << j) != 0
            } else {
                high & (1 << (j - 32)) != 0
            }
        })
        .collect();
    let team = players.get(&leader).map_or(CgTeam::Allies, |p| p.team);
    let names = if team == CgTeam::Axis {
        &FIRETEAM_NAMES_AXIS
    } else {
        &FIRETEAM_NAMES_ALLIES
    };
    Some(FireteamInfo {
        id: id as u8,
        name: names
            .get(id as usize)
            .copied()
            .unwrap_or("Fireteam")
            .to_owned(),
        team,
        leader_client_num: leader,
        members,
        private: atoi("p").is_some_and(|p| p != 0),
    })
}

/// Raw `CS_FIRETEAMS` strings tracked from the gamestate and `cs` commands, so member lists
/// follow the ET:Legacy bitmask format. The decoded table is cached and re-parsed only when a
/// fireteam configstring or a leader's team changes.
#[derive(Resource, Debug, Default)]
pub struct FireteamTable {
    raw: BTreeMap<u8, String>,
    gamestate_key: Option<(i32, i32)>,
    parsed: BTreeMap<u8, FireteamInfo>,
    dirty: bool,
    parse_count: u64,
}

impl FireteamTable {
    /// Stores slot `index - CS_FIRETEAMS` when `index` is a fireteam configstring.
    pub fn set_configstring(&mut self, index: u16, value: &str) {
        if (CS_FIRETEAMS..CS_FIRETEAMS + MAX_FIRETEAMS).contains(&index) {
            let slot = (index - CS_FIRETEAMS) as u8;
            if self.raw.get(&slot).is_some_and(|v| v == value) {
                return;
            }
            self.raw.insert(slot, value.to_owned());
            self.dirty = true;
        }
    }

    /// Forgets every tracked slot (new gamestate).
    fn clear_raw(&mut self) {
        if !self.raw.is_empty() {
            self.raw.clear();
            self.dirty = true;
        }
    }

    /// Whether the cached decode still matches the raw strings and the leaders' teams (the
    /// only player data [`parse_fireteam_cs`] reads).
    fn cache_valid(&self, state: &CGameState) -> bool {
        !self.dirty
            && self.parsed.values().all(|f| {
                state
                    .players
                    .get(&f.leader_client_num)
                    .map_or(CgTeam::Allies, |p| p.team)
                    == f.team
            })
    }

    fn parse_all(&self, state: &CGameState) -> BTreeMap<u8, FireteamInfo> {
        self.raw
            .iter()
            .filter_map(|(slot, raw)| Some((*slot, parse_fireteam_cs(*slot, raw, &state.players)?)))
            .collect()
    }

    /// Re-decodes the cached table when it is stale (once per configstring / team change).
    pub fn refresh(&mut self, state: &CGameState) {
        if self.raw.is_empty() {
            if !self.parsed.is_empty() {
                self.parsed.clear();
            }
            self.dirty = false;
            return;
        }
        if self.cache_valid(state) {
            return;
        }
        self.parsed = self.parse_all(state);
        self.dirty = false;
        self.parse_count += 1;
    }

    /// How many times the cached table was re-decoded (diagnostics / tests).
    #[must_use]
    pub const fn parse_count(&self) -> u64 {
        self.parse_count
    }

    /// Decoded fireteams; falls back to the cgame's table when nothing was tracked. Borrows the
    /// cache refreshed by [`track_fireteam_configstrings_system`]; decodes on the fly only if it
    /// is stale.
    #[must_use]
    pub fn fireteams<'a>(&'a self, state: &'a CGameState) -> Cow<'a, BTreeMap<u8, FireteamInfo>> {
        if self.raw.is_empty() {
            return Cow::Borrowed(&state.fireteams);
        }
        if self.cache_valid(state) {
            return Cow::Borrowed(&self.parsed);
        }
        Cow::Owned(self.parse_all(state))
    }
}

/// Keeps [`FireteamTable`] in sync with the gamestate and `cs` updates.
pub fn track_fireteam_configstrings_system(
    mut reader: MessageReader<UiServerCommand>,
    session: Res<ClientGameSession>,
    mut table: ResMut<FireteamTable>,
) {
    let gs = session.net.as_ref().and_then(|n| n.gamestate());
    let key = gs.map(|g| (g.checksum_feed, g.server_command_sequence));
    if key != table.gamestate_key {
        table.gamestate_key = key;
        table.clear_raw();
        if let Some(gs) = gs {
            for (&idx, value) in gs
                .configstrings
                .range(CS_FIRETEAMS..CS_FIRETEAMS + MAX_FIRETEAMS)
            {
                table.set_configstring(idx, value);
            }
        }
    }
    for UiServerCommand(text) in reader.read() {
        let args = CmdArgs::tokenize(text);
        if args.argv(0) == "cs"
            && let Ok(idx) = args.argv(1).parse::<u16>()
        {
            table.set_configstring(idx, &args.args_from(2));
        }
    }
    let state = &session.cgame.state;
    if !table.cache_valid(state) {
        table.refresh(state);
    }
}

/// The fireteam containing `client`.
#[must_use]
pub fn fireteam_of(fireteams: &BTreeMap<u8, FireteamInfo>, client: i32) -> Option<&FireteamInfo> {
    fireteams.values().find(|f| f.members.contains(&client))
}

/// `sortedFireTeamClients`: leader first, then the other members by slot (max 8).
#[must_use]
pub fn sorted_members(ft: &FireteamInfo) -> Vec<i32> {
    let mut rest: Vec<i32> = ft
        .members
        .iter()
        .copied()
        .filter(|&c| c != ft.leader_client_num)
        .collect();
    rest.sort_unstable();
    rest.dedup();
    let mut out = Vec::with_capacity(rest.len() + 1);
    if ft.members.contains(&ft.leader_client_num) {
        out.push(ft.leader_client_num);
    }
    out.extend(rest);
    out.truncate(MAX_FIRETEAM_MEMBERS);
    out
}

/// Builds the overlay rows for the local player's fireteam.
#[must_use]
pub fn build_rows(
    state: &CGameState,
    fireteams: &BTreeMap<u8, FireteamInfo>,
    locations: &LocationTable,
    loc_flags: i32,
    loc_max_chars: usize,
    selected: &BTreeSet<i32>,
    local_health: Option<i32>,
) -> Vec<FireteamRow> {
    let local = state.local_client_num;
    let Some(ft) = fireteam_of(fireteams, local) else {
        return Vec::new();
    };
    sorted_members(ft)
        .into_iter()
        .filter_map(|cid| {
            let p = state.players.get(&cid)?;
            let info = state.team_info.get(&cid);
            let health = match (cid == local, local_health, info) {
                (true, Some(h), _) => h,
                (_, _, Some(t)) => t.health,
                _ => 100,
            };
            let location = info
                .map(|t| locations.describe(t.location, loc_flags, loc_max_chars))
                .unwrap_or_default();
            Some(FireteamRow {
                client: cid,
                name: p.name.clone(),
                class: p.class,
                latched_class: p.latched_class,
                health,
                location,
                leader: cid == ft.leader_client_num,
                selected: selected.contains(&cid),
                is_local: cid == local,
            })
        })
        .collect()
}

/// `CG_SelectBuddy_f`: `0..7` toggles that position, `-1` clears, `-2` selects all.
pub fn apply_selectbuddy(selected: &mut BTreeSet<i32>, members: &[i32], pos: i32) {
    match pos {
        0..=7 => {
            if let Some(&cid) = members.get(pos as usize)
                && !selected.remove(&cid)
            {
                selected.insert(cid);
            }
        }
        -1 => selected.clear(),
        -2 => selected.extend(members.iter().copied()),
        _ => {}
    }
}

/// `CG_BuildSelectedFirteamString`: `"<count> <cid> ..."`, always including the sender.
#[must_use]
pub fn selected_buddy_string(members: &[i32], selected: &BTreeSet<i32>, local: i32) -> String {
    let mut ids: Vec<i32> = members
        .iter()
        .copied()
        .filter(|c| selected.contains(c))
        .collect();
    if ids.is_empty() {
        return "0".to_owned();
    }
    if !ids.contains(&local) {
        ids.push(local);
    }
    let list: Vec<String> = ids.iter().map(ToString::to_string).collect();
    format!("{} {}", ids.len(), list.join(" "))
}

/// `CG_BuddyVoiceChat_f`: `vsay_buddy -1 <CG_BuildSelectedFirteamString()> <id>`. `G_Voice_f`
/// ignores a `vsay_buddy` without the `<count> <clientnums...>` list; a count of `0` (nothing
/// selected) addresses the whole fireteam.
#[must_use]
pub fn vsay_buddy_command(
    members: &[i32],
    selected: &BTreeSet<i32>,
    local: i32,
    id: &str,
) -> String {
    format!(
        "vsay_buddy -1 {} {id}",
        selected_buddy_string(members, selected, local)
    )
}

/// `PM_INTERMISSION` (`pmtype_t`).
const PM_INTERMISSION: i32 = 5;

/// Truncates to `max` visible characters, keeping `^x` color codes (`cg_fireteamNameMaxChars`).
#[must_use]
pub fn truncate_visible(name: &str, max: usize) -> String {
    if max == 0 {
        return name.to_owned();
    }
    let mut out = String::new();
    let mut visible = 0;
    let mut chars = name.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '^'
            && let Some(&code) = chars.peek()
            && code != '^'
        {
            out.push(c);
            out.push(code);
            chars.next();
            continue;
        }
        if visible == max {
            break;
        }
        out.push(c);
        visible += 1;
    }
    out
}

/// `cg_fireteamNameAlign`: `0` left, `1` right (pads to `width` visible characters).
#[must_use]
pub fn align_name(name: &str, width: usize, align: i32) -> String {
    let visible = etgold_cvar::strip_colors(name).chars().count();
    if width == 0 || visible >= width {
        return name.to_owned();
    }
    let pad = " ".repeat(width - visible);
    if align == 1 {
        format!("{pad}{name}")
    } else {
        format!("{name}^7{pad}")
    }
}

/// Health status colour (`FT_STATUS_COLOR_*`, `FT_HEALTH_*`).
#[must_use]
pub fn status_color(health: i32) -> egui::Color32 {
    if health <= 0 {
        egui_colors::ACCENT_CRIMSON
    } else if health < 40 {
        egui::Color32::from_rgb(0xe8, 0x9a, 0x2a)
    } else if health < 80 {
        egui_colors::ACCENT_GOLD
    } else {
        egui::Color32::WHITE
    }
}

/// `Q_ParseColor`: color names, `0xRRGGBB[AA]`, or `"r g b [a]"` (`0..1`, or `0..255`).
#[must_use]
pub fn parse_color(s: &str) -> Option<[u8; 4]> {
    let t = s.trim();
    let named = match t.to_ascii_lowercase().as_str() {
        "white" => Some([255, 255, 255, 255]),
        "black" => Some([0, 0, 0, 255]),
        "red" => Some([255, 0, 0, 255]),
        "green" => Some([0, 255, 0, 255]),
        "blue" => Some([0, 0, 255, 255]),
        "yellow" => Some([255, 255, 0, 255]),
        "magenta" => Some([255, 0, 255, 255]),
        "cyan" => Some([0, 255, 255, 255]),
        "orange" => Some([255, 127, 0, 255]),
        "mdred" => Some([127, 0, 0, 255]),
        "mdgreen" => Some([0, 127, 0, 255]),
        "dkgreen" => Some([0, 51, 0, 255]),
        "mdcyan" => Some([0, 127, 127, 255]),
        "mdyellow" => Some([127, 127, 0, 255]),
        "mdorange" => Some([127, 63, 0, 255]),
        "mdblue" => Some([0, 0, 127, 255]),
        "ltgrey" | "ltgray" => Some([191, 191, 191, 255]),
        "mdgrey" | "mdgray" => Some([127, 127, 127, 255]),
        "dkgrey" | "dkgray" => Some([63, 63, 63, 255]),
        _ => None,
    };
    if named.is_some() {
        return named;
    }
    if let Some(hex) = t
        .strip_prefix("0x")
        .or_else(|| t.strip_prefix("0X"))
        .or_else(|| t.strip_prefix('#'))
    {
        let v = u32::from_str_radix(hex, 16).ok()?;
        return match hex.len() {
            6 => Some([(v >> 16) as u8, (v >> 8) as u8, v as u8, 255]),
            8 => Some([(v >> 24) as u8, (v >> 16) as u8, (v >> 8) as u8, v as u8]),
            _ => None,
        };
    }
    let vals: Vec<f32> = t
        .split_whitespace()
        .filter_map(|v| v.parse().ok())
        .collect();
    if vals.len() < 3 {
        return None;
    }
    let to_u8 = |v: f32| {
        if vals.iter().take(3).any(|&x| x > 1.0) {
            v.clamp(0.0, 255.0) as u8
        } else {
            (v.clamp(0.0, 1.0) * 255.0).round() as u8
        }
    };
    let a = vals.get(3).map_or(255, |&a| {
        if a > 1.0 {
            a.clamp(0.0, 255.0) as u8
        } else {
            (a.clamp(0.0, 1.0) * 255.0).round() as u8
        }
    });
    Some([to_u8(vals[0]), to_u8(vals[1]), to_u8(vals[2]), a])
}

/// Pending fireteam request answered with `vote yes` / `vote no`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FireteamPromptKind {
    /// `invitation <cid>`: join `cid`'s fireteam.
    Invitation(i32),
    /// `proposition <proposed> <by>`: `by` proposes inviting `proposed`.
    Proposition(i32, i32),
    /// `application <cid>`: `cid` applies to join our fireteam.
    Application(i32),
    /// `aft -1`: make the fireteam private.
    AutoPrivate,
    /// `aftc -1`: create a fireteam.
    AutoCreate,
    /// `aftj -1`: join a fireteam.
    AutoJoin,
}

/// Parsed fireteam server notice.
#[derive(Debug, Clone, PartialEq)]
pub enum FireteamNotice {
    /// A request to answer, with its lifetime in seconds.
    Prompt(FireteamPromptKind, f64),
    /// A status line, with its lifetime in seconds.
    Status(String, f64),
}

fn status_text(what: &str, code: i32) -> Option<String> {
    let s = match code {
        -1 => "has been submitted",
        -2 if what == "application" => "failed",
        -2 => "was rejected",
        -3 if what == "application" => "has been approved",
        -3 => "was accepted",
        -4 => "reply has been sent",
        _ => return None,
    };
    Some(format!("Your {what} {s}"))
}

/// Parses `invitation` / `proposition` / `application` / `aft` / `aftc` / `aftj`.
#[must_use]
pub fn parse_fireteam_notice(args: &CmdArgs) -> Option<FireteamNotice> {
    let n = |i: usize| etgold_cgame::objectives::c_atoi(args.argv(i));
    let head = args.argv(0);
    Some(match head {
        "invitation" | "application" | "proposition" => {
            let a = n(1);
            if a >= 0 {
                let kind = match head {
                    "invitation" => FireteamPromptKind::Invitation(a),
                    "application" => FireteamPromptKind::Application(a),
                    _ => FireteamPromptKind::Proposition(a, n(2)),
                };
                FireteamNotice::Prompt(kind, 20.0)
            } else {
                FireteamNotice::Status(status_text(head, a)?, 10.0)
            }
        }
        "aft" | "aftc" | "aftj" => match n(1) {
            -1 => FireteamNotice::Prompt(
                match head {
                    "aft" => FireteamPromptKind::AutoPrivate,
                    "aftc" => FireteamPromptKind::AutoCreate,
                    _ => FireteamPromptKind::AutoJoin,
                },
                20.0,
            ),
            -2 => FireteamNotice::Status("Response Sent".to_owned(), 10.0),
            _ => return None,
        },
        _ => return None,
    })
}

/// Prompt question text (`CG_DrawVote`).
#[must_use]
pub fn prompt_text(kind: FireteamPromptKind, state: &CGameState) -> String {
    let name = |c: i32| {
        state
            .players
            .get(&c)
            .map_or_else(|| format!("#{c}"), |p| p.name.clone())
    };
    match kind {
        FireteamPromptKind::Invitation(c) => format!(
            "Accept ^7{}^7's invitation to join their fireteam?",
            name(c)
        ),
        FireteamPromptKind::Application(c) => format!(
            "Accept ^7{}^7's application to join your fireteam?",
            name(c)
        ),
        FireteamPromptKind::Proposition(proposed, by) => format!(
            "Accept ^7{}^7's proposition to invite ^7{}^7 to join your fireteam?",
            name(by),
            name(proposed)
        ),
        FireteamPromptKind::AutoPrivate => "Make Fireteam private?".to_owned(),
        FireteamPromptKind::AutoCreate => "Create a Fireteam?".to_owned(),
        FireteamPromptKind::AutoJoin => "Join a Fireteam?".to_owned(),
    }
}

/// Fireteam UI state.
#[derive(Resource, Debug, Default)]
pub struct FireteamUiState {
    /// `selectbuddy` selection (client slots).
    pub selected: BTreeSet<i32>,
    /// Pending request and its expiry (real seconds).
    pub prompt: Option<(FireteamPromptKind, f64)>,
    /// Status line and its expiry.
    pub status: Option<(String, f64)>,
    /// Mouse-driven fireteam window open (`mp_fireteamwindow`, or the `Z` / `0` item of the
    /// keyboard `mp_fireteamadmin` menu).
    pub show_menu: bool,
}

/// Fireteam commands.
pub const FIRETEAM_COMMANDS: &[(&str, &str)] = &[
    (
        "selectbuddy",
        "Selects fireteam members: selectbuddy <0-7|-1 none|-2 all>",
    ),
    (
        "mp_fireteamadmin",
        "Opens the keyboard fireteam admin menu.",
    ),
    (
        "mp_fireteammsg",
        "Opens the keyboard fireteam message menu.",
    ),
    (
        "mp_fireteamwindow",
        "Toggles the mouse-driven fireteam window.",
    ),
];

/// `Startup`: fireteam commands and cvars.
pub fn register_fireteam_system(
    registry: Option<ResMut<CommandRegistry>>,
    mut cvars: ResMut<CvarStore>,
) {
    if let Some(mut reg) = registry {
        for (name, desc) in FIRETEAM_COMMANDS {
            register_local_command(&mut reg, name, desc);
        }
    }
    let reg = &mut cvars.0;
    for (name, value) in [
        ("cg_locations", "3"),
        ("cg_locationMaxChars", "0"),
        ("cg_fireteamNameMaxChars", "0"),
        ("cg_fireteamNameAlign", "0"),
        ("cg_fireteamSprites", "1"),
        ("cg_fireteamSpritesColor", "Green"),
        ("cg_fireteamSpritesColorSelected", "Red"),
        ("cg_fireteamOverlayStyle", "256"),
    ] {
        let _ = reg.register(name, value, CvarFlags::ARCHIVE);
    }
}

/// Handles `selectbuddy`, the menu commands, fireteam server notices and vote answers.
#[allow(clippy::too_many_arguments)]
pub fn handle_fireteam_system(
    mut commands: MessageReader<LocalCommandEvent>,
    mut server: MessageReader<UiServerCommand>,
    time: Res<Time<Real>>,
    session: Res<ClientGameSession>,
    table: Res<FireteamTable>,
    screen: Option<Res<State<UiScreen>>>,
    mut ui: ResMut<FireteamUiState>,
    mut forward: MessageWriter<ForwardToServerCommand>,
    mut console: MessageWriter<ConsolePrintEvent>,
    (cvars, mut qm): (Option<Res<CvarStore>>, Option<ResMut<QuickMessageMenu>>),
) {
    // Fireteams only exist in a live match (`MainMenu` / `ServerBrowser` skip the work).
    if screen.is_some_and(|s| *s.get() != UiScreen::InGame) {
        return;
    }
    let now = time.elapsed_secs_f64();
    let state = &session.cgame.state;
    let need_members = !commands.is_empty() || !ui.selected.is_empty();
    let members = if need_members {
        fireteam_of(&table.fireteams(state), state.local_client_num)
            .map(sorted_members)
            .unwrap_or_default()
    } else {
        Vec::new()
    };
    for ev in commands.read() {
        match ev.name().as_str() {
            "selectbuddy" if !members.is_empty() => {
                let pos = etgold_cgame::objectives::c_atoi(ev.0.argv(1));
                apply_selectbuddy(&mut ui.selected, &members, pos);
            }
            // Keyboard menus drawn and driven by the quick-message menu, so mouse look stays
            // captured (`CG_EventHandling(CGAME_EVENT_FIRETEAMMSG)`); a second press closes.
            name @ ("mp_fireteamadmin" | "mp_fireteammsg") => {
                let Some(qm) = qm.as_deref_mut() else {
                    continue;
                };
                if qm.open.is_some() {
                    qm.open = None;
                    continue;
                }
                let alt = cvars
                    .as_deref()
                    .and_then(|c| c.0.get_bool("cg_quickMessageAlt"))
                    .unwrap_or(false);
                let fireteams = table.fireteams(state);
                if name == "mp_fireteammsg" {
                    if let Some(menus) =
                        fireteam_message_menus(state, &fireteams, &ui.selected, alt)
                    {
                        qm.open_dynamic(menus, FT_MSG_MENU);
                    }
                } else if let Some(menus) = fireteam_admin_menus(state, &fireteams, alt) {
                    qm.open_dynamic(menus, FT_ADMIN_MENU);
                }
            }
            "mp_fireteamwindow" => ui.show_menu = !ui.show_menu,
            // `VoiceFireTeamChat <id>` (also `wm_ftsayPlayerClass`), validated and dispatched by
            // the audio command handler.
            "voicefireteamchat" => {
                let intermission = session
                    .cgame
                    .interpolator
                    .snap()
                    .map(|s| s.player_state.pm_type == PM_INTERMISSION);
                let on_team = state
                    .players
                    .get(&state.local_client_num)
                    .is_some_and(|p| matches!(p.team, CgTeam::Axis | CgTeam::Allies));
                if intermission == Some(false) && !on_team {
                    console.write(ConsolePrintEvent(
                        "Can't buddy voice chat as a spectator.".to_owned(),
                    ));
                    continue;
                }
                let cmd = vsay_buddy_command(
                    &members,
                    &ui.selected,
                    state.local_client_num,
                    ev.0.argv(1),
                );
                forward.write(ForwardToServerCommand(cmd));
            }
            // Answering through the vote keys.
            "vote" => ui.prompt = None,
            _ => {}
        }
    }
    for UiServerCommand(text) in server.read() {
        match parse_fireteam_notice(&CmdArgs::tokenize(text)) {
            Some(FireteamNotice::Prompt(kind, ttl)) => ui.prompt = Some((kind, now + ttl)),
            Some(FireteamNotice::Status(line, ttl)) => {
                ui.status = Some((line, now + ttl));
                ui.prompt = None;
            }
            None => {}
        }
    }
    if ui.prompt.is_some_and(|(_, t)| now > t) {
        ui.prompt = None;
    }
    if ui.status.as_ref().is_some_and(|(_, t)| now > *t) {
        ui.status = None;
    }
    if ui.selected.iter().any(|c| !members.contains(c)) {
        ui.selected.retain(|c| members.contains(c));
    }
}

fn icon(ui: &mut egui::Ui, tex: egui::TextureId, size: f32) {
    ui.add(egui::Image::new(egui::load::SizedTexture::new(
        tex,
        egui::vec2(size, size),
    )));
}

/// Resolves the active HUD scale (`cg_hudScale` cvar / [`HudViewModel::hud_scale`]) so the
/// fireteam overlay aligns with `hud_editor` when `cg_hudScale != 1.0`.
#[must_use]
pub fn fireteam_hud_scale(cvars: &etgold_cvar::CvarRegistry, hud: Option<&HudViewModel>) -> f32 {
    let cvar = cvars
        .get_f32("cg_hudScale")
        .filter(|s| s.is_finite() && *s > 0.0);
    let vm = hud
        .map(|h| h.hud_scale)
        .filter(|s| s.is_finite() && *s > 0.0);
    match (cvar, vm) {
        (Some(c), _) if (c - 1.0).abs() > f32::EPSILON => c,
        (_, Some(v)) if (v - 1.0).abs() > f32::EPSILON => v,
        (Some(c), _) => c,
        (None, Some(v)) => v,
        (None, None) => 1.0,
    }
}

/// `gfx/hud/fireteam/fireteam{id + 1}` without a per-frame `format!`.
const FIRETEAM_ICON_PATHS: [&str; MAX_FIRETEAMS as usize] = [
    "gfx/hud/fireteam/fireteam1",
    "gfx/hud/fireteam/fireteam2",
    "gfx/hud/fireteam/fireteam3",
    "gfx/hud/fireteam/fireteam4",
    "gfx/hud/fireteam/fireteam5",
    "gfx/hud/fireteam/fireteam6",
    "gfx/hud/fireteam/fireteam7",
    "gfx/hud/fireteam/fireteam8",
    "gfx/hud/fireteam/fireteam9",
    "gfx/hud/fireteam/fireteam10",
    "gfx/hud/fireteam/fireteam11",
    "gfx/hud/fireteam/fireteam12",
];

/// Signature of every [`build_rows`] input, so the live rows (location lookups, name clones)
/// are rebuilt only when something they show changes.
#[must_use]
pub fn rows_signature(
    state: &CGameState,
    fireteams: &BTreeMap<u8, FireteamInfo>,
    loc_flags: i32,
    loc_max_chars: usize,
    selected: &BTreeSet<i32>,
    local_health: Option<i32>,
) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    let local = state.local_client_num;
    local.hash(&mut h);
    loc_flags.hash(&mut h);
    loc_max_chars.hash(&mut h);
    local_health.hash(&mut h);
    selected.hash(&mut h);
    if let Some(ft) = fireteam_of(fireteams, local) {
        ft.leader_client_num.hash(&mut h);
        ft.members.hash(&mut h);
        for cid in &ft.members {
            if let Some(p) = state.players.get(cid) {
                p.name.hash(&mut h);
                (p.class as u8).hash(&mut h);
                (p.latched_class as u8).hash(&mut h);
            }
            if let Some(t) = state.team_info.get(cid) {
                t.health.hash(&mut h);
                t.location.to_array().map(f32::to_bits).hash(&mut h);
            }
        }
    } else {
        u64::MAX.hash(&mut h);
    }
    h.finish()
}

/// Precomputed display strings for one fireteam overlay row.
#[derive(Default)]
struct FormattedFireteamRow {
    name: String,
    health: String,
    location: String,
}

/// Invalidating key for [`FireteamRenderCache::formatted_rows`].
#[derive(PartialEq, Eq)]
struct RowFormatKey {
    rows_key: u64,
    fmt_style: i32,
    name_max: usize,
    name_align: i32,
    selected_spawn_point: u8,
    spawn_name: String,
}

fn format_fireteam_rows(
    out: &mut Vec<FormattedFireteamRow>,
    rows: &[FireteamRow],
    style: i32,
    name_max: usize,
    name_align: i32,
    spawn_name: &str,
) {
    out.resize_with(rows.len(), FormattedFireteamRow::default);
    let strip_name = style & (FT_COLORLESS_NAME | FT_STATUS_COLOR_NAME) != 0;
    let show_spawn = style & (FT_SPAWN_POINT | FT_SPAWN_POINT_LOC) != 0;
    let spawn_only = style & FT_SPAWN_POINT_LOC != 0;
    for (slot, row) in out.iter_mut().zip(rows) {
        let mut name = align_name(&truncate_visible(&row.name, name_max), name_max, name_align);
        if strip_name {
            name = etgold_cvar::strip_colors(&name);
        }
        slot.name = name;
        slot.health.clear();
        let _ =
            std::fmt::Write::write_fmt(&mut slot.health, format_args!("{:>3}", row.health.max(0)));
        slot.location.clear();
        if show_spawn && row.is_local {
            if spawn_only {
                slot.location.push_str(spawn_name);
            } else {
                let _ = std::fmt::Write::write_fmt(
                    &mut slot.location,
                    format_args!("{} [{spawn_name}]", row.location),
                );
            }
        } else {
            slot.location.push_str(&row.location);
        }
    }
}

/// Cached overlay rows, formatted row strings, egui textures and sprite colours for
/// [`render_fireteam_system`].
#[derive(Default)]
pub struct FireteamRenderCache {
    rows_key: Option<u64>,
    rows: Vec<FireteamRow>,
    formatted_rows: Vec<FormattedFireteamRow>,
    row_fmt_key: Option<RowFormatKey>,
    header_source: String,
    header_text: String,
    class_tex_synced: bool,
    class_tex: [Option<egui::TextureId>; 5],
    ft_tex_key: Option<(Option<u8>, String)>,
    ft_tex: Option<egui::TextureId>,
    sprite_tex: Option<Option<egui::TextureId>>,
    sprite_colors: Option<(u64, [u8; 4], [u8; 4])>,
}

/// Draws the fireteam overlay, prompts, the admin / message menu and overhead sprites.
#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
pub fn render_fireteam_system(
    mut contexts: EguiContexts,
    screen: Res<State<UiScreen>>,
    overlays: Res<UiOverlays>,
    debriefing: Option<Res<crate::ui::debriefing::DebriefingState>>,
    frame: Res<LiveFrame>,
    session: Res<ClientGameSession>,
    cvars: Res<CvarStore>,
    hud: Option<Res<HudViewModel>>,
    layout: Option<Res<HudLayout>>,
    map: Res<CommandMapData>,
    images: Res<UiVfsImages>,
    fallback: Res<FireteamViewModel>,
    // Paired to stay within Bevy's 16 system-parameter limit.
    (table, mut cache): (Res<FireteamTable>, Local<FireteamRenderCache>),
    (mut ui_state, binds): (ResMut<FireteamUiState>, Option<Res<KeyBindTable>>),
    mut forward: MessageWriter<ForwardToServerCommand>,
    cameras: Query<
        (&Camera, &GlobalTransform),
        (
            With<Camera3d>,
            Without<crate::render::SkyPortalCamera>,
            Without<crate::render::multiview::MultiviewCamera>,
        ),
    >,
) {
    let cache = &mut *cache;
    if images.is_changed() {
        cache.class_tex_synced = false;
        cache.ft_tex_key = None;
    }
    if map.is_changed() {
        cache.rows_key = None;
        cache.row_fmt_key = None;
        cache.sprite_tex = None;
    }
    if *screen.get() != UiScreen::InGame {
        return;
    }
    let state = &session.cgame.state;
    let cv_i = |n: &str, d: i32| cvars.0.get_i32(n).unwrap_or(d);
    let fireteams = table.fireteams(state);
    let ft = fireteam_of(&fireteams, state.local_client_num);
    let debrief_open = debriefing.as_deref().is_some_and(|d| d.show);
    let ft_placement = layout
        .as_ref()
        .map_or(Some(crate::ui::hud::HudAnchor::auto(FIRETEAM_RECT)), |l| {
            l.place("fireteam", FIRETEAM_RECT)
        });
    let has_rows = if frame.active {
        ft.is_some_and(|f| !f.members.is_empty())
    } else {
        !fallback.members.is_empty()
    };
    let draw_overlay = has_rows
        && !overlays.show_limbo
        && !overlays.show_scoreboard
        && !debrief_open
        && ft_placement.is_some();
    let draw_prompt = ui_state.prompt.is_some();
    let draw_status = ui_state.status.is_some();
    let draw_menu = ui_state.show_menu;
    let draw_sprites = frame.active
        && cv_i("cg_fireteamSprites", 1) != 0
        && ft.is_some_and(|f| f.members.len() > 1);
    if !draw_overlay && !draw_prompt && !draw_status && !draw_menu && !draw_sprites {
        return;
    }

    let style = cv_i("cg_fireteamOverlayStyle", FT_HEALTH_TEXT);
    let ft_name: &str = ft.map_or(fallback.fireteam_name.as_str(), |f| f.name.as_str());
    let name_max = cv_i("cg_fireteamNameMaxChars", 0).max(0) as usize;
    let name_align = cv_i("cg_fireteamNameAlign", 0);
    let fmt_style =
        style & (FT_COLORLESS_NAME | FT_STATUS_COLOR_NAME | FT_SPAWN_POINT | FT_SPAWN_POINT_LOC);
    let sp = state.limbo.selected_spawn_point;
    let spawn_name: &str = if fmt_style & (FT_SPAWN_POINT | FT_SPAWN_POINT_LOC) != 0 {
        sp.checked_sub(1)
            .and_then(|slot| state.spawn_points.get(&slot))
            .map_or("Auto Pick", |s| s.name.as_str())
    } else {
        ""
    };

    let mut fallback_rows: Vec<FireteamRow> = Vec::new();
    let mut fallback_formatted: Vec<FormattedFireteamRow> = Vec::new();
    let use_live_rows = draw_overlay && frame.active;
    if use_live_rows {
        let ps = session.cgame.prediction.predicted_player_state();
        let local_health = Some(ps.stats.get(STAT_HEALTH).copied().map_or(0, i32::from));
        let loc_flags = cv_i("cg_locations", 3);
        let loc_max = cv_i("cg_locationMaxChars", 0).max(0) as usize;
        let key = rows_signature(
            state,
            &fireteams,
            loc_flags,
            loc_max,
            &ui_state.selected,
            local_health,
        );
        // Location table reloads (new map / VFS) also invalidate the cached area names.
        let rows_rebuilt = if cache.rows_key != Some(key) {
            cache.rows = build_rows(
                state,
                &fireteams,
                &map.locations,
                loc_flags,
                loc_max,
                &ui_state.selected,
                local_health,
            );
            cache.rows_key = Some(key);
            true
        } else {
            false
        };
        let fmt_stale = rows_rebuilt
            || cache.row_fmt_key.as_ref().is_none_or(|k| {
                k.rows_key != key
                    || k.fmt_style != fmt_style
                    || k.name_max != name_max
                    || k.name_align != name_align
                    || k.selected_spawn_point != sp
                    || k.spawn_name != spawn_name
            });
        if fmt_stale {
            format_fireteam_rows(
                &mut cache.formatted_rows,
                &cache.rows,
                style,
                name_max,
                name_align,
                spawn_name,
            );
            cache.row_fmt_key = Some(RowFormatKey {
                rows_key: key,
                fmt_style,
                name_max,
                name_align,
                selected_spawn_point: sp,
                spawn_name: spawn_name.to_owned(),
            });
        }
    } else if draw_overlay {
        fallback_rows = fallback
            .members
            .iter()
            .enumerate()
            .map(|(i, m)| FireteamRow {
                client: i as i32,
                name: m.name.clone(),
                class: CgClass::from_i32(m.class as i32).unwrap_or_default(),
                latched_class: CgClass::from_i32(m.class as i32).unwrap_or_default(),
                health: m.health,
                location: m.location.clone(),
                leader: m.is_leader,
                selected: false,
                is_local: false,
            })
            .collect();
        format_fireteam_rows(
            &mut fallback_formatted,
            &fallback_rows,
            style,
            name_max,
            name_align,
            spawn_name,
        );
    }

    let overlay_has_rows = if use_live_rows {
        !cache.rows.is_empty()
    } else if draw_overlay {
        !fallback_rows.is_empty()
    } else {
        false
    };

    // Cached egui textures (invalidated on `images.is_changed()` / fireteam change).
    if draw_overlay && overlay_has_rows {
        if cache.header_text.is_empty() || cache.header_source != ft_name {
            cache.header_source.clear();
            cache.header_source.push_str(ft_name);
            cache.header_text.clear();
            cache.header_text.push_str("FIRETEAM: ");
            for ch in ft_name.chars() {
                cache.header_text.push(ch.to_ascii_uppercase());
            }
        }
        if !cache.class_tex_synced {
            for (slot, class) in cache.class_tex.iter_mut().zip([
                CgClass::Soldier,
                CgClass::Medic,
                CgClass::Engineer,
                CgClass::FieldOps,
                CgClass::CovertOps,
            ]) {
                *slot = egui_texture(&mut contexts, &images, class_icon_path(ui_class(class)))
                    .map(|(tex, _)| tex);
            }
            cache.class_tex_synced = true;
        }
        let ft_id = ft.map(|f| f.id);
        let ft_tex_stale = cache
            .ft_tex_key
            .as_ref()
            .is_none_or(|(id, name)| *id != ft_id || (ft_id.is_none() && name != ft_name));
        if ft_tex_stale {
            cache.ft_tex = match ft.and_then(|f| FIRETEAM_ICON_PATHS.get(usize::from(f.id))) {
                Some(path) => egui_texture(&mut contexts, &images, path),
                None => ft
                    .map(|f| format!("gfx/hud/fireteam/fireteam{}", u32::from(f.id) + 1))
                    .or_else(|| fireteam_icon_path(ft_name))
                    .and_then(|p| egui_texture(&mut contexts, &images, &p)),
            }
            .map(|(t, _)| t);
            cache.ft_tex_key = Some((
                ft_id,
                if ft_id.is_none() {
                    ft_name.to_owned()
                } else {
                    String::new()
                },
            ));
        }
    }
    let sprite_tex = if draw_sprites {
        *cache.sprite_tex.get_or_insert_with(|| {
            map.icons
                .get("sprites/fireteam")
                .map(|img| register_egui_image(&mut contexts, &img.egui_handle))
        })
    } else {
        None
    };

    let Ok(ctx) = contexts.ctx_mut() else {
        return;
    };
    let content = ctx.content_rect();
    let hud_scale = fireteam_hud_scale(&cvars.0, hud.as_deref());
    let vs = VirtualScreen::new(content.width(), content.height(), hud_scale);
    let ts = (vs.scale / 2.0).clamp(0.6, 2.0);

    // Overlay (honors `HudLayout` edits from `edithud` for `"fireteam"` and `cg_hudScale`).
    if draw_overlay
        && overlay_has_rows
        && let Some(anchor) = ft_placement
    {
        let r = vs.to_screen(anchor.rect, anchor.h, anchor.v);
        let (rows, formatted_rows): (&[FireteamRow], &[FormattedFireteamRow]) = if use_live_rows {
            (&cache.rows, &cache.formatted_rows)
        } else {
            (&fallback_rows, &fallback_formatted)
        };
        let header_text = cache.header_text.as_str();
        let class_tex = &cache.class_tex;
        let ft_tex = cache.ft_tex;
        egui::Area::new(egui::Id::new("etgold_fireteam_overlay"))
            .fixed_pos(egui::pos2(content.min.x + r.x, content.min.y + r.y))
            .order(egui::Order::Middle)
            .interactable(false)
            .show(ctx, |ui| {
                let max_w = r.w.max(120.0);
                ui.set_max_width(max_w);
                egui::Frame::new()
                    .fill(egui::Color32::from_rgba_unmultiplied(0x29, 0x33, 0x2b, 128))
                    .stroke(egui::Stroke::new(1.0, egui_colors::ET_BORDER))
                    .corner_radius(egui::CornerRadius::ZERO)
                    .inner_margin(egui::Margin::symmetric(5, 3))
                    .show(ui, |ui| {
                        ui.set_max_width((max_w - 10.0).max(110.0));
                        ui.spacing_mut().item_spacing.y = 1.5;
                        if style & FT_NO_HEADER == 0 {
                            ui.horizontal(|ui| {
                                if let Some(tex) = ft_tex {
                                    icon(ui, tex, 12.0 * ts);
                                }
                                ui.label(
                                    egui::RichText::new(header_text)
                                        .strong()
                                        .size(10.5 * ts)
                                        .color(egui_colors::ACCENT_GOLD),
                                );
                                if ft.is_some_and(|f| f.private) {
                                    ui.label(
                                        egui::RichText::new("(private)")
                                            .size(9.5 * ts)
                                            .color(egui_colors::TEXT_MUTED),
                                    );
                                }
                            });
                        }
                        for (row, formatted) in rows.iter().zip(formatted_rows) {
                            fireteam_row(ui, row, formatted, style, ts, class_tex);
                        }
                    });
            });
    }

    // Prompt / status (vote text area). Keyboard-only like `CG_DrawVote`: answered with the
    // vote keys while mouse look stays captured, so no unclickable buttons are drawn.
    if let Some((kind, _)) = ui_state.prompt {
        let key_for = |command: &str, fallback: &'static str| {
            binds
                .as_deref()
                .and_then(|b| b.key_for_command(command))
                .map_or(fallback, InputKey::to_quake_name)
        };
        let prompt_keys = (key_for("vote yes", "F1"), key_for("vote no", "F2"));
        let r = vs.to_screen_auto(PROMPT_RECT);
        egui::Area::new(egui::Id::new("etgold_fireteam_prompt"))
            .fixed_pos(egui::pos2(content.min.x + r.x, content.min.y + r.y))
            .order(egui::Order::Foreground)
            .interactable(false)
            .show(ctx, |ui| {
                et_ingame_frame().show(ui, |ui| {
                    ui.label(quake_colored_layout_job(
                        &prompt_text(kind, state),
                        egui::FontId::proportional(12.0 * ts),
                        egui_colors::ACCENT_GOLD,
                    ));
                    ui.add_space(3.0);
                    crate::ui::input_hints::render_input_hint_row(
                        ui,
                        &[(prompt_keys.0, "Yes"), (prompt_keys.1, "No")],
                        10.5 * ts,
                    );
                });
            });
    } else if let Some((line, _)) = &ui_state.status {
        let r = vs.to_screen_auto(PROMPT_RECT);
        let painter = ctx.layer_painter(egui::LayerId::new(
            egui::Order::Foreground,
            egui::Id::new("etgold_ft_status"),
        ));
        let font = egui::FontId::proportional(12.0 * ts);
        let galley = painter.layout_no_wrap(line.clone(), font, egui_colors::ACCENT_GOLD);
        let pos = egui::pos2(content.min.x + r.x, content.min.y + r.y);
        let bg_rect = egui::Rect::from_min_size(
            pos - egui::vec2(6.0, 3.0),
            galley.size() + egui::vec2(12.0, 6.0),
        );
        painter.rect_filled(
            bg_rect,
            egui::CornerRadius::ZERO,
            egui_colors::ET_WINDOW_INGAME_BG,
        );
        painter.rect_stroke(
            bg_rect,
            egui::CornerRadius::ZERO,
            egui::Stroke::new(1.0, egui_colors::ET_BORDER),
            egui::StrokeKind::Inside,
        );
        painter.galley(pos, galley, egui_colors::ACCENT_GOLD);
    }

    // Admin / message menu (ET:Legacy sharp-bordered olive-slate chrome).
    if ui_state.show_menu {
        let mut close = ctx.input(|i| i.key_pressed(egui::Key::Escape));
        let mut sends: Vec<String> = Vec::new();
        let max_h = (content.height() - 80.0).clamp(240.0, 520.0);
        egui::Window::new("FIRETEAM")
            .id(egui::Id::new("etgold_fireteam_menu"))
            .title_bar(false)
            .frame(et_ingame_frame())
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::LEFT_CENTER, egui::vec2(16.0, 0.0))
            .default_width(300.0)
            .max_height(max_h)
            .show(ctx, |ui| {
                et_titlebar(ui, "FIRETEAM", |ui| {
                    if et_cancel_button(ui, "X", egui::vec2(22.0, 18.0)).clicked() {
                        close = true;
                    }
                });
                ui.add_space(6.0);
                egui::ScrollArea::vertical()
                    .id_salt("etgold_fireteam_menu_scroll")
                    .max_height((max_h - 46.0).max(160.0))
                    .show(ui, |ui| {
                        fireteam_menu(ui, state, &fireteams, &ui_state.selected, &mut sends);
                    });
            });
        if close {
            ui_state.show_menu = false;
        }
        for s in sends {
            forward.write(ForwardToServerCommand(s));
        }
    }

    // Overhead sprites over fireteam mates.
    if frame.active && cv_i("cg_fireteamSprites", 1) != 0 && ft.is_some_and(|f| f.members.len() > 1)
    {
        let Some((camera, cam_tf)) = cameras
            .iter()
            .filter(|(c, _)| c.is_active)
            .min_by_key(|(c, _)| c.order)
        else {
            return;
        };
        let generation = cvars.0.generation();
        let (normal, picked) = match cache.sprite_colors {
            Some((g, normal, picked)) if g == generation => (normal, picked),
            _ => {
                let normal = cvars
                    .0
                    .get_str("cg_fireteamSpritesColor")
                    .and_then(parse_color)
                    .unwrap_or([0, 255, 0, 255]);
                let picked = cvars
                    .0
                    .get_str("cg_fireteamSpritesColorSelected")
                    .and_then(parse_color)
                    .unwrap_or([255, 0, 0, 255]);
                cache.sprite_colors = Some((generation, normal, picked));
                (normal, picked)
            }
        };
        let members = ft.map_or(&[][..], |f| f.members.as_slice());
        let viewed_client = session.cgame.prediction.predicted_player_state().client_num;
        let target_scale = camera.target_scaling_factor().unwrap_or(1.0);
        let pixels_per_point = ctx.pixels_per_point();
        let painter = ctx.layer_painter(egui::LayerId::new(
            egui::Order::Background,
            egui::Id::new("etgold_ft_sprites"),
        ));
        for e in session.cgame.interpolated_entities() {
            if e.e_type != ET_PLAYER
                || e.number != e.client_num
                || e.client_num == state.local_client_num
                || e.client_num == viewed_client
                || !members.contains(&e.client_num)
            {
                continue;
            }
            let z_offset = fireteam_sprite_z_offset(e.e_flags, e.state.anim_movetype);
            let world =
                crate::render::coords::et_to_bevy_pos(e.origin + Vec3::new(0.0, 0.0, z_offset));
            let Ok(p) = camera.world_to_viewport(cam_tf, world) else {
                continue;
            };
            let c = if ui_state.selected.contains(&e.client_num) {
                picked
            } else {
                normal
            };
            let color = egui::Color32::from_rgba_unmultiplied(c[0], c[1], c[2], c[3]);
            let center = viewport_to_egui_pos(p, target_scale, pixels_per_point);
            let size = 14.0 * ts;
            if let Some(tex) = sprite_tex {
                painter.image(
                    tex,
                    egui::Rect::from_center_size(center, egui::vec2(size, size)),
                    egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                    color,
                );
            } else {
                let h = size * 0.5;
                painter.add(egui::Shape::convex_polygon(
                    vec![
                        center + egui::vec2(0.0, -h),
                        center + egui::vec2(h, 0.0),
                        center + egui::vec2(0.0, h),
                        center + egui::vec2(-h, 0.0),
                    ],
                    color,
                    egui::Stroke::new(1.0, egui::Color32::BLACK),
                ));
            }
        }
    }
}

/// Converts a Bevy logical viewport coordinate (`Camera::world_to_viewport`) into `egui` points,
/// accounting for OS DPI scaling (`target_scale_factor`) and `egui` zoom (`ctx.pixels_per_point`).
#[must_use]
pub fn viewport_to_egui_pos(
    viewport_pos: Vec2,
    target_scale_factor: f32,
    pixels_per_point: f32,
) -> egui::Pos2 {
    let to_points = if pixels_per_point.is_finite()
        && pixels_per_point > 0.0
        && target_scale_factor.is_finite()
        && target_scale_factor > 0.0
    {
        target_scale_factor / pixels_per_point
    } else {
        1.0
    };
    egui::pos2(viewport_pos.x * to_points, viewport_pos.y * to_points)
}

/// Vertical offset above a player's ET origin for the overhead fireteam sprite.
#[must_use]
pub const fn fireteam_sprite_z_offset(e_flags: i32, anim_movetype: i32) -> f32 {
    if e_flags & EF_DEAD != 0 {
        16.0
    } else if anim_movetype != 0 {
        38.0
    } else {
        56.0
    }
}

#[inline]
const fn cg_class_slot(class: CgClass) -> usize {
    match class {
        CgClass::Soldier => 0,
        CgClass::Medic => 1,
        CgClass::Engineer => 2,
        CgClass::FieldOps => 3,
        CgClass::CovertOps => 4,
    }
}

fn fireteam_row(
    ui: &mut egui::Ui,
    row: &FireteamRow,
    formatted: &FormattedFireteamRow,
    style: i32,
    ts: f32,
    class_tex: &[Option<egui::TextureId>; 5],
) {
    let status = status_color(row.health);
    let frame = if style & FT_STATUS_COLOR_ROW != 0 && row.health < 80 {
        egui::Frame::default().fill(status.gamma_multiply(0.25))
    } else if row.selected {
        egui::Frame::default().fill(egui::Color32::from_rgba_unmultiplied(0xd8, 0xae, 0x48, 40))
    } else {
        egui::Frame::default()
    };
    frame.show(ui, |ui| {
        ui.horizontal(|ui| {
            ui.label(
                egui::RichText::new(if row.leader {
                    "*"
                } else if row.selected {
                    ">"
                } else {
                    " "
                })
                .monospace()
                .size(11.0 * ts)
                .color(egui_colors::ACCENT_GOLD),
            );
            let class_icon =
                |ui: &mut egui::Ui, class: CgClass| match class_tex[cg_class_slot(class)] {
                    Some(tex) => icon(ui, tex, 14.0 * ts),
                    None => {
                        ui.label(
                            egui::RichText::new(ui_class(class).short_code())
                                .monospace()
                                .size(11.0 * ts)
                                .color(egui_colors::ACCENT_GOLD),
                        );
                    }
                };
            class_icon(ui, row.class);
            if style & FT_LATCHED_CLASS != 0 && row.latched_class != row.class {
                ui.label(
                    egui::RichText::new("->")
                        .size(10.0 * ts)
                        .color(egui_colors::TEXT_MUTED),
                );
                class_icon(ui, row.latched_class);
            }
            let name_color = if style & FT_STATUS_COLOR_NAME != 0 {
                status
            } else {
                egui_colors::TEXT_PARCHMENT
            };
            ui.label(quake_colored_layout_job(
                &formatted.name,
                egui::FontId::monospace(11.0 * ts),
                name_color,
            ));
            if style & FT_HEALTH_TEXT != 0 {
                ui.label(
                    egui::RichText::new(formatted.health.as_str())
                        .monospace()
                        .size(11.0 * ts)
                        .color(status),
                );
            }
            if style & FT_MINI_HEALTH_BAR != 0 {
                let (rect, _) =
                    ui.allocate_exact_size(egui::vec2(28.0 * ts, 6.0 * ts), egui::Sense::hover());
                ui.painter()
                    .rect_filled(rect, 0.0, egui::Color32::from_black_alpha(160));
                let frac = (row.health.max(0) as f32 / 100.0).clamp(0.0, 1.0);
                let mut fill = rect;
                fill.set_width(rect.width() * frac);
                ui.painter().rect_filled(fill, 0.0, status);
            }
            ui.label(quake_colored_layout_job(
                &formatted.location,
                egui::FontId::proportional(11.0 * ts),
                egui_colors::TEXT_MUTED,
            ));
        });
    });
}

/// `vsay_buddy` messages: `(class submenu index or -1, label, vsay id)`.
pub const FIRETEAM_MESSAGES: &[(i32, &str, &str)] = &[
    (-1, "Attack", "FTAttack"),
    (-1, "Fall Back", "FTFallBack"),
    (0, "Cover Me", "FTCoverMe"),
    (0, "Covering Fire", "FTCoveringFire"),
    (0, "Mortar", "FTMortar"),
    (1, "Heal Squad", "FTHealSquad"),
    (1, "Heal Me", "FTHealMe"),
    (1, "Revive Team Mate", "FTReviveTeamMate"),
    (1, "Revive Me", "FTReviveMe"),
    (2, "Destroy Objective", "FTDestroyObjective"),
    (2, "Repair Objective", "FTRepairObjective"),
    (2, "Construct Objective", "FTConstructObjective"),
    (2, "Disarm Dynamite", "FTDisarmDynamite"),
    (2, "Deploy Landmines", "FTDeployLandmines"),
    (2, "Disarm Landmines", "FTDisarmLandmines"),
    (3, "Call Air-Strike", "FTCallAirStrike"),
    (3, "Call Artillery", "FTCallArtillery"),
    (3, "Resupply Squad", "FTResupplySquad"),
    (3, "Resupply Me", "FTResupplyMe"),
    (4, "Explore Area", "FTExploreArea"),
    (4, "Destroy Objective", "FTSatchelObjective"),
    (4, "Infiltrate", "FTInfiltrate"),
    (4, "Go Undercover", "FTGoUndercover"),
    (4, "Provide Sniper Cover", "FTProvideSniperCover"),
];

/// Generated keyboard fireteam message menu (`mp_fireteammsg`, `cg_fireteams.c` `ftMenuMode 0`).
pub const FT_MSG_MENU: &str = "etgold_ftmsg";
/// Generated keyboard fireteam admin menu (`mp_fireteamadmin`, `ftMenuMode 1`).
pub const FT_ADMIN_MENU: &str = "etgold_ftadmin";
/// Player-list page size of the admin sub-menus (`ftMenuMode 3` / `4`, 8 per page).
pub const FT_ADMIN_LIST_MAX: usize = 8;

/// `ftMenuRootStrings` / `ftMenuRootStringsAlphachars` / `ftMenuRootStringsMsg`.
const FT_ROOT: [(&str, char, &str); 8] = [
    ("Soldier", 'S', ""),
    ("Medic", 'M', ""),
    ("Engineer", 'E', ""),
    ("Field Ops", 'F', ""),
    ("Covert Ops", 'C', ""),
    ("General", 'G', ""),
    ("Attack", 'A', "FTAttack"),
    ("Fall Back", 'B', "FTFallBack"),
];

/// `ftMenuStrings` / `ftMenuStringsAlphachars` / `ftMenuStringsMsg` per class.
const FT_CLASS_MENUS: [&[(&str, char, &str)]; 5] = [
    &[
        ("Cover Me", 'C', "FTCoverMe"),
        ("Covering Fire", 'F', "FTCoveringFire"),
        ("Mortar", 'M', "FTMortar"),
    ],
    &[
        ("Heal Squad", 'H', "FTHealSquad"),
        ("Heal Me", 'M', "FTHealMe"),
        ("Revive Team Mate", 'R', "FTReviveTeamMate"),
        ("Revive Me", 'E', "FTReviveMe"),
    ],
    &[
        ("Destroy Objective", 'D', "FTDestroyObjective"),
        ("Repair Objective", 'R', "FTRepairObjective"),
        ("Construct Objective", 'C', "FTConstructObjective"),
        ("Disarm Dynamite", 'A', "FTDisarmDynamite"),
        ("Deploy Landmines", 'L', "FTDeployLandmines"),
        ("Disarm Landmines", 'M', "FTDisarmLandmines"),
    ],
    &[
        ("Call Air-Strike", 'A', "FTCallAirStrike"),
        ("Call Artillery", 'T', "FTCallArtillery"),
        ("Resupply Squad", 'R', "FTResupplySquad"),
        ("Resupply Me", 'S', "FTResupplyMe"),
    ],
    &[
        ("Explore Area", 'E', "FTExploreArea"),
        ("Destroy Objective", 'D', "FTSatchelObjective"),
        ("Infiltrate", 'I', "FTInfiltrate"),
        ("Go Undercover", 'U', "FTGoUndercover"),
        ("Provide Sniper Cover", 'S', "FTProvideSniperCover"),
    ],
];

/// One keyboard menu item: `cg_quickMessageAlt 1` numbers items `1..9, 0` by position
/// (`((key - '0') + 9) % 10`), otherwise the item's letter is the hotkey.
fn ft_item(alt: bool, pos: usize, alpha: char, label: &str, actions: Vec<QmAction>) -> QmItem {
    let (key, prefix) = if alt {
        let digit = ((pos + 1) % 10).to_string();
        (digit.clone(), digit)
    } else {
        (
            alpha.to_ascii_lowercase().to_string(),
            alpha.to_ascii_uppercase().to_string(),
        )
    };
    QmItem {
        text: format!("{prefix}. {label}"),
        key,
        actions,
        team: true,
    }
}

fn exec_and_close(cmd: String) -> Vec<QmAction> {
    vec![QmAction::Exec(cmd), QmAction::CloseAll]
}

/// `mp_fireteammsg` (`CG_QuickFireteams_f`): the keyboard fireteam message menu — class
/// requests for selected members' classes (`CG_FireteamHasClass(i, qtrue)`), `General` (the
/// `wm_ftquickmessage[Alt]` voice menu), `Attack` and `Fall Back`. `None` when the local player
/// is not on a fireteam.
#[must_use]
pub fn fireteam_message_menus(
    state: &CGameState,
    fireteams: &BTreeMap<u8, FireteamInfo>,
    selected: &BTreeSet<i32>,
    alt: bool,
) -> Option<Vec<QmMenu>> {
    let local = state.local_client_num;
    let ft = fireteam_of(fireteams, local)?;
    let members = sorted_members(ft);
    let targets = selected_buddy_string(&members, selected, local);
    let has_class = |slot: usize| {
        members.iter().any(|c| {
            selected.contains(c)
                && state
                    .players
                    .get(c)
                    .is_some_and(|p| cg_class_slot(p.class) == slot)
        })
    };
    let mut menus = Vec::new();
    let mut root = Vec::new();
    for (pos, (label, alpha, msg)) in FT_ROOT.iter().enumerate() {
        let actions = match pos {
            0..=4 => {
                if !has_class(pos) {
                    continue;
                }
                let name = format!("{FT_MSG_MENU}_{pos}");
                menus.push(QmMenu {
                    name: name.clone(),
                    items: FT_CLASS_MENUS[pos]
                        .iter()
                        .enumerate()
                        .map(|(i, (label, alpha, id))| {
                            ft_item(
                                alt,
                                i,
                                *alpha,
                                label,
                                exec_and_close(format!("vsay_buddy {pos} {targets} {id}")),
                            )
                        })
                        .collect(),
                });
                vec![QmAction::Open(name)]
            }
            5 => vec![QmAction::Open(
                if alt {
                    "wm_ftquickmessageAlt"
                } else {
                    "wm_ftquickmessage"
                }
                .to_owned(),
            )],
            _ => exec_and_close(format!("vsay_buddy -1 {targets} {msg}")),
        };
        root.push(ft_item(alt, pos, *alpha, label, actions));
    }
    menus.push(QmMenu {
        name: FT_MSG_MENU.to_owned(),
        items: root,
    });
    Some(menus)
}

/// Player-list sub-menu of the admin menu (`ftMenuMode 3` / `4`): first
/// [`FT_ADMIN_LIST_MAX`] players, `A..H` / `1..8`, each running `fireteam <verb> <client + 1>`.
fn ft_player_list(
    state: &CGameState,
    name: String,
    verb: &str,
    players: &[i32],
    alt: bool,
) -> QmMenu {
    QmMenu {
        name,
        items: players
            .iter()
            .take(FT_ADMIN_LIST_MAX)
            .enumerate()
            .map(|(i, cid)| {
                let label = state
                    .players
                    .get(cid)
                    .map_or_else(|| format!("#{cid}"), |p| strip_colors(&p.name));
                ft_item(
                    alt,
                    i,
                    char::from(b'A' + i as u8),
                    &label,
                    exec_and_close(format!("fireteam {verb} {}", cid + 1)),
                )
            })
            .collect(),
    }
}

/// `mp_fireteamadmin` (`CG_QuickFireteamAdmin_f`): the keyboard fireteam admin menu —
/// `Apply` / `Create` off a fireteam, `Propose` / `Leave` as a member, and `Disband` / `Leave` /
/// `Invite` / `Kick` / `Warn` / `Change privacy` / `Change admin` as leader (entries needing
/// players or fireteams only when there are any). A trailing `Z` / `0` item opens the
/// mouse-driven fireteam window. `None` for spectators.
#[must_use]
pub fn fireteam_admin_menus(
    state: &CGameState,
    fireteams: &BTreeMap<u8, FireteamInfo>,
    alt: bool,
) -> Option<Vec<QmMenu>> {
    let local = state.local_client_num;
    let team = state.players.get(&local)?.team;
    if !matches!(team, CgTeam::Axis | CgTeam::Allies) {
        return None;
    }
    // `CG_CountPlayersNF`: same-team players on no fireteam.
    let no_fireteam: Vec<i32> = state
        .players
        .values()
        .filter(|p| {
            p.team == team
                && p.client_num != local
                && fireteam_of(fireteams, p.client_num).is_none()
        })
        .map(|p| p.client_num)
        .collect();
    let sub = |tag: &str| format!("{FT_ADMIN_MENU}_{tag}");
    let mut menus = Vec::new();
    let mut items = Vec::new();
    match fireteam_of(fireteams, local) {
        None => {
            // `ftOffMenuList`; Apply needs a fireteam on our team (`CG_CountFireteamsByTeam`).
            let open: Vec<(&u8, &FireteamInfo)> = fireteams
                .iter()
                .filter(|(_, ft)| {
                    state
                        .players
                        .get(&ft.leader_client_num)
                        .map_or(ft.team, |p| p.team)
                        == team
                })
                .collect();
            if !open.is_empty() {
                menus.push(QmMenu {
                    name: sub("apply"),
                    items: open
                        .iter()
                        .map(|(slot, ft)| {
                            let ident = usize::from(ft.id);
                            // `ftMenuMode 2`: `'a' + ident` / digit `(ident + 1) % 10`.
                            ft_item(
                                alt,
                                ident,
                                char::from(b'A' + (ident.min(25)) as u8),
                                &ft.name,
                                exec_and_close(format!("fireteam apply {}", u32::from(**slot) + 1)),
                            )
                        })
                        .collect(),
                });
                items.push(ft_item(
                    alt,
                    0,
                    'A',
                    "Apply",
                    vec![QmAction::Open(sub("apply"))],
                ));
            }
            items.push(ft_item(
                alt,
                1,
                'C',
                "Create",
                exec_and_close("fireteam create".to_owned()),
            ));
        }
        Some(ft) if ft.leader_client_num != local => {
            // `ftOnMenuList`.
            if !no_fireteam.is_empty() {
                menus.push(ft_player_list(
                    state,
                    sub("propose"),
                    "propose",
                    &no_fireteam,
                    alt,
                ));
                items.push(ft_item(
                    alt,
                    0,
                    'P',
                    "Propose",
                    vec![QmAction::Open(sub("propose"))],
                ));
            }
            items.push(ft_item(
                alt,
                1,
                'L',
                "Leave",
                exec_and_close("fireteam leave".to_owned()),
            ));
        }
        Some(ft) => {
            // `ftLeaderMenuList`; `CG_CountPlayersSF`: our fireteam, without us.
            let same: Vec<i32> = sorted_members(ft)
                .into_iter()
                .filter(|&c| c != local)
                .collect();
            items.push(ft_item(
                alt,
                0,
                'D',
                "Disband",
                exec_and_close("fireteam disband".to_owned()),
            ));
            items.push(ft_item(
                alt,
                1,
                'L',
                "Leave",
                exec_and_close("fireteam leave".to_owned()),
            ));
            if !no_fireteam.is_empty() {
                menus.push(ft_player_list(
                    state,
                    sub("invite"),
                    "invite",
                    &no_fireteam,
                    alt,
                ));
                items.push(ft_item(
                    alt,
                    2,
                    'I',
                    "Invite",
                    vec![QmAction::Open(sub("invite"))],
                ));
            }
            if !same.is_empty() {
                menus.push(ft_player_list(state, sub("kick"), "kick", &same, alt));
                menus.push(ft_player_list(state, sub("warn"), "warn", &same, alt));
                items.push(ft_item(
                    alt,
                    3,
                    'K',
                    "Kick",
                    vec![QmAction::Open(sub("kick"))],
                ));
                items.push(ft_item(
                    alt,
                    4,
                    'W',
                    "Warn",
                    vec![QmAction::Open(sub("warn"))],
                ));
            }
            items.push(ft_item(
                alt,
                5,
                'P',
                "Change privacy",
                exec_and_close("fireteam privacy".to_owned()),
            ));
            if !same.is_empty() {
                menus.push(ft_player_list(state, sub("admin"), "admin", &same, alt));
                items.push(ft_item(
                    alt,
                    6,
                    'A',
                    "Change admin",
                    vec![QmAction::Open(sub("admin"))],
                ));
            }
        }
    }
    items.push(ft_item(
        alt,
        9,
        'Z',
        "Fireteam window",
        exec_and_close("mp_fireteamwindow".to_owned()),
    ));
    menus.push(QmMenu {
        name: FT_ADMIN_MENU.to_owned(),
        items,
    });
    Some(menus)
}

/// Builds the `fireteam …` / `vsay_buddy …` command lines offered by the menu.
fn fireteam_menu(
    ui: &mut egui::Ui,
    state: &CGameState,
    fireteams: &BTreeMap<u8, FireteamInfo>,
    selected: &BTreeSet<i32>,
    sends: &mut Vec<String>,
) {
    let local = state.local_client_num;
    let Some(me) = state.players.get(&local) else {
        ui.label("Not connected.");
        return;
    };
    let team = me.team;
    if !matches!(team, CgTeam::Axis | CgTeam::Allies) {
        ui.label(
            egui::RichText::new("Join a team to use fireteams.").color(egui_colors::TEXT_MUTED),
        );
        return;
    }
    let teammates: Vec<(i32, String)> = state
        .players
        .values()
        .filter(|p| p.team == team && p.client_num != local)
        .map(|p| (p.client_num, p.name.clone()))
        .collect();
    let button = |ui: &mut egui::Ui, label: &str, cmd: String, sends: &mut Vec<String>| {
        if et_button(ui, label, egui::vec2(0.0, 22.0)).clicked() {
            sends.push(cmd);
        }
    };
    match fireteam_of(fireteams, local) {
        None => {
            if et_primary_button(ui, "CREATE FIRETEAM", egui::vec2(160.0, 24.0)).clicked() {
                sends.push("fireteam create".to_owned());
            }
            ui.add_space(6.0);
            et_subwindow(ui, "APPLY TO JOIN", |ui| {
                let mut any = false;
                for ft in fireteams.values() {
                    let ft_team = state
                        .players
                        .get(&ft.leader_client_num)
                        .map_or(ft.team, |p| p.team);
                    if ft_team != team {
                        continue;
                    }
                    any = true;
                    ui.horizontal(|ui| {
                        ui.label(format!(
                            "{} ({} members{})",
                            ft.name,
                            ft.members.len(),
                            if ft.private { ", private" } else { "" }
                        ));
                        button(ui, "APPLY", format!("fireteam apply {}", ft.name), sends);
                    });
                }
                if !any {
                    ui.label(
                        egui::RichText::new("No fireteams on your team.")
                            .color(egui_colors::TEXT_MUTED),
                    );
                }
            });
        }
        Some(ft) => {
            let leader = ft.leader_client_num == local;
            et_subwindow(
                ui,
                &format!("FIRETEAM {}", ft.name.to_ascii_uppercase()),
                |ui| {
                    ui.horizontal(|ui| {
                        button(ui, "LEAVE", "fireteam leave".to_owned(), sends);
                        if leader {
                            button(ui, "DISBAND", "fireteam disband".to_owned(), sends);
                            button(
                                ui,
                                if ft.private {
                                    "MAKE PUBLIC"
                                } else {
                                    "MAKE PRIVATE"
                                },
                                "fireteam privacy".to_owned(),
                                sends,
                            );
                        }
                    });
                },
            );
            let outside: Vec<&(i32, String)> = teammates
                .iter()
                .filter(|(c, _)| fireteam_of(fireteams, *c).is_none())
                .collect();
            if !outside.is_empty() {
                ui.add_space(4.0);
                et_subwindow(ui, if leader { "INVITE" } else { "PROPOSE" }, |ui| {
                    for (cid, name) in outside {
                        ui.horizontal(|ui| {
                            ui.label(quake_colored_layout_job(
                                name,
                                egui::FontId::proportional(12.0),
                                egui_colors::TEXT_PARCHMENT,
                            ));
                            let verb = if leader { "invite" } else { "propose" };
                            button(
                                ui,
                                &verb.to_ascii_uppercase(),
                                format!("fireteam {verb} {}", cid + 1),
                                sends,
                            );
                        });
                    }
                });
            }
            if leader {
                ui.add_space(4.0);
                et_subwindow(ui, "MEMBERS", |ui| {
                    for cid in sorted_members(ft).into_iter().filter(|&c| c != local) {
                        let name = state
                            .players
                            .get(&cid)
                            .map_or_else(String::new, |p| p.name.clone());
                        ui.horizontal(|ui| {
                            ui.label(quake_colored_layout_job(
                                &name,
                                egui::FontId::proportional(12.0),
                                egui_colors::TEXT_PARCHMENT,
                            ));
                            button(ui, "KICK", format!("fireteam kick {}", cid + 1), sends);
                            button(ui, "WARN", format!("fireteam warn {}", cid + 1), sends);
                            button(
                                ui,
                                "MAKE LEADER",
                                format!("fireteam admin {}", cid + 1),
                                sends,
                            );
                        });
                    }
                });
            }
            ui.add_space(4.0);
            let members = sorted_members(ft);
            let targets = selected_buddy_string(&members, selected, local);
            et_subwindow(ui, "MESSAGES", |ui| {
                for (group, title) in [
                    (-1, "General"),
                    (0, "Soldier"),
                    (1, "Medic"),
                    (2, "Engineer"),
                    (3, "Field Ops"),
                    (4, "Covert Ops"),
                ] {
                    ui.collapsing(title, |ui| {
                        for (g, label, id) in
                            FIRETEAM_MESSAGES.iter().filter(|(g, _, _)| *g == group)
                        {
                            button(ui, label, format!("vsay_buddy {g} {targets} {id}"), sends);
                        }
                    });
                }
            });
        }
    }
}

/// Bevy plugin for fireteam UI.
pub struct FireteamPlugin;

impl Plugin for FireteamPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<FireteamUiState>()
            .init_resource::<FireteamTable>()
            .add_systems(Startup, register_fireteam_system)
            .add_systems(
                Update,
                (
                    track_fireteam_configstrings_system,
                    handle_fireteam_system.after(crate::cmd::CmdSystems::Execute),
                )
                    .chain(),
            )
            .add_systems(EguiPrimaryContextPass, render_fireteam_system);
    }
}

#[cfg(test)]
mod tests {
    use etgold_cgame::CS_PLAYERS;

    use super::*;
    use crate::ui::quickmessage::parse_quick_message_menus;

    /// ET:Legacy `G_UpdateFireteamConfigString`: Allies fireteam ident 1, leader 7, members
    /// 2, 5, 7 (bitmask `0xa4`).
    const FT_CS: &str = "\\id\\0\\l\\7\\p\\0\\c\\00000000000000a4";

    fn state_with_fireteam() -> (CGameState, FireteamTable) {
        let mut s = CGameState::new();
        s.local_client_num = 2;
        for (cid, name) in [(2, "^1Me"), (5, "Alice"), (7, "Bob"), (9, "Eve")] {
            s.apply_configstring(CS_PLAYERS + cid, &format!("n\\{name}\\t\\2\\c\\1"));
        }
        let mut table = FireteamTable::default();
        table.set_configstring(CS_FIRETEAMS, FT_CS);
        table.set_configstring(CS_FIRETEAMS + 1, "\\id\\-1");
        (s, table)
    }

    fn keys(menu: &QmMenu) -> Vec<&str> {
        menu.items.iter().map(|i| i.key.as_str()).collect()
    }

    #[test]
    fn fireteammsg_builds_keyboard_menu_with_selected_classes_and_general_voice_menu() {
        // #301: `mp_fireteammsg` is the keyboard `ftMenuMode 0` menu, not the mouse window.
        let (s, table) = state_with_fireteam();
        let fts = table.fireteams(&s);
        let menus = fireteam_message_menus(&s, &fts, &BTreeSet::new(), false).unwrap();
        let root = menus.iter().find(|m| m.name == FT_MSG_MENU).unwrap();
        // No member selected: no class requests (`CG_FireteamHasClass(i, qtrue)`).
        assert_eq!(keys(root), ["g", "a", "b"]);
        assert_eq!(root.items[0].text, "G. General");
        assert_eq!(
            root.items[0].actions,
            vec![QmAction::Open("wm_ftquickmessage".into())]
        );
        let alt = fireteam_message_menus(&s, &fts, &BTreeSet::new(), true).unwrap();
        let alt_root = alt.iter().find(|m| m.name == FT_MSG_MENU).unwrap();
        assert_eq!(keys(alt_root), ["6", "7", "8"]);
        assert_eq!(
            alt_root.items[0].actions,
            vec![QmAction::Open("wm_ftquickmessageAlt".into())]
        );

        // Alice (medic) selected: `M. Medic` -> `H. Heal Squad` targets her and us.
        let selected = BTreeSet::from([5]);
        let mut qm = QuickMessageMenu::default();
        qm.extend(parse_quick_message_menus(include_str!(
            "quickmessage_default.menu"
        )));
        qm.open_dynamic(
            fireteam_message_menus(&s, &fts, &selected, false).unwrap(),
            FT_MSG_MENU,
        );
        assert_eq!(keys(qm.current().unwrap()), ["m", "g", "a", "b"]);
        // On the wheel the `General` voice categories sit on the root ring (two clicks to any
        // message) between the class requests and Attack / Fall Back.
        let ring = qm.sectors();
        assert_eq!(ring.len(), 10);
        assert_eq!(ring[0].label, "Medic");
        assert_eq!(
            (ring[1].label.as_str(), ring[1].key.as_str()),
            ("Statements", "s")
        );
        assert!(ring[1].submenu && !ring[9].submenu);
        assert_eq!(ring[9].label, "Fall Back");
        assert_eq!(qm.press("m"), Some(vec![]));
        assert_eq!(
            qm.press("h"),
            Some(vec!["vsay_buddy 1 2 5 2 FTHealSquad".to_owned()])
        );
        assert!(qm.open.is_none());
        qm.open_menu(FT_MSG_MENU);
        assert_eq!(
            qm.press("a"),
            Some(vec!["vsay_buddy -1 2 5 2 FTAttack".to_owned()])
        );
        // The `General` voice categories answer to their own keys on the root ring.
        qm.open_menu(FT_MSG_MENU);
        assert_eq!(qm.press("s"), Some(vec![]));
        assert_eq!(qm.open.as_deref(), Some("wm_ftquickstatements"));
        assert_eq!(
            qm.press("p"),
            Some(vec!["VoiceFireteamChat PathCleared".to_owned()])
        );

        // Not on a fireteam: nothing opens (`CG_QuickFireteams_f`).
        let mut off = s.clone();
        off.local_client_num = 9;
        assert!(fireteam_message_menus(&off, &fts, &selected, false).is_none());
    }

    #[test]
    fn fireteamadmin_keyboard_menu_matches_member_leader_and_loner_lists() {
        let (mut s, table) = state_with_fireteam();
        let fts = table.fireteams(&s).into_owned();
        let find =
            |menus: &[QmMenu], name: &str| menus.iter().find(|m| m.name == name).cloned().unwrap();
        // Member (leader is 7): `ftOnMenuList` + the mouse-window item.
        let menus = fireteam_admin_menus(&s, &fts, false).unwrap();
        assert_eq!(keys(&find(&menus, FT_ADMIN_MENU)), ["p", "l", "z"]);
        let propose = find(&menus, &format!("{FT_ADMIN_MENU}_propose"));
        assert_eq!(propose.items[0].text, "A. Eve");
        assert_eq!(
            propose.items[0].actions[0],
            QmAction::Exec("fireteam propose 10".into())
        );

        // Leader: `ftLeaderMenuList`; alt digits by position.
        s.local_client_num = 7;
        let menus = fireteam_admin_menus(&s, &fts, false).unwrap();
        assert_eq!(
            keys(&find(&menus, FT_ADMIN_MENU)),
            ["d", "l", "i", "k", "w", "p", "a", "z"]
        );
        let kick = find(&menus, &format!("{FT_ADMIN_MENU}_kick"));
        assert_eq!(kick.items.len(), 2);
        assert_eq!(
            kick.items[0].actions[0],
            QmAction::Exec("fireteam kick 3".into())
        );
        let alt = fireteam_admin_menus(&s, &fts, true).unwrap();
        assert_eq!(
            keys(&find(&alt, FT_ADMIN_MENU)),
            ["1", "2", "3", "4", "5", "6", "7", "0"]
        );
        let mut qm = QuickMessageMenu::default();
        qm.open_dynamic(menus, FT_ADMIN_MENU);
        assert_eq!(qm.press("z"), Some(vec!["mp_fireteamwindow".to_owned()]));

        // Off a fireteam: `Apply` lists our team's fireteams (`fireteam apply <slot + 1>`).
        s.local_client_num = 9;
        let menus = fireteam_admin_menus(&s, &fts, false).unwrap();
        assert_eq!(keys(&find(&menus, FT_ADMIN_MENU)), ["a", "c", "z"]);
        let apply = find(&menus, &format!("{FT_ADMIN_MENU}_apply"));
        assert_eq!(
            apply.items[0].actions[0],
            QmAction::Exec("fireteam apply 1".into())
        );

        // Spectators get no admin menu.
        s.apply_configstring(CS_PLAYERS + 9, "n\\Eve\\t\\3\\c\\1");
        assert!(fireteam_admin_menus(&s, &fts, false).is_none());
    }

    #[test]
    fn fireteam_configstring_flow_builds_sorted_rows() {
        let (s, table) = state_with_fireteam();
        let fts = table.fireteams(&s);
        assert_eq!(fts.len(), 1, "unused slot (id -1) skipped");
        let ft = fireteam_of(&fts, 2).expect("local player in fireteam");
        assert_eq!(ft.name, "Able");
        assert_eq!(ft.team, CgTeam::Allies);
        assert!(!ft.private);
        assert_eq!(sorted_members(ft), vec![7, 2, 5]);
        let rows = build_rows(
            &s,
            &fts,
            &LocationTable::default(),
            3,
            0,
            &BTreeSet::new(),
            Some(55),
        );
        assert_eq!(rows.len(), 3);
        assert!(rows[0].leader);
        assert_eq!(rows[1].health, 55);
        assert!(rows[1].is_local);
        assert!(fireteam_of(&fts, 9).is_none());
        // High word bit 0 = client 32.
        let hi =
            parse_fireteam_cs(0, "\\id\\3\\l\\32\\p\\1\\c\\0000000100000000", &s.players).unwrap();
        assert_eq!(hi.members, vec![32]);
        assert!(hi.private);
        assert_eq!(hi.name, "Dog");
    }

    #[test]
    fn locations_resolve_member_area_names() {
        let (mut s, table) = state_with_fireteam();
        s.apply_server_command(
            "tinfo 1 5 3000 3000 0 80 0 40",
            &mut etgold_cgame::CGameOutput::new(),
        );
        let locs = LocationTable {
            locations: vec![crate::ui::command_map::MapLocation {
                origin: Vec3::new(2900.0, 3100.0, 0.0),
                name: "Old City".into(),
            }],
            grid: None,
        };
        let rows = build_rows(
            &s,
            &table.fireteams(&s),
            &locs,
            3,
            0,
            &BTreeSet::new(),
            None,
        );
        let alice = rows.iter().find(|r| r.client == 5).unwrap();
        assert_eq!(alice.location, "Old City");
        assert_eq!(alice.health, 80);
    }

    #[test]
    fn selectbuddy_toggles_clears_and_selects_all() {
        let members = [7, 2, 5];
        let mut sel = BTreeSet::new();
        apply_selectbuddy(&mut sel, &members, 2);
        assert!(sel.contains(&5));
        apply_selectbuddy(&mut sel, &members, 2);
        assert!(sel.is_empty());
        apply_selectbuddy(&mut sel, &members, 6);
        assert!(sel.is_empty());
        apply_selectbuddy(&mut sel, &members, -2);
        assert_eq!(sel.len(), 3);
        apply_selectbuddy(&mut sel, &members, -1);
        assert!(sel.is_empty());
        assert_eq!(selected_buddy_string(&members, &sel, 2), "0");
        sel.insert(5);
        assert_eq!(selected_buddy_string(&members, &sel, 2), "2 5 2");
        assert_eq!(
            vsay_buddy_command(&members, &sel, 2, "FTHealMe"),
            "vsay_buddy -1 2 5 2 FTHealMe"
        );
        // Nothing selected: count `0`, which the server takes as the whole fireteam.
        assert_eq!(
            vsay_buddy_command(&members, &BTreeSet::new(), 2, "IamMedic"),
            "vsay_buddy -1 0 IamMedic"
        );
    }

    #[test]
    fn invitation_prompt_and_status_codes() {
        let n = |t: &str| parse_fireteam_notice(&CmdArgs::tokenize(t));
        assert_eq!(
            n("invitation 5"),
            Some(FireteamNotice::Prompt(
                FireteamPromptKind::Invitation(5),
                20.0
            ))
        );
        assert_eq!(
            n("proposition 9 5"),
            Some(FireteamNotice::Prompt(
                FireteamPromptKind::Proposition(9, 5),
                20.0
            ))
        );
        assert_eq!(
            n("application 3"),
            Some(FireteamNotice::Prompt(
                FireteamPromptKind::Application(3),
                20.0
            ))
        );
        assert_eq!(
            n("invitation -3"),
            Some(FireteamNotice::Status(
                "Your invitation was accepted".into(),
                10.0
            ))
        );
        assert_eq!(
            n("application -2"),
            Some(FireteamNotice::Status(
                "Your application failed".into(),
                10.0
            ))
        );
        assert_eq!(
            n("aftc -1"),
            Some(FireteamNotice::Prompt(FireteamPromptKind::AutoCreate, 20.0))
        );
        assert_eq!(
            n("aft -2"),
            Some(FireteamNotice::Status("Response Sent".into(), 10.0))
        );
        assert_eq!(n("aftj 3"), None);
        assert_eq!(n("cp hello"), None);
        let (s, _) = state_with_fireteam();
        assert!(prompt_text(FireteamPromptKind::Invitation(5), &s).contains("Alice"));
    }

    #[test]
    fn name_truncation_and_alignment_keep_colors() {
        assert_eq!(truncate_visible("^1Al^2ice", 3), "^1Al^2i");
        assert_eq!(truncate_visible("Bob", 0), "Bob");
        assert_eq!(align_name("Bob", 5, 1), "  Bob");
        assert_eq!(align_name("Bob", 5, 0), "Bob^7  ");
        assert_eq!(align_name("Bobby", 3, 0), "Bobby");
    }

    #[test]
    fn sprite_colors_parse_like_q_parsecolor() {
        assert_eq!(parse_color("Green"), Some([0, 255, 0, 255]));
        assert_eq!(parse_color("0xff8000"), Some([255, 128, 0, 255]));
        assert_eq!(parse_color("0xff800080"), Some([255, 128, 0, 128]));
        assert_eq!(parse_color("1 0.5 0"), Some([255, 128, 0, 255]));
        assert_eq!(parse_color("255 128 0 64"), Some([255, 128, 0, 64]));
        assert_eq!(parse_color("nope"), None);
        assert_eq!(status_color(0), egui_colors::ACCENT_CRIMSON);
        assert_eq!(status_color(100), egui::Color32::WHITE);
    }

    #[test]
    fn viewport_to_egui_pos_accounts_for_zoom_and_hidpi() {
        // 1080p @ 1x DPI, zoom 1.0 -> identity.
        let p = viewport_to_egui_pos(Vec2::new(960.0, 540.0), 1.0, 1.0);
        assert!((p.x - 960.0).abs() < 1e-4 && (p.y - 540.0).abs() < 1e-4);

        // 1440p @ 1x DPI, auto_ui_scale zoom 1.35 -> divides logical viewport by 1.35.
        let p = viewport_to_egui_pos(Vec2::new(1350.0, 675.0), 1.0, 1.35);
        assert!((p.x - 1000.0).abs() < 1e-3 && (p.y - 500.0).abs() < 1e-3);

        // 4K @ 2x OS DPI (logical 1920x1080), zoom 1.0 -> pixels_per_point = 2.0, ratio = 1.0.
        let p = viewport_to_egui_pos(Vec2::new(960.0, 540.0), 2.0, 2.0);
        assert!((p.x - 960.0).abs() < 1e-4 && (p.y - 540.0).abs() < 1e-4);

        // 4K @ 1.5x OS DPI (logical 2560x1440), zoom 1.35 -> pixels_per_point = 2.025.
        let p = viewport_to_egui_pos(Vec2::new(1350.0, 675.0), 1.5, 1.5 * 1.35);
        assert!((p.x - 1000.0).abs() < 1e-3 && (p.y - 500.0).abs() < 1e-3);

        // Degenerate scale inputs fall back safely without NaN/Inf.
        let p = viewport_to_egui_pos(Vec2::new(100.0, 200.0), 1.0, 0.0);
        assert_eq!(p, egui::pos2(100.0, 200.0));
    }

    #[test]
    fn fireteam_sprite_z_offset_tracks_stance_and_death() {
        assert_eq!(fireteam_sprite_z_offset(0, 0), 56.0);
        assert_eq!(fireteam_sprite_z_offset(0, 1), 38.0);
        assert_eq!(fireteam_sprite_z_offset(EF_DEAD, 0), 16.0);
        assert_eq!(fireteam_sprite_z_offset(EF_DEAD, 1), 16.0);
    }

    #[test]
    fn fireteam_honors_hud_scale_and_layout_edits() {
        let mut reg = etgold_cvar::CvarRegistry::new();
        let _ = reg.register_f32("cg_hudScale", 0.8, CvarFlags::ARCHIVE);
        assert!((fireteam_hud_scale(&reg, None) - 0.8).abs() < 1e-4);

        let mut layout = HudLayout::default();
        assert!(layout.place("fireteam", FIRETEAM_RECT).is_some());
        let active = layout.active;
        if let Some(comp) = layout.huds[active].components.get_mut("fireteam") {
            comp.rect = VRect::new(40.0, 50.0, 280.0, 90.0);
        }
        let placed = layout.place("fireteam", FIRETEAM_RECT).unwrap();
        assert!((placed.rect.x - 40.0).abs() < 1e-3);
        assert!((placed.rect.y - 50.0).abs() < 1e-3);
        if let Some(comp) = layout.huds[active].components.get_mut("fireteam") {
            comp.visible = false;
        }
        assert!(layout.place("fireteam", FIRETEAM_RECT).is_none());
    }

    #[test]
    fn fireteam_table_parses_once_per_change() {
        let (mut s, mut table) = state_with_fireteam();
        // Stale until refreshed: decoded on the fly, nothing cached yet.
        assert!(matches!(table.fireteams(&s), Cow::Owned(_)));
        table.refresh(&s);
        assert_eq!(table.parse_count(), 1);
        for _ in 0..3 {
            table.refresh(&s);
            assert!(matches!(table.fireteams(&s), Cow::Borrowed(_)));
        }
        assert_eq!(table.parse_count(), 1, "unchanged slots are not re-parsed");

        // Re-sent identical configstring: still cached.
        table.set_configstring(CS_FIRETEAMS, FT_CS);
        table.refresh(&s);
        assert_eq!(table.parse_count(), 1);

        // A changed slot re-parses exactly once.
        table.set_configstring(CS_FIRETEAMS, "\\id\\0\\l\\7\\p\\1\\c\\00000000000000a4");
        table.refresh(&s);
        table.refresh(&s);
        assert_eq!(table.parse_count(), 2);
        assert!(table.fireteams(&s)[&0].private);

        // The leader switching team renames the fireteam: the cache is invalidated.
        s.apply_configstring(CS_PLAYERS + 7, "n\\Bob\\t\\1\\c\\1");
        assert!(matches!(table.fireteams(&s), Cow::Owned(_)));
        table.refresh(&s);
        assert_eq!(table.parse_count(), 3);
        assert_eq!(table.fireteams(&s)[&0].name, "Anton");

        // Without tracked slots the cgame table is borrowed as-is.
        let empty = FireteamTable::default();
        assert!(matches!(empty.fireteams(&s), Cow::Borrowed(_)));
    }

    #[test]
    fn rows_signature_tracks_visible_inputs() {
        let (mut s, table) = state_with_fireteam();
        let fts = table.fireteams(&s).into_owned();
        let none = BTreeSet::new();
        let base = rows_signature(&s, &fts, 3, 0, &none, Some(55));
        assert_eq!(base, rows_signature(&s, &fts, 3, 0, &none, Some(55)));
        assert_ne!(base, rows_signature(&s, &fts, 3, 0, &none, Some(54)));
        assert_ne!(base, rows_signature(&s, &fts, 1, 0, &none, Some(55)));
        let picked = BTreeSet::from([5]);
        assert_ne!(base, rows_signature(&s, &fts, 3, 0, &picked, Some(55)));
        s.apply_server_command(
            "tinfo 1 5 3000 3000 0 80 0 40",
            &mut etgold_cgame::CGameOutput::new(),
        );
        assert_ne!(base, rows_signature(&s, &fts, 3, 0, &none, Some(55)));
    }
}
