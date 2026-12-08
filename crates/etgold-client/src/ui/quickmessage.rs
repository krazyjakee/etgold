//! W:ET quick-message (`V`) menus, data-driven from `ui/wm_quickmessage.menu`,
//! `wm_quickmessageAlt.menu` and the fireteam variants: letter (or Alt digit) hotkeys walk the
//! menus and `exec` lines such as `VoiceTeamChat PathCleared`, which send `vsay_team`.
//!
//! The open menu is drawn as a radial wheel in the centre of the screen. While it is up the
//! mouse (or the gamepad's right stick) steers a wheel pointer instead of the view, and a click
//! picks the highlighted sector: at most two clicks reach any message, as nested menus such as
//! `More Globals` are folded into their parent ring ([`QuickMessageMenu::sectors`]). Every
//! sector also has exactly one hotkey, shown as a keycap, so two key taps do the same: the
//! stock letters (or Alt digits) wherever they are free, a spare key for folded items.
//!
//! Replaces the `mp_QuickMessage` command (`CG_QuickMessage_f`), honouring `cg_quickMessageAlt`.

use std::collections::HashMap;

use bevy::input::InputSystems;
use bevy::prelude::*;
use bevy_egui::EguiPrimaryContextPass;
use etgold_cvar::CmdArgs;

use crate::audio::AudioVfs;
use crate::cmd::{CmdContext, CmdSystems, CommandRegistry, LocalCommandEvent};
use crate::input::InputSets;
use crate::ui::UiScreen;

mod input;
mod wheel;

use input::{quick_message_input, quick_message_pointer_system};
use wheel::render_quick_message_menu;

/// Stock quick-message menu files.
pub const QUICK_MESSAGE_MENU_FILES: [&str; 4] = [
    "ui/wm_quickmessage.menu",
    "ui/wm_quickmessageAlt.menu",
    "ui/wm_ftquickmessage.menu",
    "ui/wm_ftquickmessageAlt.menu",
];

/// Built-in copy of the main menus, used when the game data has none.
const DEFAULT_MENUS: &str = include_str!("quickmessage_default.menu");

/// Internal dispatch token carrying the menu to open.
const OPEN_TOKEN: &str = "qm_open";

/// Most sectors one wheel ring shows. A sub-menu whose messages fit is folded into a single
/// ring; items past the cap stay reachable by hotkey only.
pub const WHEEL_MAX_SECTORS: usize = 16;

/// Deepest menu nesting folded into one ring (also the cycle guard for `open` loops).
const WHEEL_FOLD_DEPTH: usize = 4;

/// Wheel pointer travel from the hub centre to the rim, in mouse counts.
pub const WHEEL_POINTER_RANGE: f32 = 180.0;

/// Hub radius as a fraction of the wheel radius: a pointer inside it highlights no sector.
pub const WHEEL_HUB_RATIO: f32 = 0.36;

/// Right-stick deflection that steers the wheel pointer.
const WHEEL_STICK_THRESHOLD: f32 = 0.35;

/// One `execKey` action.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QmAction {
    /// `open <menu>`.
    Open(String),
    /// `close <menu>`.
    Close(String),
    /// `closeAll`.
    CloseAll,
    /// `exec "<command>"`.
    Exec(String),
}

/// A menu item (`QM_MENU_ITEM` / `QM_MENU_ITEM_TEAM`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QmItem {
    /// Display text (`"S. Statements"`).
    pub text: String,
    /// Hotkey (lowercase).
    pub key: String,
    /// Actions run in order.
    pub actions: Vec<QmAction>,
    /// Team item (`QM_MENU_ITEM_TEAM`).
    pub team: bool,
}

/// A quick-message menu (`QM_MENU_START( "name" ) ... QM_MENU_END`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QmMenu {
    /// Menu name.
    pub name: String,
    /// Items in order.
    pub items: Vec<QmItem>,
}

/// One clickable sector of the wheel ([`QuickMessageMenu::sectors`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WheelSector {
    /// Item text without its `"S. "` hotkey prefix.
    pub label: String,
    /// The one hotkey (lowercase) that picks the sector, unique within its ring: the item's own
    /// key, or a spare one when a folded item's key was already taken. Empty when none is left.
    pub key: String,
    /// Item indices walked from the open menu ([`QuickMessageMenu::activate_path`]).
    pub path: Vec<usize>,
    /// Opens another ring instead of sending a message.
    pub submenu: bool,
    /// Whether it can be invoked (team items are disabled for spectators).
    pub enabled: bool,
}

