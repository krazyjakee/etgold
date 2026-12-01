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
use bevy_egui::{EguiContexts, EguiPrimaryContextPass, egui};
use etgold_cvar::CmdArgs;

use crate::audio::AudioVfs;
use crate::cmd::{CmdContext, CmdSystems, CommandRegistry, LocalCommandEvent};
use crate::input::{
    BindKeyInput, ConsoleCommandEvent, GamepadTelemetry, InputSets, InputState, PadKey, PadKeyInput,
};
use crate::ui::ingame_menu::IngameMenuState;
use crate::ui::state::{CvarStore, HudViewModel};
use crate::ui::theme::egui_colors;
use crate::ui::{UiOverlays, UiScreen};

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
                "exec" => Some(QmAction::Exec(rest.trim_matches('"').to_owned())),
                _ => None,
            }
        })
        .collect()
}

fn parse_item(line: &str, team: bool) -> Option<QmItem> {
    let inner = &line[line.find('(')? + 1..line.rfind(')')?];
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

/// `mp_QuickMessage` (`CG_QuickMessage_f`): opens the classic or Alt menu.
fn cmd_quick_message(ctx: &mut CmdContext<'_>, _args: &CmdArgs) {
    let alt = ctx.cvars.get_bool("cg_quickMessageAlt").unwrap_or(false);
    let menu = if alt {
        "wm_quickmessageAlt"
    } else {
        "wm_quickmessage"
    };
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

fn key_name(code: KeyCode) -> Option<char> {
    use KeyCode as K;
    const LETTERS: [KeyCode; 26] = [
        K::KeyA,
        K::KeyB,
        K::KeyC,
        K::KeyD,
        K::KeyE,
        K::KeyF,
        K::KeyG,
        K::KeyH,
        K::KeyI,
        K::KeyJ,
        K::KeyK,
        K::KeyL,
        K::KeyM,
        K::KeyN,
        K::KeyO,
        K::KeyP,
        K::KeyQ,
        K::KeyR,
        K::KeyS,
        K::KeyT,
        K::KeyU,
        K::KeyV,
        K::KeyW,
        K::KeyX,
        K::KeyY,
        K::KeyZ,
    ];
    const DIGITS: [KeyCode; 10] = [
        K::Digit0,
        K::Digit1,
        K::Digit2,
        K::Digit3,
        K::Digit4,
        K::Digit5,
        K::Digit6,
        K::Digit7,
        K::Digit8,
        K::Digit9,
    ];
    if let Some(i) = LETTERS.iter().position(|k| *k == code) {
        return Some((b'a' + i as u8) as char);
    }
    DIGITS
        .iter()
        .position(|k| *k == code)
        .map(|i| (b'0' + i as u8) as char)
}

/// Feeds this frame's just-pressed bindable keys to the open menu and returns the first key an
/// `execKey` item matched together with the commands it runs.
fn match_hotkey(
    qm: &mut QuickMessageMenu,
    pressed: impl IntoIterator<Item = KeyCode>,
) -> Option<(KeyCode, Vec<String>)> {
    pressed.into_iter().find_map(|code| {
        let ch = key_name(code)?;
        qm.press(&ch.to_string()).map(|execs| (code, execs))
    })
}

/// Whether `button` was pressed this frame, consuming the press so `poll_input_system` never
/// also fires its gameplay bind (`+attack`).
fn take_press<T>(input: &mut ButtonInput<T>, button: T) -> bool
where
    T: Clone + Copy + Eq + std::hash::Hash + Send + Sync + 'static,
{
    let pressed = input.just_pressed(button);
    if pressed {
        input.clear_just_pressed(button);
    }
    pressed
}

/// A wheel click: runs the sector under the pointer and returns its commands. Disabled sectors
/// do nothing, and a click on the hub steps back / closes the wheel.
fn click_wheel(qm: &mut QuickMessageMenu) -> Vec<String> {
    let sectors = qm.sectors();
    match wheel_hover(qm.pointer, sectors.len()).and_then(|i| sectors.get(i)) {
        Some(sector) if sector.enabled => qm.activate_path(&sector.path).unwrap_or_default(),
        Some(_) => Vec::new(),
        None => {
            qm.back();
            Vec::new()
        }
    }
}

/// `execKey` and wheel-click handling. Runs in `PreUpdate` after [`InputSets::Translate`] and
/// reads the layout-aware [`BindKeyInput`] (`in_physicalKeys 0` letters follow the key labels),
/// consuming matched hotkeys there so `poll_input_system` never also fires their gameplay
/// binds. Left click / pad `A` pick the highlighted sector and right click / pad `B` step back;
/// those presses are consumed the same way while the wheel is up.
#[allow(clippy::too_many_arguments)]
fn quick_message_input(
    mut bind_keys: ResMut<BindKeyInput>,
    mut keys: ResMut<ButtonInput<KeyCode>>,
    mut mouse: ResMut<ButtonInput<MouseButton>>,
    mut pad_keys: ResMut<PadKeyInput>,
    mut qm: ResMut<QuickMessageMenu>,
    overlays: Res<UiOverlays>,
    screen: Res<State<UiScreen>>,
    ingame_menu: Option<Res<IngameMenuState>>,
    mut out: MessageWriter<ConsoleCommandEvent>,
) {
    if qm.open.is_none() {
        return;
    }
    if *screen.get() != UiScreen::InGame
        || overlays.captures_cursor_or_keys()
        || ingame_menu.is_some_and(|menu| menu.open)
    {
        qm.open = None;
        return;
    }
    let shift = bind_keys
        .keys
        .any_pressed([KeyCode::ShiftLeft, KeyCode::ShiftRight]);
    let esc = bind_keys.keys.just_pressed(KeyCode::Escape) || keys.just_pressed(KeyCode::Escape);
    // Shift+Esc is left to the console toggle; plain Esc only closes this menu.
    if esc && !shift {
        bind_keys.keys.clear_just_pressed(KeyCode::Escape);
        keys.clear_just_pressed(KeyCode::Escape);
        qm.open = None;
        return;
    }
    // Both buttons of each pair are always consumed, even when only one acts.
    let select_mouse = take_press(&mut mouse, MouseButton::Left);
    let select_pad = take_press(&mut pad_keys.0, PadKey::A);
    let back_mouse = take_press(&mut mouse, MouseButton::Right);
    let back_pad = take_press(&mut pad_keys.0, PadKey::B);

    let pressed: Vec<KeyCode> = bind_keys.keys.get_just_pressed().copied().collect();
    let execs = if let Some((code, execs)) = match_hotkey(&mut qm, pressed) {
        bind_keys.keys.clear_just_pressed(code);
        execs
    } else if back_mouse || back_pad {
        qm.back();
        Vec::new()
    } else if select_mouse || select_pad {
        click_wheel(&mut qm)
    } else {
        Vec::new()
    };
    for cmd in execs {
        out.write(ConsoleCommandEvent(cmd));
    }
}

/// Steers the wheel pointer while the wheel is up: this frame's mouse counts move it instead of
/// the view (`poll_input_system` has just queued them in [`InputState::pending_mouse`]), and a
/// deflected right stick points it directly. Runs after [`InputSets::Poll`] and before the
/// usercmd is assembled.
fn quick_message_pointer_system(
    mut qm: ResMut<QuickMessageMenu>,
    mut state: ResMut<InputState>,
    pad: Option<Res<GamepadTelemetry>>,
) {
    if qm.open.is_none() {
        return;
    }
    let delta = std::mem::take(&mut state.pending_mouse);
    let stick = pad.map_or(Vec2::ZERO, |p| Vec2::from(p.processed_right_stick));
    let mut pointer = qm.pointer;
    let mut stick_steered = qm.stick_steered;
    if stick.is_finite() && stick.length() > WHEEL_STICK_THRESHOLD {
        // The stick aims the wheel, not the view (RX / RY of `cl.joystickAxis`).
        state.joystick_axes[2] = 0.0;
        state.joystick_axes[3] = 0.0;
        pointer = stick.clamp_length_max(1.0) * WHEEL_POINTER_RANGE;
        stick_steered = true;
    } else if stick_steered {
        pointer = Vec2::ZERO;
        stick_steered = false;
    }
    if delta.is_finite() && delta != Vec2::ZERO {
        pointer = (pointer + delta).clamp_length_max(WHEEL_POINTER_RANGE);
    }
    if !pointer.is_finite() {
        pointer = Vec2::ZERO;
    }
    if pointer != qm.pointer || stick_steered != qm.stick_steered {
        qm.pointer = pointer;
        qm.stick_steered = stick_steered;
    }
}

/// Unit vector for a wheel angle (0 is up, growing clockwise; screen space, `+y` down).
fn wheel_dir(angle: f32) -> egui::Vec2 {
    egui::vec2(angle.sin(), -angle.cos())
}

/// Points along the arc of radius `radius` from angle `from` to `to`.
fn arc_points(center: egui::Pos2, radius: f32, from: f32, to: f32) -> Vec<egui::Pos2> {
    let steps = (((to - from).abs() / 0.05).ceil() as usize).clamp(2, 96);
    (0..=steps)
        .map(|k| {
            let t = k as f32 / steps as f32;
            center + wheel_dir(from + (to - from) * t) * radius
        })
        .collect()
}

/// Paints the ring segment between `inner` / `outer` radii and `from` / `to` angles.
fn paint_ring_segment(
    painter: &egui::Painter,
    center: egui::Pos2,
    (inner, outer): (f32, f32),
    (from, to): (f32, f32),
    fill: egui::Color32,
    stroke: egui::Stroke,
) {
    let inner_arc = arc_points(center, inner, from, to);
    let outer_arc = arc_points(center, outer, from, to);
    let mut mesh = egui::Mesh::default();
    for (a, b) in inner_arc.iter().zip(&outer_arc) {
        mesh.colored_vertex(*a, fill);
        mesh.colored_vertex(*b, fill);
    }
    for k in 0..inner_arc.len().saturating_sub(1) as u32 {
        let i = k * 2;
        mesh.add_triangle(i, i + 1, i + 3);
        mesh.add_triangle(i, i + 3, i + 2);
    }
    painter.add(egui::Shape::mesh(mesh));
    if stroke.width > 0.0 {
        let mut outline = outer_arc;
        outline.extend(inner_arc.into_iter().rev());
        painter.add(egui::Shape::closed_line(outline, stroke));
    }
}

/// Paints `text` word-wrapped to `wrap_width` and centred on `pos`.
fn paint_centered_text(
    painter: &egui::Painter,
    pos: egui::Pos2,
    text: &str,
    font: egui::FontId,
    color: egui::Color32,
    wrap_width: f32,
) {
    let mut job = egui::text::LayoutJob::simple(text.to_owned(), font, color, wrap_width);
    job.halign = egui::Align::Center;
    job.wrap.max_rows = 3;
    let galley = painter.layout_job(job);
    painter.galley(
        egui::pos2(pos.x, pos.y - galley.size().y * 0.5),
        galley,
        color,
    );
}

/// Paints a sector's hotkey as a keyboard keycap with a `cap`-sized face centred on `pos`, so
/// it reads as the key to press rather than as part of the label.
fn paint_keycap(
    painter: &egui::Painter,
    pos: egui::Pos2,
    key: &str,
    font: &egui::FontId,
    cap: f32,
    enabled: bool,
) {
    let (face, edge, text) = if enabled {
        (
            egui_colors::ET_LIMBO_CHASSIS,
            egui_colors::ET_LIMBO_BEVEL_LIGHT,
            egui_colors::ET_TEXT_HOVER,
        )
    } else {
        (
            egui_colors::ET_LIMBO_PLATE,
            egui_colors::BORDER_GUNMETAL,
            egui_colors::TEXT_MUTED,
        )
    };
    let corner = egui::CornerRadius::same((cap * 0.18).clamp(1.0, 6.0) as u8);
    let rect = egui::Rect::from_center_size(pos, egui::vec2(cap, cap));
    // The key's skirt shows below its face.
    painter.rect_filled(
        rect.translate(egui::vec2(0.0, cap * 0.12)),
        corner,
        egui_colors::ET_LIMBO_BEVEL_DARK,
    );
    painter.rect(
        rect,
        corner,
        face,
        egui::Stroke::new(1.0, edge),
        egui::StrokeKind::Inside,
    );
    let glyph: String = key.to_ascii_uppercase().chars().take(2).collect();
    let galley = painter.layout_no_wrap(glyph, font.clone(), text);
    painter.galley(rect.center() - galley.size() * 0.5, galley, text);
}

/// Draws the open menu as a wheel in the centre of the screen: one ring of sectors (hotkey
/// keycap by the hub, label beyond it, a gold rim on sectors opening another ring), the hub
/// with the current category and the back hint, and the wheel pointer.
fn render_quick_message_menu(
    mut contexts: EguiContexts,
    qm: Res<QuickMessageMenu>,
    cvars: Option<Res<CvarStore>>,
    hud: Option<Res<HudViewModel>>,
) {
    if qm.current().is_none() {
        return;
    }
    let Ok(ctx) = contexts.ctx_mut() else { return };
    let content = ctx.content_rect();
    let hud_scale = cvars
        .as_deref()
        .and_then(|c| c.0.get_f32("cg_hudScale"))
        .filter(|s| s.is_finite() && *s > 0.0 && (*s - 1.0).abs() > f32::EPSILON)
        .or_else(|| {
            hud.as_deref()
                .map(|h| h.hud_scale)
                .filter(|s| s.is_finite() && *s > 0.0)
        })
        .unwrap_or(1.0);
    let side = content.width().min(content.height());
    if !side.is_finite() || side <= 0.0 {
        return;
    }
    let outer = (side * 0.27 * hud_scale.clamp(0.6, 1.6)).min(side * 0.47);
    let inner = outer * WHEEL_HUB_RATIO;
    let band = outer - inner;
    let center = content.center();
    let painter = ctx.layer_painter(egui::LayerId::new(
        egui::Order::Foreground,
        egui::Id::new("etgold_quick_message_wheel"),
    ));

    let sectors = qm.sectors();
    let hovered = wheel_hover(qm.pointer, sectors.len()).filter(|&i| sectors[i].enabled);
    let count = sectors.len().max(1) as f32;
    let step = std::f32::consts::TAU / count;
    // A constant ~3 px gap between neighbours, measured mid-band.
    let gap = if sectors.len() > 1 {
        (1.5 / (inner + band * 0.5)).min(step * 0.2)
    } else {
        0.0
    };
    let crowded = if sectors.len() > 10 { 0.9 } else { 1.0 };
    let label_font = egui::FontId::proportional((outer * 0.052 * crowded).clamp(10.0, 24.0));
    let cap = (outer * 0.075).clamp(14.0, 30.0);
    let key_font = egui::FontId::monospace(cap * 0.64);
    let border = egui::Stroke::new(1.0, egui_colors::ET_BORDER);

    for (i, sector) in sectors.iter().enumerate() {
        let mid = i as f32 * step;
        let span = (mid - step * 0.5 + gap, mid + step * 0.5 - gap);
        let hot = hovered == Some(i);
        let (fill, stroke, text) = if hot {
            (
                egui_colors::ET_HEADER_OLIVE,
                egui::Stroke::new(1.5, egui_colors::ACCENT_GOLD),
                egui_colors::ET_TEXT_HOVER,
            )
        } else if sector.enabled {
            (
                egui_colors::ET_WINDOW_INGAME_BG,
                border,
                egui_colors::TEXT_PARCHMENT,
            )
        } else {
            (egui_colors::ET_ROW_DARK, border, egui_colors::TEXT_MUTED)
        };
        paint_ring_segment(&painter, center, (inner, outer), span, fill, stroke);
        if sector.submenu {
            let rim = if sector.enabled {
                egui_colors::ACCENT_GOLD
            } else {
                egui_colors::TEXT_MUTED
            };
            paint_ring_segment(
                &painter,
                center,
                (outer - (band * 0.03).max(2.0), outer),
                span,
                rim.gamma_multiply(if hot { 1.0 } else { 0.55 }),
                egui::Stroke::NONE,
            );
        }

        // The hotkey keycap hugs the hub; the label takes the rest of the band.
        let dir = wheel_dir(mid);
        let keys_inner = inner + band * 0.06;
        let keys_depth = if sector.key.is_empty() {
            0.0
        } else {
            cap * 1.12
        };
        if !sector.key.is_empty() {
            paint_keycap(
                &painter,
                center + dir * (keys_inner + keys_depth * 0.5),
                &sector.key,
                &key_font,
                cap,
                sector.enabled,
            );
        }

        // Horizontal text in a wedge: side sectors have the band's remaining width to spend,
        // top and bottom sectors only their arc.
        let label_inner = keys_inner + keys_depth;
        let label_radius = (label_inner + outer) * 0.5;
        let room = (outer - label_inner - band * 0.1).max(0.0);
        let arc = if sectors.len() > 1 {
            step * label_radius
        } else {
            band * 1.6
        };
        let wrap = (room * dir.x.abs() + arc.min(band * 1.6) * 0.8 * dir.y.abs())
            .clamp(band * 0.35, band * 1.3);
        paint_centered_text(
            &painter,
            center + dir * label_radius,
            &sector.label,
            label_font.clone(),
            text,
            wrap,
        );
    }

    // Hub: where the ring came from, and how to leave it.
    painter.circle(
        center,
        (inner - 3.0).max(1.0),
        egui_colors::ET_WINDOW_INGAME_BG,
        border,
    );
    let title = qm.title.as_deref().unwrap_or("Message").to_uppercase();
    let hint = if qm.steps > 0 {
        "RIGHT CLICK: BACK"
    } else {
        "RIGHT CLICK: CLOSE"
    };
    paint_centered_text(
        &painter,
        center - egui::vec2(0.0, inner * 0.14),
        &title,
        egui::FontId::proportional((outer * 0.056).clamp(10.0, 26.0)),
        egui_colors::ET_TEXT_HEADER,
        inner * 1.5,
    );
    paint_centered_text(
        &painter,
        center + egui::vec2(0.0, inner * 0.46),
        hint,
        egui::FontId::proportional((outer * 0.036).clamp(8.0, 16.0)),
        egui_colors::TEXT_MUTED,
        inner * 1.5,
    );

    // Wheel pointer (the view is frozen while the wheel is up).
    if qm.pointer.length_squared() > 1.0 {
        let offset = qm.pointer.clamp_length_max(WHEEL_POINTER_RANGE) / WHEEL_POINTER_RANGE;
        let pos = center + egui::vec2(offset.x, offset.y) * outer;
        painter.circle(
            pos,
            (outer * 0.014).clamp(3.0, 7.0),
            egui_colors::ET_TEXT_HOVER,
            egui::Stroke::new(1.5, egui_colors::ET_LIMBO_BEVEL_DARK),
        );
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
                    handle_quick_message_commands,
                    quick_message_pointer_system
                        .after(InputSets::Poll)
                        .before(CmdSystems::Execute),
                ),
            )
            .add_systems(EguiPrimaryContextPass, render_quick_message_menu);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::voice::voice_command_to_server;

    #[test]
    fn parses_stock_menus_and_v_s_p_sends_vsay_team_path_cleared() {
        let mut qm = QuickMessageMenu::default();
        qm.extend(parse_quick_message_menus(DEFAULT_MENUS));
        assert!(qm.menus.len() >= 8);
        let main = &qm.menus["wm_quickmessage"];
        assert_eq!(main.items[0].text, "S. Statements");
        assert_eq!(main.items[0].key, "s");
        assert!(main.items[0].team);
        assert!(!main.items[4].team, "G. Global is not a team item");

        // V -> S -> P.
        qm.open_menu("wm_quickmessage");
        assert_eq!(qm.press("s"), Some(vec![]));
        assert_eq!(qm.open.as_deref(), Some("wm_quickstatements"));
        let execs = qm.press("P").unwrap();
        assert_eq!(execs, vec!["VoiceTeamChat PathCleared".to_owned()]);
        assert!(qm.open.is_none());
        let sent = voice_command_to_server(&CmdArgs::tokenize(&execs[0]));
        assert_eq!(sent.as_deref(), Some("vsay_team PathCleared"));

        // F. Function runs wm_sayPlayerClass; unknown keys do nothing.
        qm.open_menu("wm_quickmessage");
        assert_eq!(qm.press("z"), None);
        assert_eq!(qm.press("f"), Some(vec!["wm_sayPlayerClass".to_owned()]));
        // Missing menus fall back to the classic one.
        qm.open_menu("wm_no_such_menu");
        assert_eq!(qm.open.as_deref(), Some("wm_quickmessage"));
    }

    #[test]
    fn fallback_menus_cover_alt_and_fireteam_variants() {
        // #301: `cg_quickMessageAlt 1` and `mp_fireteammsg` work without the stock menu files.
        let mut qm = QuickMessageMenu::default();
        qm.extend(parse_quick_message_menus(DEFAULT_MENUS));
        for name in [
            "wm_quickmessagealt",
            "wm_ftquickmessage",
            "wm_ftquickmessagealt",
            "wm_ftquickstatements_alt",
        ] {
            assert!(qm.menus.contains_key(name), "{name} missing");
        }
        qm.open_menu("wm_quickmessageAlt");
        assert_eq!(qm.open.as_deref(), Some("wm_quickmessagealt"));
        assert_eq!(qm.press("1"), Some(vec![]));
        assert_eq!(
            qm.press("1"),
            Some(vec!["VoiceTeamChat PathCleared".to_owned()])
        );
        qm.open_menu("wm_ftquickmessage");
        assert_eq!(qm.press("s"), Some(vec![]));
        assert_eq!(
            qm.press("p"),
            Some(vec!["VoiceFireteamChat PathCleared".to_owned()])
        );
        assert!(qm.open.is_none());
    }

    #[test]
    fn spectators_cannot_invoke_team_items() {
        // #301: `QM_MENU_ITEM_TEAM` is checked against the local team.
        let mut qm = QuickMessageMenu::default();
        qm.extend(parse_quick_message_menus(DEFAULT_MENUS));
        qm.spectator = true;
        qm.open_menu("wm_quickmessage");
        let main = qm.current().unwrap().clone();
        assert!(
            !qm.item_enabled(&main.items[0]),
            "S. Statements is a team item"
        );
        assert!(qm.item_enabled(&main.items[4]), "G. Global stays available");
        assert_eq!(qm.press("s"), None);
        assert_eq!(qm.open.as_deref(), Some("wm_quickmessage"));
        assert_eq!(qm.press("g"), Some(vec![]));
        assert_eq!(qm.press("h"), Some(vec!["VoiceChat Hi".to_owned()]));
        qm.spectator = false;
        qm.open_menu("wm_quickmessage");
        assert_eq!(qm.press("s"), Some(vec![]));
    }

    #[test]
    fn parses_pak_style_items_with_plain_text() {
        let text = r#"
	#define QM_MENU_ITEM( WINDOWTEXT, ACTION, KEY, POS )				\
    execKey KEY { ACTION }
QM_MENU_START( "wm_quickmessageAlt" )
	QM_MENU_ITEM_TEAM( 	"1. Statements", 	close wm_quickmessageAlt; 	open wm_quickstatements_alt, 	"1", 0 )
	QM_MENU_ITEM( "5. Global",	 	close wm_quickmessageAlt; 	open wm_quickglobal_alt, 		"5", 4 )
QM_MENU_END
"#;
        let menus = parse_quick_message_menus(text);
        assert_eq!(menus.len(), 1);
        assert_eq!(menus[0].items.len(), 2);
        assert_eq!(menus[0].items[0].key, "1");
        assert_eq!(
            menus[0].items[1].actions,
            vec![
                QmAction::Close("wm_quickmessageAlt".into()),
                QmAction::Open("wm_quickglobal_alt".into())
            ]
        );
        assert_eq!(key_name(KeyCode::KeyP), Some('p'));
        assert_eq!(key_name(KeyCode::Digit7), Some('7'));
        assert_eq!(key_name(KeyCode::Space), None);
    }

    fn qm_app() -> App {
        let mut app = App::new();
        app.add_plugins(bevy::state::app::StatesPlugin)
            .init_state::<UiScreen>()
            .init_resource::<UiOverlays>()
            .init_resource::<IngameMenuState>()
            .init_resource::<BindKeyInput>()
            .init_resource::<ButtonInput<KeyCode>>()
            .init_resource::<ButtonInput<MouseButton>>()
            .init_resource::<PadKeyInput>()
            .init_resource::<InputState>()
            .init_resource::<QuickMessageMenu>()
            .add_message::<ConsoleCommandEvent>()
            .add_systems(
                Update,
                (quick_message_input, quick_message_pointer_system).chain(),
            );
        app.world_mut()
            .resource_mut::<NextState<UiScreen>>()
            .set(UiScreen::InGame);
        app.update();
        let mut qm = app.world_mut().resource_mut::<QuickMessageMenu>();
        qm.extend(parse_quick_message_menus(DEFAULT_MENUS));
        qm.open_menu("wm_quickmessage");
        app
    }

    fn press(app: &mut App, physical: KeyCode, typed: &str) {
        let mut keys = app.world_mut().resource_mut::<BindKeyInput>();
        keys.keys.clear();
        keys.apply(
            physical,
            &bevy::input::keyboard::Key::Character(typed.into()),
            true,
            false,
        );
        app.update();
    }

    #[test]
    fn hotkeys_consume_layout_aware_bind_keys() {
        let mut app = qm_app();
        // Dvorak: the QWERTY `;` position types "s" -> S. Statements.
        press(&mut app, KeyCode::Semicolon, "s");
        let world = app.world();
        assert_eq!(
            world.resource::<QuickMessageMenu>().open.as_deref(),
            Some("wm_quickstatements")
        );
        let keys = &world.resource::<BindKeyInput>().keys;
        assert!(keys.pressed(KeyCode::KeyS));
        assert!(
            !keys.just_pressed(KeyCode::KeyS),
            "matched hotkey must not reach gameplay binds (`+back`)"
        );

        // `P. Path Cleared.` runs its exec line and closes the menu.
        press(&mut app, KeyCode::KeyR, "p");
        let sent: Vec<_> = app
            .world()
            .resource::<Messages<ConsoleCommandEvent>>()
            .iter_current_update_messages()
            .cloned()
            .collect();
        assert_eq!(
            sent,
            vec![ConsoleCommandEvent("VoiceTeamChat PathCleared".to_owned())]
        );
        assert!(app.world().resource::<QuickMessageMenu>().open.is_none());

        // Unmatched keys are left for gameplay binds.
        app.world_mut()
            .resource_mut::<QuickMessageMenu>()
            .open_menu("wm_quickmessage");
        press(&mut app, KeyCode::KeyZ, "z");
        assert!(
            app.world()
                .resource::<BindKeyInput>()
                .keys
                .just_pressed(KeyCode::KeyZ)
        );
    }

    #[test]
    fn menu_closes_with_esc_menu_or_leaving_the_game() {
        let mut app = qm_app();
        app.world_mut().resource_mut::<IngameMenuState>().open = true;
        app.update();
        assert!(app.world().resource::<QuickMessageMenu>().open.is_none());

        let mut app = qm_app();
        app.world_mut()
            .resource_mut::<NextState<UiScreen>>()
            .set(UiScreen::MainMenu);
        app.update();
        assert!(app.world().resource::<QuickMessageMenu>().open.is_none());
    }

    /// Every sector of a ring has a hotkey of its own.
    fn assert_unique_keys(ring: &[WheelSector]) {
        for (i, sector) in ring.iter().enumerate() {
            assert!(!sector.key.is_empty(), "{} has no hotkey", sector.label);
            assert!(
                ring[..i].iter().all(|other| other.key != sector.key),
                "{} shares the `{}` hotkey",
                sector.label,
                sector.key
            );
        }
    }

    /// Every message a ring offers, as `(hotkey taps, commands)`, clicking through sub-menus.
    fn wheel_messages(qm: &mut QuickMessageMenu, root: &str) -> Vec<(String, Vec<String>)> {
        let mut found = Vec::new();
        qm.open_menu(root);
        assert_unique_keys(&qm.sectors());
        for first in qm.sectors() {
            qm.open_menu(root);
            let execs = qm.activate_path(&first.path).expect("first click");
            if !first.submenu {
                assert!(qm.open.is_none(), "{} leaves the wheel open", first.label);
                found.push((first.key.clone(), execs));
                continue;
            }
            assert!(execs.is_empty());
            let ring = qm.sectors();
            assert!(!ring.is_empty() && ring.len() <= WHEEL_MAX_SECTORS);
            assert_unique_keys(&ring);
            for second in ring {
                assert!(!second.submenu, "{} needs a third click", second.label);
                qm.open_menu(root);
                qm.activate_path(&first.path).unwrap();
                let execs = qm.activate_path(&second.path).expect("second click");
                assert!(qm.open.is_none(), "{} leaves the wheel open", second.label);
                found.push((format!("{} > {}", first.key, second.key), execs));
            }
        }
        found
    }

    #[test]
    fn wheel_reaches_every_stock_message_in_two_clicks() {
        let mut qm = QuickMessageMenu::default();
        qm.extend(parse_quick_message_menus(DEFAULT_MENUS));
        for root in [
            "wm_quickmessage",
            "wm_quickmessageAlt",
            "wm_ftquickmessage",
            "wm_ftquickmessageAlt",
        ] {
            qm.open_menu(root);
            let ring = qm.sectors();
            assert_eq!(ring.len(), 7, "{root}");
            assert_eq!(ring[0].label, "Statements");
            assert!(ring[0].submenu);
            assert!(!ring[5].submenu, "Function sends straight away");

            let messages = wheel_messages(&mut qm, root);
            assert!(messages.len() > 50, "{root}: {}", messages.len());
            for (keys, execs) in &messages {
                assert_eq!(execs.len(), 1, "{root} {keys}: {execs:?}");
            }
        }

        // `More Globals` is folded into the Global ring: its messages keep their letter when it
        // is free (`T`, `O`, and `G` now that the sub-menu item is gone) and take a spare one
        // otherwise, so two taps reach every message.
        let messages = wheel_messages(&mut qm, "wm_quickmessage");
        let sent = |keys: &str| {
            messages
                .iter()
                .find(|(k, _)| k == keys)
                .map(|(_, execs)| execs[0].as_str())
        };
        assert_eq!(sent("s > p"), Some("VoiceTeamChat PathCleared"));
        assert_eq!(sent("f"), Some("wm_sayPlayerClass"));
        assert_eq!(sent("g > h"), Some("VoiceChat Hi"));
        assert_eq!(sent("g > w"), Some("VoiceChat EnemyWeak"));
        assert_eq!(sent("g > t"), Some("VoiceChat Thanks"));
        assert_eq!(sent("g > e"), Some("VoiceChat Welcome"));
        assert_eq!(sent("g > r"), Some("VoiceChat Sorry"));
        assert_eq!(sent("g > l"), Some("VoiceChat HoldFire"));
        assert_eq!(sent("g > g"), Some("VoiceChat GoodGame"));

        // The hotkeys pick what the ring shows: V, G, G is Good Game.
        qm.open_menu("wm_quickmessage");
        assert_eq!(qm.press("g"), Some(vec![]));
        assert_eq!(qm.title.as_deref(), Some("Global"));
        assert_eq!(qm.sectors().len(), 13);
        assert_eq!(qm.press("G"), Some(vec!["VoiceChat GoodGame".to_owned()]));
        assert!(qm.open.is_none());

        // `cg_quickMessageAlt`: folded items continue the digits, then fall back to letters.
        qm.open_menu("wm_quickmessageAlt");
        assert_eq!(qm.press("5"), Some(vec![]));
        let keys: Vec<String> = qm.sectors().into_iter().map(|s| s.key).collect();
        assert_eq!(
            keys,
            [
                "1", "2", "3", "4", "5", "6", "7", "8", "9", "0", "s", "h", "g"
            ]
        );
        assert_eq!(qm.press("8"), Some(vec!["VoiceChat Thanks".to_owned()]));
    }

    #[test]
    fn wheel_folds_oversized_and_looping_menus() {
        let item = |text: &str, key: &str, actions: Vec<QmAction>| QmItem {
            text: text.to_owned(),
            key: key.to_owned(),
            actions,
            team: false,
        };
        let mut qm = QuickMessageMenu::default();
        qm.extend(parse_quick_message_menus(DEFAULT_MENUS));
        // A root whose `General` item holds the whole voice menu: too many messages for one
        // ring, so its categories join the root ring instead of costing a third click.
        qm.extend(vec![
            QmMenu {
                name: "outer".into(),
                items: vec![
                    item(
                        "G. General",
                        "g",
                        vec![QmAction::Open("wm_quickmessage".into())],
                    ),
                    item("A. Attack", "a", vec![QmAction::Exec("attack".into())]),
                ],
            },
            QmMenu {
                name: "ping".into(),
                items: vec![
                    item("A. Pong", "a", vec![QmAction::Open("pong".into())]),
                    item("B. Stay", "b", vec![QmAction::Exec("stay".into())]),
                ],
            },
            QmMenu {
                name: "pong".into(),
                items: vec![
                    item("C. Ping", "c", vec![QmAction::Open("ping".into())]),
                    item("D. Me", "d", vec![QmAction::Open("pong".into())]),
                    item("E. Go", "e", vec![QmAction::Exec("go".into())]),
                ],
            },
        ]);
        qm.open_menu("outer");
        let ring = qm.sectors();
        let labels: Vec<&str> = ring.iter().map(|s| s.label.as_str()).collect();
        assert_eq!(
            labels,
            [
                "Statements",
                "Requests",
                "Commands",
                "Talk",
                "Global",
                "Function",
                "Objectives",
                "Attack"
            ]
        );
        assert_eq!(ring[0].key, "s");
        assert_eq!(ring[0].path, [0, 0]);
        assert!(ring[0].submenu && !ring[7].submenu);
        assert_eq!(qm.activate_path(&ring[0].path), Some(vec![]));
        assert_eq!(qm.open.as_deref(), Some("wm_quickstatements"));
        assert_eq!(qm.steps, 2);
        qm.back();
        assert_eq!(qm.open.as_deref(), Some("outer"));
        assert_eq!(qm.steps, 0);
        qm.back();
        assert!(qm.open.is_none());

        // Menus that open each other terminate: an item leading back into a menu already on
        // the ring stays a plain sector.
        qm.open_menu("ping");
        let ring = qm.sectors();
        assert_eq!(ring.len(), 2);
        assert!(ring[0].submenu);
        qm.activate_path(&ring[0].path).unwrap();
        let ring = qm.sectors();
        let labels: Vec<&str> = ring.iter().map(|s| s.label.as_str()).collect();
        assert_eq!(labels, ["Pong", "Stay", "Me", "Go"]);
        assert_eq!(ring[1].key, "b");
        assert_eq!(
            qm.activate_path(&ring[1].path),
            Some(vec!["stay".to_owned()])
        );
    }

    #[test]
    fn wheel_disables_team_sectors_for_spectators() {
        let mut qm = QuickMessageMenu::default();
        qm.extend(parse_quick_message_menus(DEFAULT_MENUS));
        qm.spectator = true;
        qm.open_menu("wm_quickmessage");
        let ring = qm.sectors();
        let enabled: Vec<&str> = ring
            .iter()
            .filter(|s| s.enabled)
            .map(|s| s.label.as_str())
            .collect();
        assert_eq!(enabled, ["Global"]);
        assert_eq!(qm.activate_path(&ring[0].path), None);
        assert_eq!(qm.open.as_deref(), Some("wm_quickmessage"));
    }

    #[test]
    fn wheel_hover_counts_clockwise_from_the_top() {
        let rim = WHEEL_POINTER_RANGE;
        assert_eq!(wheel_hover(Vec2::ZERO, 7), None);
        assert_eq!(
            wheel_hover(Vec2::new(0.0, -rim * 0.2), 7),
            None,
            "in the hub"
        );
        assert_eq!(wheel_hover(Vec2::new(0.0, -rim), 0), None);
        assert_eq!(wheel_hover(Vec2::new(f32::NAN, 1.0), 4), None);
        // Four sectors: up, right, down, left.
        assert_eq!(wheel_hover(Vec2::new(0.0, -rim), 4), Some(0));
        assert_eq!(wheel_hover(Vec2::new(rim, 0.0), 4), Some(1));
        assert_eq!(wheel_hover(Vec2::new(0.0, rim), 4), Some(2));
        assert_eq!(wheel_hover(Vec2::new(-rim, 0.0), 4), Some(3));
        // Sector 0 straddles straight up.
        assert_eq!(wheel_hover(Vec2::new(-rim * 0.1, -rim), 4), Some(0));
        assert_eq!(wheel_hover(Vec2::new(rim * 0.1, -rim), 4), Some(0));
        assert_eq!(wheel_hover(Vec2::new(rim, rim), 1), Some(0));
    }

    fn click(app: &mut App, button: MouseButton) {
        app.world_mut().resource_mut::<BindKeyInput>().keys.clear();
        let mut mouse = app.world_mut().resource_mut::<ButtonInput<MouseButton>>();
        mouse.clear();
        mouse.release(button);
        mouse.clear();
        mouse.press(button);
        app.update();
    }

    fn sent(app: &App) -> Vec<String> {
        app.world()
            .resource::<Messages<ConsoleCommandEvent>>()
            .iter_current_update_messages()
            .map(|ev| ev.0.clone())
            .collect()
    }

    #[test]
    fn two_clicks_send_a_message_without_turning_or_firing() {
        let mut app = qm_app();
        // The mouse steers the wheel pointer instead of the view: up is `S. Statements`.
        app.world_mut().resource_mut::<InputState>().pending_mouse = Vec2::new(0.0, -400.0);
        app.update();
        let world = app.world();
        assert_eq!(world.resource::<InputState>().pending_mouse, Vec2::ZERO);
        assert_eq!(
            world.resource::<QuickMessageMenu>().pointer,
            Vec2::new(0.0, -WHEEL_POINTER_RANGE)
        );

        click(&mut app, MouseButton::Left);
        let world = app.world();
        let qm = world.resource::<QuickMessageMenu>();
        assert_eq!(qm.open.as_deref(), Some("wm_quickstatements"));
        assert_eq!(qm.pointer, Vec2::ZERO, "each ring starts from the hub");
        assert!(
            !world
                .resource::<ButtonInput<MouseButton>>()
                .just_pressed(MouseButton::Left),
            "the click must not reach `+attack`"
        );

        // Second click: up again is `P. Path Cleared.`.
        app.world_mut().resource_mut::<InputState>().pending_mouse = Vec2::new(0.0, -90.0);
        app.update();
        click(&mut app, MouseButton::Left);
        assert_eq!(sent(&app), ["VoiceTeamChat PathCleared"]);
        assert!(app.world().resource::<QuickMessageMenu>().open.is_none());

        // With the wheel closed the mouse turns the view again.
        app.world_mut().resource_mut::<InputState>().pending_mouse = Vec2::new(5.0, 0.0);
        click(&mut app, MouseButton::Left);
        let world = app.world();
        assert_eq!(
            world.resource::<InputState>().pending_mouse,
            Vec2::new(5.0, 0.0)
        );
        assert!(
            world
                .resource::<ButtonInput<MouseButton>>()
                .just_pressed(MouseButton::Left)
        );
    }

    #[test]
    fn right_click_and_hub_click_step_back_then_close() {
        let mut app = qm_app();
        app.world_mut()
            .resource_mut::<QuickMessageMenu>()
            .activate(1)
            .unwrap();
        click(&mut app, MouseButton::Right);
        let world = app.world();
        assert_eq!(
            world.resource::<QuickMessageMenu>().open.as_deref(),
            Some("wm_quickmessage")
        );
        assert!(
            !world
                .resource::<ButtonInput<MouseButton>>()
                .just_pressed(MouseButton::Right)
        );
        // A left click on the hub (pointer not moved) cancels too.
        click(&mut app, MouseButton::Left);
        assert!(app.world().resource::<QuickMessageMenu>().open.is_none());
        assert!(sent(&app).is_empty());

        // Pad: `A` picks the sector the right stick points at, `B` backs out.
        let mut app = qm_app();
        app.world_mut().resource_mut::<QuickMessageMenu>().pointer =
            Vec2::new(0.0, -WHEEL_POINTER_RANGE);
        app.world_mut()
            .resource_mut::<PadKeyInput>()
            .0
            .press(PadKey::A);
        app.update();
        assert_eq!(
            app.world().resource::<QuickMessageMenu>().open.as_deref(),
            Some("wm_quickstatements")
        );
        let mut pad = app.world_mut().resource_mut::<PadKeyInput>();
        pad.0.clear();
        pad.0.press(PadKey::B);
        app.update();
        assert_eq!(
            app.world().resource::<QuickMessageMenu>().open.as_deref(),
            Some("wm_quickmessage")
        );
    }
}
