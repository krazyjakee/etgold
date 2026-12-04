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

use bevy::camera::CameraUpdateSystems;
use bevy::prelude::*;
use bevy::ui::UiSystems;
use bevy_egui::{EguiPrimaryContextPass, egui};
use etgold_cgame::bg_public::{ET_PLAYER, PM_INTERMISSION};
pub use etgold_cgame::objectives::{
    CS_FIRETEAMS_EXT, MAX_FIRETEAMS_EXT, MAX_NATIVE_FIRETEAMS, MAX_NATIVE_FIRETEAMS_PER_TEAM,
    NATIVE_FIRETEAM_NAMES_ALLIES, NATIVE_FIRETEAM_NAMES_AXIS,
};
use etgold_cgame::objectives::{fireteam_configstring_slot, parse_fireteam_configstring_for};
use etgold_cgame::{
    CGameState, CS_FIRETEAMS, FireteamInfo, PlayerClass as CgClass, PlayerInfo, Team as CgTeam,
};
use etgold_cvar::CmdArgs;
use etgold_physics::pmove::STAT_HEALTH;

use crate::bridge::ClientGameSession;
use crate::ui::command_map::LocationTable;
use crate::ui::crosshair::parse_et_color;
use crate::ui::stats::UiServerCommand;
use crate::ui::theme::egui_colors;
use crate::ui::virtual_screen::VRect;

mod commands;
mod hud_nodes;
mod menus;
mod overlay;

pub use commands::FireteamUiState;
use commands::{handle_fireteam_system, register_fireteam_system};
pub use hud_nodes::{
    FireteamOverlayRoot, FireteamProceduralArt, FireteamSpritesRoot, fireteam_overlay_geometry,
    format_rally_status_bevy, procedural_fireteam_diamond_image, status_bevy_color,
};
use hud_nodes::{
    spawn_fireteam_hud_system, update_fireteam_hud_system, update_fireteam_sprites_system,
};
use overlay::render_fireteam_system;
pub use overlay::{format_rally_status_row, viewport_to_egui_pos};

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