/// Item text without the leading hotkey (`"S. Statements"` -> `"Statements"`).
fn item_label(item: &QmItem) -> &str {
    let text = item.text.trim();
    match text.split_once('.') {
        Some((head, rest)) if head.trim().eq_ignore_ascii_case(&item.key) => rest.trim(),
        _ => text,
    }
}

/// Gives every sector of a ring its own hotkey. Items of the open menu keep theirs; folded
/// items keep theirs when it is still free and otherwise take the next free digit (for a
/// digit key, `cg_quickMessageAlt`), a letter of their label, or any spare letter / digit.
fn assign_sector_keys(sectors: &mut [WheelSector]) {
    const DIGITS: &str = "1234567890";
    let mut used: Vec<String> = Vec::new();
    let mut pending = Vec::new();
    for (index, sector) in sectors.iter().enumerate() {
        if sector.path.len() == 1 && !sector.key.is_empty() && !used.contains(&sector.key) {
            used.push(sector.key.clone());
        } else {
            pending.push(index);
        }
    }
    for index in pending {
        let own = std::mem::take(&mut sectors[index].key);
        let wants_digit = !own.is_empty() && own.chars().all(|c| c.is_ascii_digit());
        let label = sectors[index].label.to_ascii_lowercase();
        let key = std::iter::once(own.clone())
            .chain(DIGITS.chars().filter(|_| wants_digit).map(String::from))
            .chain(
                label
                    .chars()
                    .filter(char::is_ascii_alphanumeric)
                    .map(String::from),
            )
            .chain(('a'..='z').map(String::from))
            .chain(DIGITS.chars().map(String::from))
            .find(|key| !key.is_empty() && !used.contains(key))
            .unwrap_or_default();
        if !key.is_empty() {
            used.push(key.clone());
        }
        sectors[index].key = key;
    }
}

/// The sector under the wheel pointer: sector `0` is centred straight up and the rest follow
/// clockwise. `None` inside the hub or for an empty ring.
#[must_use]
pub fn wheel_hover(pointer: Vec2, sectors: usize) -> Option<usize> {
    if sectors == 0
        || !pointer.is_finite()
        || pointer.length() < WHEEL_POINTER_RANGE * WHEEL_HUB_RATIO
    {
        return None;
    }
    let step = std::f32::consts::TAU / sectors as f32;
    // Screen space (`+y` down): 0 is up, growing clockwise.
    let angle = pointer.x.atan2(-pointer.y);
    let index = ((angle + step * 0.5).rem_euclid(std::f32::consts::TAU) / step) as usize;
    Some(index.min(sectors - 1))
}

fn first_quoted(s: &str) -> Option<(&str, usize)> {
    let a = s.find('"')?;
    let b = s[a + 1..].find('"')? + a + 1;
    Some((&s[a + 1..b], b + 1))
}

/// Commands permitted in `.menu` quick-message `exec "..."` actions.
const ALLOWED_QM_EXEC_VERBS: &[&str] = &[
    "voicechat",
    "voiceteamchat",
    "voicefireteamchat",
    "wm_sayplayerclass",
    "wm_ftsayplayerclass",
    "vsay",
    "vsay_team",
    "vsay_buddy",
    "say",
    "say_team",
    "say_buddy",
    "fireteam",
    "mp_fireteamadmin",
    "mp_quickmessage",
    "mp_fireteammsg",
];

fn is_allowed_qm_exec(cmd: &str) -> bool {
    if cmd.is_empty() || cmd.contains([';', '\r', '\n', '\0']) {
        return false;
    }
    let verb = cmd
        .split_whitespace()
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    ALLOWED_QM_EXEC_VERBS.contains(&verb.as_str())
}

fn parse_actions(raw: &str) -> Vec<QmAction> {
    raw.split(';')
        .filter_map(|part| {
            let part = part.trim();
            let (verb, rest) = part.split_once(char::is_whitespace).unwrap_or((part, ""));
            let rest = rest.trim();
            match verb.to_ascii_lowercase().as_str() {
                "open" => Some(QmAction::Open(rest.trim_matches('"').to_owned())),
                "close" => Some(QmAction::Close(rest.trim_matches('"').to_owned())),
                "closeall" => Some(QmAction::CloseAll),
                "exec" => {
                    let cmd = rest.trim_matches('"').trim();
                    is_allowed_qm_exec(cmd).then(|| QmAction::Exec(cmd.to_owned()))
                }
                _ => None,
            }
        })
        .collect()
}

