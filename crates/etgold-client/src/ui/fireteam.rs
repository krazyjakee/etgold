//! Fireteams (ET:Legacy `cg_fireteamoverlay.c`, `cg_fireteams.c`, `cg_servercmds.c`,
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

use bevy::prelude::*;
use bevy_egui::{EguiPrimaryContextPass, egui};
use etgold_cgame::{
    CGameState, CS_FIRETEAMS, FireteamInfo, PlayerClass as CgClass, PlayerInfo, Team as CgTeam,
};
use etgold_cgame::entity_types::ET_PLAYER;
use etgold_cvar::CmdArgs;
use etgold_physics::pmove::STAT_HEALTH;

use crate::bridge::ClientGameSession;
use crate::ui::command_map::LocationTable;
use crate::ui::crosshair::parse_et_color;
use crate::ui::stats::UiServerCommand;
use crate::ui::theme::egui_colors;
use crate::ui::virtual_screen::VRect;

mod commands;
mod menus;
mod overlay;

pub use commands::{
    FIRETEAM_COMMANDS, FireteamNotice, FireteamPromptKind, FireteamUiState, handle_fireteam_system,
    parse_fireteam_notice, prompt_text, register_fireteam_system,
};
pub use overlay::{
    FireteamRenderCache, fireteam_hud_scale, fireteam_sprite_z_offset, render_fireteam_system,
    rows_signature, viewport_to_egui_pos,
};
pub use menus::{
    FIRETEAM_MESSAGES, FT_ADMIN_LIST_MAX, FT_ADMIN_MENU, FT_MSG_MENU, fireteam_admin_menus,
    fireteam_message_menus,
};

/// Compact `fireteam` HUD component rectangle (640x480 virtual; auto-fits active members).
pub const FIRETEAM_RECT: VRect = VRect::new(10.0, 10.0, 210.0, 76.0);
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

/// `cg_fireteamSprites*` colour as RGBA bytes (`Q_ParseColor`).
fn parse_color(s: &str) -> Option<[u8; 4]> {
    parse_et_color(s).map(|c| c.map(|v| (v * 255.0).round() as u8))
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
mod tests;