/// Parses one `CS_FIRETEAMS` (Classic `0..12`) or `CS_FIRETEAMS_EXT` (Native `12..32`) slot.
///
/// Supports both stock ET:Legacy 16-hex-digit 64-bit masks (`0..64`, 6 per team) and expanded
/// Native 32-hex-digit 128-bit masks (`0..128`, up to 16 per team = 32 total); the team comes
/// from the leader's `CS_PLAYERS` / `CS_PLAYERS_EXT` entry (falling back to `\t\` or Allies).
#[must_use]
pub fn parse_fireteam_cs(
    slot: u8,
    raw: &str,
    players: &BTreeMap<i32, PlayerInfo>,
) -> Option<FireteamInfo> {
    parse_fireteam_configstring_for(slot, raw, |leader| players.get(&leader).map(|p| p.team))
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
    /// Stores Classic (`CS_FIRETEAMS..+12`, slots `0..12`) or Native extended
    /// (`CS_FIRETEAMS_EXT..+20`, slots `12..32`) fireteam configstrings.
    pub fn set_configstring(&mut self, index: u16, value: &str) {
        let slot = if let Some(slot) = fireteam_configstring_slot(index, value) {
            slot
        } else if (CS_FIRETEAMS_EXT..CS_FIRETEAMS_EXT + MAX_FIRETEAMS_EXT).contains(&index)
            && value.trim().is_empty()
        {
            let ext_slot = (MAX_FIRETEAMS + (index - CS_FIRETEAMS_EXT)) as u8;
            if self.raw.remove(&ext_slot).is_some() {
                self.dirty = true;
            }
            return;
        } else {
            return;
        };
        if self.raw.get(&slot).is_some_and(|v| v == value) {
            return;
        }
        self.raw.insert(slot, value.to_owned());
        self.dirty = true;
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
            for (&idx, value) in gs
                .configstrings
                .range(CS_FIRETEAMS_EXT..CS_FIRETEAMS_EXT + MAX_FIRETEAMS_EXT)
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
            .add_systems(
                Startup,
                (register_fireteam_system, spawn_fireteam_hud_system),
            )
            .add_systems(
                Update,
                (
                    track_fireteam_configstrings_system,
                    handle_fireteam_system.after(crate::cmd::CmdSystems::Execute),
                    update_fireteam_hud_system.after(crate::ui::hud::layout_hud_system),
                )
                    .chain(),
            )
            .add_systems(
                PostUpdate,
                update_fireteam_sprites_system
                    .after(TransformSystems::Propagate)
                    .after(CameraUpdateSystems)
                    .before(UiSystems::Layout),
            )
            .add_systems(
                EguiPrimaryContextPass,
                render_fireteam_system.run_if(crate::ui::any_egui_overlay_visible),
            );
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod native_fireteam_tests {
    use etgold_cgame::{CS_PLAYERS, CS_PLAYERS_EXT};

    use super::*;

    #[test]
    fn fireteam_table_tracks_32_native_fireteams_and_128_bit_masks() {
        let mut state = CGameState::new();
        // Register 16 Axis leaders in slots 0..16 and 16 Allies leaders in Native slots 64..80.
        for i in 0..16u16 {
            state.apply_configstring(CS_PLAYERS + i, &format!("n\\AxisLead{i}\\t\\1\\c\\0"));
            state.apply_configstring(CS_PLAYERS_EXT + i, &format!("n\\AlliedLead{i}\\t\\2\\c\\2"));
        }
        state.apply_configstring(CS_PLAYERS_EXT + 63, "n\\Slot127\\t\\2\\c\\1");

        let mut table = FireteamTable::default();
        // Populate all 32 fireteam slots (0..12 in CS_FIRETEAMS, 12..32 in CS_FIRETEAMS_EXT).
        for slot in 0..32u16 {
            let cs_idx = if slot < MAX_FIRETEAMS {
                CS_FIRETEAMS + slot
            } else {
                CS_FIRETEAMS_EXT + (slot - MAX_FIRETEAMS)
            };
            let (leader, bits) = if slot < 16 {
                (i32::from(slot), 1u128 << slot)
            } else {
                let leader = 64 + i32::from(slot - 16);
                let mut mask = 1u128 << leader;
                if slot == 31 {
                    mask |= 1u128 << 127;
                }
                (leader, mask)
            };
            let raw = format!(r"\id\{slot}\l\{leader}\p\0\c\{bits:032x}");
            table.set_configstring(cs_idx, &raw);
        }

        // Plain stock `CS_STRINGS` text in the extended range is ignored.
        table.set_configstring(CS_FIRETEAMS_EXT + 3, "the Gold");

        table.refresh(&state);
        let fts = table.fireteams(&state);
        assert_eq!(fts.len(), usize::from(MAX_NATIVE_FIRETEAMS));
        assert_eq!(fts[&0].name, NATIVE_FIRETEAM_NAMES_AXIS[0]);
        assert_eq!(fts[&15].name, NATIVE_FIRETEAM_NAMES_AXIS[15]);
        assert_eq!(fts[&15].team, CgTeam::Axis);
        assert_eq!(fts[&16].name, NATIVE_FIRETEAM_NAMES_ALLIES[0]);
        assert_eq!(fts[&16].team, CgTeam::Allies);
        assert_eq!(fts[&31].name, NATIVE_FIRETEAM_NAMES_ALLIES[15]);
        assert_eq!(fts[&31].members, vec![79, 127]);

        // Clearing an extended slot removes it cleanly.
        table.set_configstring(CS_FIRETEAMS_EXT + 19, "");
        table.refresh(&state);
        assert_eq!(table.fireteams(&state).len(), 31);
        assert!(!table.fireteams(&state).contains_key(&31));
    }
}