fn parse_item(line: &str, team: bool) -> Option<QmItem> {
    let start = line.find('(')? + 1;
    let end = line.rfind(')')?;
    let inner = line.get(start..end)?;
    let mut parts = inner.rsplitn(3, ',');
    let _pos = parts.next()?;
    let key = parts.next()?.trim().trim_matches('"').to_ascii_lowercase();
    let head = parts.next()?;
    let (text, end) = first_quoted(head)?;
    let after = &head[end..];
    let action = &after[after.find(',')? + 1..];
    Some(QmItem {
        text: text.to_owned(),
        key,
        actions: parse_actions(action),
        team,
    })
}

/// Parses the `QM_MENU_*` macro invocations of a quick-message `.menu` file (macro definitions
/// are skipped). Handles both `"text"` and ET:Legacy's `_("text")`.
#[must_use]
pub fn parse_quick_message_menus(text: &str) -> Vec<QmMenu> {
    let mut menus = Vec::new();
    let mut current: Option<QmMenu> = None;
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with("QM_MENU_START") {
            if let Some((name, _)) = first_quoted(line) {
                current = Some(QmMenu {
                    name: name.to_owned(),
                    items: Vec::new(),
                });
            }
        } else if line.starts_with("QM_MENU_END") {
            menus.extend(current.take());
        } else if let Some(menu) = current.as_mut() {
            let team = line.starts_with("QM_MENU_ITEM_TEAM");
            if (team || line.starts_with("QM_MENU_ITEM"))
                && let Some(item) = parse_item(line, team)
            {
                menu.items.push(item);
            }
        }
    }
    menus
}

/// Quick-message menu state.
#[derive(Resource, Debug, Default)]
pub struct QuickMessageMenu {
    /// Menus keyed by lowercase name.
    pub menus: HashMap<String, QmMenu>,
    /// Open menu (lowercase name).
    pub open: Option<String>,
    /// Local player is a spectator: `QM_MENU_ITEM_TEAM` items are disabled (drawn dimmed, their
    /// hotkeys ignored), as the team / fireteam voice commands refuse spectators
    /// (`CG_TeamVoiceChat_f`: "Can't team voice chat as a spectator.").
    pub spectator: bool,
    /// Menu the wheel was opened on (lowercase name); `back` returns to it.
    pub root: Option<String>,
    /// Sub-menus entered since the wheel was opened.
    pub steps: u8,
    /// Label of the item that opened the current sub-menu (the hub caption).
    pub title: Option<String>,
    /// Wheel pointer offset from the hub centre in mouse counts (`+y` down), at most
    /// [`WHEEL_POINTER_RANGE`] long.
    pub pointer: Vec2,
    /// The gamepad stick placed [`Self::pointer`]; releasing the stick re-centres it.
    pub stick_steered: bool,
}

impl QuickMessageMenu {
    /// Adds parsed menus.
    pub fn extend(&mut self, menus: Vec<QmMenu>) {
        for m in menus {
            self.menus.insert(m.name.to_ascii_lowercase(), m);
        }
    }

    /// Opens `name` as the wheel's root menu (falls back to `wm_quickmessage` when that menu is
    /// missing).
    pub fn open_menu(&mut self, name: &str) {
        self.set_open(name);
        self.root = self.open.clone();
        self.steps = 0;
        self.title = None;
        self.center_pointer();
    }

    fn set_open(&mut self, name: &str) {
        let key = name.to_ascii_lowercase();
        self.open = if self.menus.contains_key(&key) {
            Some(key)
        } else if self.menus.contains_key("wm_quickmessage") {
            Some("wm_quickmessage".to_owned())
        } else {
            None
        };
    }

    fn center_pointer(&mut self) {
        self.pointer = Vec2::ZERO;
        self.stick_steered = false;
    }

    /// Steps back to the menu the wheel was opened on, or closes the wheel when already there.
    pub fn back(&mut self) {
        match self.root.clone() {
            Some(root) if self.steps > 0 && self.open.is_some() => self.open_menu(&root),
            _ => self.open = None,
        }
    }

    /// Adds generated menus (the cgame-drawn fireteam menus) and opens `name`.
    pub fn open_dynamic(&mut self, menus: Vec<QmMenu>, name: &str) {
        self.extend(menus);
        self.open_menu(name);
    }

    /// The open menu.
    #[must_use]
    pub fn current(&self) -> Option<&QmMenu> {
        self.menus.get(self.open.as_deref()?)
    }

    /// Whether `item` can be invoked (team items are disabled for spectators).
    #[must_use]
    pub fn item_enabled(&self, item: &QmItem) -> bool {
        !(item.team && self.spectator)
    }

