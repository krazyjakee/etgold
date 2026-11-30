//! W:ET quick-message (`V`) menus, data-driven from `ui/wm_quickmessage.menu`,
//! `wm_quickmessageAlt.menu` and the fireteam variants: letter (or Alt digit) hotkeys walk the
//! menus and `exec` lines such as `VoiceTeamChat PathCleared`, which send `vsay_team`.
//!
//! Replaces the `mp_QuickMessage` command (`CG_QuickMessage_f`), honouring `cg_quickMessageAlt`.

use std::collections::HashMap;

use bevy::input::InputSystems;
use bevy::prelude::*;
use bevy_egui::{EguiContexts, EguiPrimaryContextPass, egui};
use etgold_cvar::CmdArgs;

use crate::audio::AudioVfs;
use crate::cmd::{CmdContext, CommandRegistry, LocalCommandEvent};
use crate::input::{BindKeyInput, ConsoleCommandEvent, InputSets};
use crate::ui::ingame_menu::IngameMenuState;
use crate::ui::state::{CvarStore, HudViewModel};
use crate::ui::theme::{egui_colors, et_compact_titlebar, et_ingame_frame};
use crate::ui::virtual_screen::{HAnchor, VAnchor, VRect, VirtualScreen};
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
}

impl QuickMessageMenu {
    /// Adds parsed menus.
    pub fn extend(&mut self, menus: Vec<QmMenu>) {
        for m in menus {
            self.menus.insert(m.name.to_ascii_lowercase(), m);
        }
    }

    /// Opens `name` (falls back to `wm_quickmessage` when that menu is missing).
    pub fn open_menu(&mut self, name: &str) {
        let key = name.to_ascii_lowercase();
        self.open = if self.menus.contains_key(&key) {
            Some(key)
        } else if self.menus.contains_key("wm_quickmessage") {
            Some("wm_quickmessage".to_owned())
        } else {
            None
        };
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

    /// Handles a hotkey: returns the commands to execute, or `None` if no item matched.
    pub fn press(&mut self, key: &str) -> Option<Vec<String>> {
        let item = self
            .current()?
            .items
            .iter()
            .find(|i| i.key.eq_ignore_ascii_case(key) && self.item_enabled(i))?
            .clone();
        let mut execs = Vec::new();
        for action in item.actions {
            match action {
                QmAction::Exec(cmd) => execs.push(cmd),
                QmAction::Open(name) => self.open_menu(&name),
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
        if let Ok(text) = vfs.0.read_base_string(file) {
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

/// `execKey` handling. Runs in `PreUpdate` after [`InputSets::Translate`] and reads the
/// layout-aware [`BindKeyInput`] (`in_physicalKeys 0` letters follow the key labels), consuming
/// matched hotkeys there so `poll_input_system` never also fires their gameplay binds.
fn quick_message_input(
    mut bind_keys: ResMut<BindKeyInput>,
    mut keys: ResMut<ButtonInput<KeyCode>>,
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
    let pressed: Vec<KeyCode> = bind_keys.keys.get_just_pressed().copied().collect();
    if let Some((code, execs)) = match_hotkey(&mut qm, pressed) {
        bind_keys.keys.clear_just_pressed(code);
        for cmd in execs {
            out.write(ConsoleCommandEvent(cmd));
        }
    }
}

/// Virtual-screen anchor rectangle for `ORIGIN_QUICKMESSAGE` (`640x480` virtual space).
pub const QUICK_MESSAGE_RECT: VRect = VRect::new(10.0, 120.0, 200.0, 150.0);

/// Computes the screen-space top-left offset of the quick-message panel using [`VirtualScreen`]
/// instead of raw hardcoded screen pixels.
#[must_use]
pub fn quick_message_offset(vs: &VirtualScreen) -> egui::Vec2 {
    let r = vs.to_screen(QUICK_MESSAGE_RECT, HAnchor::Left, VAnchor::Top);
    egui::vec2(r.x, r.y)
}

/// Draws the open menu (`ORIGIN_QUICKMESSAGE`, top-left, ET:Legacy sharp-bordered chrome).
fn render_quick_message_menu(
    mut contexts: EguiContexts,
    qm: Res<QuickMessageMenu>,
    cvars: Option<Res<CvarStore>>,
    hud: Option<Res<HudViewModel>>,
) {
    let Some(menu) = qm.current() else { return };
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
    let vs = VirtualScreen::new(content.width(), content.height(), hud_scale);
    let offset = quick_message_offset(&vs);
    let font_px = vs.px(8.0).clamp(11.0, 20.0);

    egui::Window::new("MESSAGE")
        .id(egui::Id::new("etgold_quick_message"))
        .title_bar(false)
        .frame(et_ingame_frame())
        .fixed_pos(content.min + offset)
        .collapsible(false)
        .resizable(false)
        .interactable(false)
        .show(ctx, |ui| {
            et_compact_titlebar(ui, "MESSAGE", |_| {});
            ui.add_space(4.0);
            for item in &menu.items {
                let color = if qm.item_enabled(item) {
                    egui_colors::TEXT_PARCHMENT
                } else {
                    egui_colors::TEXT_MUTED
                };
                ui.label(
                    egui::RichText::new(&item.text)
                        .monospace()
                        .size(font_px)
                        .color(color),
                );
            }
        });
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
            .init_resource::<QuickMessageMenu>()
            .add_message::<ConsoleCommandEvent>()
            .add_systems(Update, quick_message_input);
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

    #[test]
    fn quick_message_offset_scales_with_virtual_screen() {
        let vs_base = VirtualScreen::new(640.0, 480.0, 1.0);
        let vs_hd = VirtualScreen::new(1920.0, 1080.0, 1.0);
        let off_base = quick_message_offset(&vs_base);
        let off_hd = quick_message_offset(&vs_hd);
        assert_eq!(off_base, egui::vec2(10.0, 120.0));
        assert!((off_hd.x - 10.0 * 2.25).abs() < 1e-2);
        assert!((off_hd.y - 120.0 * 2.25).abs() < 1e-2);
    }
}
