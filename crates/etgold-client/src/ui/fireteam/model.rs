//! Fireteam data model, `CS_FIRETEAMS` parser, buddy selection, and command handlers.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};

use bevy::prelude::*;
use bevy_egui::egui;
use etgold_cgame::{
    CGameState, CS_FIRETEAMS, FireteamInfo, PlayerClass as CgClass, PlayerInfo, Team as CgTeam,
};
use etgold_cvar::{CmdArgs, CvarFlags};

use crate::bridge::ClientGameSession;
use crate::cmd::{CommandRegistry, ForwardToServerCommand, LocalCommandEvent};
use crate::ui::command_map::{LocationTable, register_local_command};
use crate::ui::console::ConsolePrintEvent;
use crate::ui::quickmessage::QuickMessageMenu;
use crate::ui::state::{CvarStore, UiScreen};
use crate::ui::stats::UiServerCommand;
use crate::ui::theme::egui_colors;

pub use etgold_cvar::parse_et_color_rgba8 as parse_color;

use super::menus::{FT_ADMIN_MENU, FT_MSG_MENU, fireteam_admin_menus, fireteam_message_menus};
use super::{FIRETEAM_NAMES_ALLIES, FIRETEAM_NAMES_AXIS, MAX_FIRETEAM_MEMBERS, MAX_FIRETEAMS};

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