    /// Handles a hotkey: returns the commands to execute, or `None` if nothing matched. The key
    /// picks the wheel sector showing it; items past the ring's cap answer to their own key.
    pub fn press(&mut self, key: &str) -> Option<Vec<String>> {
        let sectors = self.sectors();
        if let Some(sector) = sectors.iter().find(|s| s.key.eq_ignore_ascii_case(key)) {
            return if sector.enabled {
                self.activate_path(&sector.path)
            } else {
                None
            };
        }
        let index = self
            .current()?
            .items
            .iter()
            .position(|i| i.key.eq_ignore_ascii_case(key) && self.item_enabled(i))?;
        self.activate(index)
    }

    /// Runs item `index` of the open menu: returns the commands to execute, or `None` when
    /// there is no such item or it is disabled.
    pub fn activate(&mut self, index: usize) -> Option<Vec<String>> {
        let item = self.current()?.items.get(index)?.clone();
        if !self.item_enabled(&item) {
            return None;
        }
        let mut execs = Vec::new();
        for action in &item.actions {
            match action {
                QmAction::Exec(cmd) => execs.push(cmd.clone()),
                QmAction::Open(name) => {
                    self.set_open(name);
                    self.steps = self.steps.saturating_add(1);
                    self.title = Some(item_label(&item).to_owned());
                    self.center_pointer();
                }
                QmAction::Close(name) => {
                    if self.open.as_deref() == Some(name.to_ascii_lowercase().as_str()) {
                        self.open = None;
                    }
                }
                QmAction::CloseAll => self.open = None,
            }
        }
        Some(execs)
    }

    /// Runs a wheel sector's [`WheelSector::path`]: every item index in turn, each in the menu
    /// the previous one opened. Returns the commands to execute, or `None` when a step failed.
    pub fn activate_path(&mut self, path: &[usize]) -> Option<Vec<String>> {
        let mut execs = Vec::new();
        for &index in path {
            execs.extend(self.activate(index)?);
        }
        Some(execs)
    }

    /// The non-empty menu `item` opens, unless it is already being folded (`visiting`).
    fn submenu_of(&self, item: &QmItem, visiting: &[String]) -> Option<(String, &QmMenu)> {
        if visiting.len() >= WHEEL_FOLD_DEPTH {
            return None;
        }
        let name = item.actions.iter().rev().find_map(|action| match action {
            QmAction::Open(name) => Some(name.to_ascii_lowercase()),
            _ => None,
        })?;
        if visiting.contains(&name) {
            return None;
        }
        let menu = self.menus.get(&name).filter(|m| !m.items.is_empty())?;
        Some((name, menu))
    }

    /// Messages under `menu` with every nested menu folded in, counted up to just past
    /// [`WHEEL_MAX_SECTORS`].
    fn folded_len(&self, menu: &QmMenu, visiting: &mut Vec<String>) -> usize {
        let mut len = 0usize;
        for item in &menu.items {
            len += match self.submenu_of(item, visiting) {
                Some((name, sub)) => {
                    visiting.push(name);
                    let nested = self.folded_len(sub, visiting);
                    visiting.pop();
                    nested.max(1)
                }
                None => 1,
            };
            if len > WHEEL_MAX_SECTORS {
                break;
            }
        }
        len
    }

    #[allow(clippy::too_many_arguments)]
    fn collect_sectors(
        &self,
        menu: &QmMenu,
        keep_submenus: bool,
        enabled: bool,
        path: &mut Vec<usize>,
        visiting: &mut Vec<String>,
        out: &mut Vec<WheelSector>,
    ) {
        for (index, item) in menu.items.iter().enumerate() {
            if out.len() >= WHEEL_MAX_SECTORS {
                return;
            }
            let enabled = enabled && self.item_enabled(item);
            path.push(index);
            let sub = self.submenu_of(item, visiting);
            // A sub-menu stays one sector when a click is left to spend inside it and its
            // messages fit a single ring; otherwise its items join this ring.
            let fold = match &sub {
                Some((name, sub)) => {
                    visiting.push(name.clone());
                    let fits = keep_submenus && self.folded_len(sub, visiting) <= WHEEL_MAX_SECTORS;
                    if !fits {
                        self.collect_sectors(sub, keep_submenus, enabled, path, visiting, out);
                    }
                    visiting.pop();
                    !fits
                }
                None => false,
            };
            if !fold {
                out.push(WheelSector {
                    label: item_label(item).to_owned(),
                    key: item.key.to_ascii_lowercase(),
                    path: path.clone(),
                    submenu: sub.is_some(),
                    enabled,
                });
            }
            path.pop();
        }
    }

