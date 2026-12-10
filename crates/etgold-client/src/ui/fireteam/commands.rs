//! Fireteam prompts / notices (`invitation`, `proposition`, `application`, `aft*`), the
//! fireteam console commands and `selectbuddy`.

use std::collections::BTreeSet;

use bevy::prelude::*;
use etgold_cgame::{CGameState, Team as CgTeam};
use etgold_cvar::{CmdArgs, CvarFlags};

use crate::bridge::ClientGameSession;
use crate::cmd::{CommandRegistry, ForwardToServerCommand, LocalCommandEvent};
use crate::i18n::{tr, tr_fmt};
use crate::ui::command_map::register_local_command;
use crate::ui::console::ConsolePrintEvent;
use crate::ui::quickmessage::{QuickMessageMenu, quick_message_menu_name};
use crate::ui::state::{CvarStore, UiScreen};
use crate::ui::stats::UiServerCommand;

use super::menus::{FT_ADMIN_MENU, FT_MSG_MENU, fireteam_admin_menus, fireteam_message_menus};
use super::{
    FireteamTable, PM_INTERMISSION, apply_selectbuddy, fireteam_of, sorted_members,
    vsay_buddy_command,
};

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
    Some(match (what, code) {
        ("invitation", -1) => tr("Your invitation has been submitted"),
        ("invitation", -2) => tr("Your invitation was rejected"),
        ("invitation", -3) => tr("Your invitation was accepted"),
        ("invitation", -4) => tr("Your invitation reply has been sent"),
        ("application", -1) => tr("Your application has been submitted"),
        ("application", -2) => tr("Your application failed"),
        ("application", -3) => tr("Your application has been approved"),
        ("application", -4) => tr("Your application reply has been sent"),
        ("proposition", -1) => tr("Your proposition has been submitted"),
        ("proposition", -2) => tr("Your proposition was rejected"),
        ("proposition", -3) => tr("Your proposition was accepted"),
        ("proposition", -4) => tr("Your proposition reply has been sent"),
        _ => return None,
    })
}

/// Parses `invitation` / `proposition` / `application` / `aft` / `aftc` / `aftj`.
#[must_use]
pub fn parse_fireteam_notice(args: &CmdArgs) -> Option<FireteamNotice> {
    let n = |i: usize| etgold_cvar::atoi(args.argv(i));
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
            -2 => FireteamNotice::Status(tr("Response Sent"), 10.0),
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
        FireteamPromptKind::Invitation(c) => tr_fmt(
            "Accept ^7%s^7's invitation to join their fireteam?",
            &[name(c).as_str()],
        ),
        FireteamPromptKind::Application(c) => tr_fmt(
            "Accept ^7%s^7's application to join your fireteam?",
            &[name(c).as_str()],
        ),
        FireteamPromptKind::Proposition(proposed, by) => tr_fmt(
            "Accept ^7%s^7's proposition to invite ^7%s^7 to join your fireteam?",
            &[name(by).as_str(), name(proposed).as_str()],
        ),
        FireteamPromptKind::AutoPrivate => tr("Make Fireteam private?"),
        FireteamPromptKind::AutoCreate => tr("Create a Fireteam?"),
        FireteamPromptKind::AutoJoin => tr("Join a Fireteam?"),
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
                let pos = etgold_cvar::atoi(ev.0.argv(1));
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
                    } else {
                        // Outside a fireteam, fall back to the standard quick-chat wheel so
                        // Global / Talk / team voice commands work without joining a fireteam.
                        qm.open_menu(quick_message_menu_name(alt));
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