    /// The wheel ring for the open menu, first sector at the top and the rest clockwise.
    ///
    /// Any message is at most two clicks away: on the root ring a sub-menu is one sector as long
    /// as all its messages (nested menus included) fit a single ring, and is otherwise replaced
    /// by its own items; one click in, every nested menu is folded into the ring. Each sector
    /// has one hotkey of its own, so two key taps work the same way. At most
    /// [`WHEEL_MAX_SECTORS`] sectors are returned.
    #[must_use]
    pub fn sectors(&self) -> Vec<WheelSector> {
        let mut out = Vec::new();
        let Some(menu) = self.current() else {
            return out;
        };
        let mut visiting = vec![menu.name.to_ascii_lowercase()];
        self.collect_sectors(
            menu,
            self.steps == 0,
            true,
            &mut Vec::new(),
            &mut visiting,
            &mut out,
        );
        assign_sector_keys(&mut out);
        out
    }
}

/// Stock quick-message root menu name for `cg_quickMessageAlt`.
#[must_use]
pub const fn quick_message_menu_name(alt: bool) -> &'static str {
    if alt {
        "wm_quickmessageAlt"
    } else {
        "wm_quickmessage"
    }
}

/// `mp_QuickMessage` (`CG_QuickMessage_f`): opens the classic or Alt menu.
fn cmd_quick_message(ctx: &mut CmdContext<'_>, _args: &CmdArgs) {
    let alt = ctx.cvars.get_bool("cg_quickMessageAlt").unwrap_or(false);
    let menu = quick_message_menu_name(alt);
    ctx.dispatched
        .push(CmdArgs::tokenize(&format!("{OPEN_TOKEN} {menu}")));
}

/// Startup: replaces the placeholder `mp_quickmessage` with the data-driven menus.
fn register_quick_message_command(registry: Option<ResMut<CommandRegistry>>) {
    let Some(mut reg) = registry else { return };
    reg.remove("mp_quickmessage");
    reg.add(
        "mp_QuickMessage",
        "Opens the voice chat menu.",
        cmd_quick_message,
    );
}

/// Loads the stock menus (built-in copy first, base `etmain` game data overriding it when mounted;
/// game mods cannot override quick-message menus).
fn load_quick_message_menus(vfs: Option<Res<AudioVfs>>, mut qm: ResMut<QuickMessageMenu>) {
    if qm.menus.is_empty() {
        qm.extend(parse_quick_message_menus(DEFAULT_MENUS));
    }
    let Some(vfs) = vfs else { return };
    if !vfs.is_changed() {
        return;
    }
    qm.menus.clear();
    qm.extend(parse_quick_message_menus(DEFAULT_MENUS));
    for file in QUICK_MESSAGE_MENU_FILES {
        if let Ok(text) = vfs.0.read_base_text(file) {
            qm.extend(parse_quick_message_menus(&text));
        }
    }
}

/// Opens / toggles menus from `qm_open` dispatches.
fn handle_quick_message_commands(
    mut cmds: MessageReader<LocalCommandEvent>,
    screen: Res<State<UiScreen>>,
    mut qm: ResMut<QuickMessageMenu>,
) {
    for ev in cmds.read() {
        if ev.name() != OPEN_TOKEN {
            continue;
        }
        if qm.open.is_some() || *screen.get() != UiScreen::InGame {
            qm.open = None;
        } else {
            qm.open_menu(ev.0.argv(1));
        }
    }
}

/// Tracks whether the local player is a spectator (`QM_MENU_ITEM_TEAM` gating).
fn sync_quick_message_team_system(
    session: Option<Res<crate::bridge::ClientGameSession>>,
    mut qm: ResMut<QuickMessageMenu>,
) {
    let spectator = session.is_some_and(|s| {
        let state = &s.cgame.state;
        !state.players.get(&state.local_client_num).is_some_and(|p| {
            matches!(
                p.team,
                etgold_cgame::Team::Axis | etgold_cgame::Team::Allies
            )
        })
    });
    if qm.spectator != spectator {
        qm.spectator = spectator;
    }
}

/// Quick-message menu plugin.
pub struct QuickMessagePlugin;

impl Plugin for QuickMessagePlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<QuickMessageMenu>()
            .add_systems(Startup, register_quick_message_command)
            .add_systems(
                PreUpdate,
                quick_message_input
                    .after(InputSystems)
                    .after(InputSets::Translate),
            )
            .add_systems(
                Update,
                (
                    load_quick_message_menus,
                    sync_quick_message_team_system,
                    handle_quick_message_commands.after(CmdSystems::Execute),
                    quick_message_pointer_system
                        .after(InputSets::Poll)
                        .before(CmdSystems::Execute),
                ),
            )
            .add_systems(EguiPrimaryContextPass, render_quick_message_menu);
    }
}

#[cfg(test)]
mod tests;
