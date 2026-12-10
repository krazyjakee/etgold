//! `mp_fireteammsg` / `mp_fireteamadmin` keyboard menus (`cg_fireteams.c` `ftMenuMode`) built
//! as quick-message menus.

use std::collections::{BTreeMap, BTreeSet};

use bevy::prelude::*;
use bevy_egui::egui;
use etgold_cgame::{CGameState, FireteamInfo, Team as CgTeam};
use etgold_cvar::strip_colors;

use crate::i18n::{tr, tr_fmt, tr_n, tr_noop};
use crate::ui::quickmessage::{QmAction, QmItem, QmMenu};
use crate::ui::theme::{
    egui_colors, et_button, et_primary_button, et_subwindow, quake_colored_layout_job,
};

use super::overlay::cg_class_slot;
use super::{fireteam_of, selected_buddy_string, sorted_members};

/// `vsay_buddy` messages: `(class submenu index or -1, label, vsay id)`.
pub const FIRETEAM_MESSAGES: &[(i32, &str, &str)] = &[
    (-1, tr_noop("Attack"), "FTAttack"),
    (-1, tr_noop("Fall Back"), "FTFallBack"),
    (0, tr_noop("Cover Me"), "FTCoverMe"),
    (0, tr_noop("Covering Fire"), "FTCoveringFire"),
    (0, tr_noop("Mortar"), "FTMortar"),
    (1, tr_noop("Heal Squad"), "FTHealSquad"),
    (1, tr_noop("Heal Me"), "FTHealMe"),
    (1, tr_noop("Revive Team Mate"), "FTReviveTeamMate"),
    (1, tr_noop("Revive Me"), "FTReviveMe"),
    (2, tr_noop("Destroy Objective"), "FTDestroyObjective"),
    (2, tr_noop("Repair Objective"), "FTRepairObjective"),
    (2, tr_noop("Construct Objective"), "FTConstructObjective"),
    (2, tr_noop("Disarm Dynamite"), "FTDisarmDynamite"),
    (2, tr_noop("Deploy Landmines"), "FTDeployLandmines"),
    (2, tr_noop("Disarm Landmines"), "FTDisarmLandmines"),
    (3, tr_noop("Call Air-Strike"), "FTCallAirStrike"),
    (3, tr_noop("Call Artillery"), "FTCallArtillery"),
    (3, tr_noop("Resupply Squad"), "FTResupplySquad"),
    (3, tr_noop("Resupply Me"), "FTResupplyMe"),
    (4, tr_noop("Explore Area"), "FTExploreArea"),
    (4, tr_noop("Destroy Objective"), "FTSatchelObjective"),
    (4, tr_noop("Infiltrate"), "FTInfiltrate"),
    (4, tr_noop("Go Undercover"), "FTGoUndercover"),
    (4, tr_noop("Provide Sniper Cover"), "FTProvideSniperCover"),
];

/// Generated keyboard fireteam message menu (`mp_fireteammsg`, `cg_fireteams.c` `ftMenuMode 0`).
pub const FT_MSG_MENU: &str = "etgold_ftmsg";
/// Generated keyboard fireteam admin menu (`mp_fireteamadmin`, `ftMenuMode 1`).
pub const FT_ADMIN_MENU: &str = "etgold_ftadmin";
/// Player-list page size of the admin sub-menus (`ftMenuMode 3` / `4`, 8 per page).
pub const FT_ADMIN_LIST_MAX: usize = 8;

/// `ftMenuRootStrings` / `ftMenuRootStringsAlphachars` / `ftMenuRootStringsMsg`.
const FT_ROOT: [(&str, char, &str); 8] = [
    (tr_noop("Soldier"), 'S', ""),
    (tr_noop("Medic"), 'M', ""),
    (tr_noop("Engineer"), 'E', ""),
    (tr_noop("Field Ops"), 'F', ""),
    (tr_noop("Covert Ops"), 'C', ""),
    (tr_noop("General"), 'G', ""),
    (tr_noop("Attack"), 'A', "FTAttack"),
    (tr_noop("Fall Back"), 'B', "FTFallBack"),
];

/// `ftMenuStrings` / `ftMenuStringsAlphachars` / `ftMenuStringsMsg` per class.
const FT_CLASS_MENUS: [&[(&str, char, &str)]; 5] = [
    &[
        (tr_noop("Cover Me"), 'C', "FTCoverMe"),
        (tr_noop("Covering Fire"), 'F', "FTCoveringFire"),
        (tr_noop("Mortar"), 'M', "FTMortar"),
    ],
    &[
        (tr_noop("Heal Squad"), 'H', "FTHealSquad"),
        (tr_noop("Heal Me"), 'M', "FTHealMe"),
        (tr_noop("Revive Team Mate"), 'R', "FTReviveTeamMate"),
        (tr_noop("Revive Me"), 'E', "FTReviveMe"),
    ],
    &[
        (tr_noop("Destroy Objective"), 'D', "FTDestroyObjective"),
        (tr_noop("Repair Objective"), 'R', "FTRepairObjective"),
        (tr_noop("Construct Objective"), 'C', "FTConstructObjective"),
        (tr_noop("Disarm Dynamite"), 'A', "FTDisarmDynamite"),
        (tr_noop("Deploy Landmines"), 'L', "FTDeployLandmines"),
        (tr_noop("Disarm Landmines"), 'M', "FTDisarmLandmines"),
    ],
    &[
        (tr_noop("Call Air-Strike"), 'A', "FTCallAirStrike"),
        (tr_noop("Call Artillery"), 'T', "FTCallArtillery"),
        (tr_noop("Resupply Squad"), 'R', "FTResupplySquad"),
        (tr_noop("Resupply Me"), 'S', "FTResupplyMe"),
    ],
    &[
        (tr_noop("Explore Area"), 'E', "FTExploreArea"),
        (tr_noop("Destroy Objective"), 'D', "FTSatchelObjective"),
        (tr_noop("Infiltrate"), 'I', "FTInfiltrate"),
        (tr_noop("Go Undercover"), 'U', "FTGoUndercover"),
        (tr_noop("Provide Sniper Cover"), 'S', "FTProvideSniperCover"),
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
                                &tr(label),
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
        root.push(ft_item(alt, pos, *alpha, &tr(label), actions));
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
                    &tr("Apply"),
                    vec![QmAction::Open(sub("apply"))],
                ));
            }
            items.push(ft_item(
                alt,
                1,
                'C',
                &tr("Create"),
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
                    &tr("Propose"),
                    vec![QmAction::Open(sub("propose"))],
                ));
            }
            items.push(ft_item(
                alt,
                1,
                'L',
                &tr("Leave"),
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
                &tr("Disband"),
                exec_and_close("fireteam disband".to_owned()),
            ));
            items.push(ft_item(
                alt,
                1,
                'L',
                &tr("Leave"),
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
                    &tr("Invite"),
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
                    &tr("Kick"),
                    vec![QmAction::Open(sub("kick"))],
                ));
                items.push(ft_item(
                    alt,
                    4,
                    'W',
                    &tr("Warn"),
                    vec![QmAction::Open(sub("warn"))],
                ));
            }
            items.push(ft_item(
                alt,
                5,
                'P',
                &tr("Change privacy"),
                exec_and_close("fireteam privacy".to_owned()),
            ));
            if !same.is_empty() {
                menus.push(ft_player_list(state, sub("admin"), "admin", &same, alt));
                items.push(ft_item(
                    alt,
                    6,
                    'A',
                    &tr("Change admin"),
                    vec![QmAction::Open(sub("admin"))],
                ));
            }
            if state.territory.is_active() {
                items.push(ft_item(
                    alt,
                    7,
                    'R',
                    &tr("Deploy rally point"),
                    exec_and_close("rally".to_owned()),
                ));
            }
        }
    }
    items.push(ft_item(
        alt,
        9,
        'Z',
        &tr("Fireteam window"),
        exec_and_close("mp_fireteamwindow".to_owned()),
    ));
    menus.push(QmMenu {
        name: FT_ADMIN_MENU.to_owned(),
        items,
    });
    Some(menus)
}

/// Builds the `fireteam …` / `vsay_buddy …` command lines offered by the menu.
pub(super) fn fireteam_menu(
    ui: &mut egui::Ui,
    state: &CGameState,
    fireteams: &BTreeMap<u8, FireteamInfo>,
    selected: &BTreeSet<i32>,
    sends: &mut Vec<String>,
) {
    let local = state.local_client_num;
    let Some(me) = state.players.get(&local) else {
        ui.label(tr("Not connected."));
        return;
    };
    let team = me.team;
    if !matches!(team, CgTeam::Axis | CgTeam::Allies) {
        ui.label(
            egui::RichText::new(tr("Join a team to use fireteams."))
                .color(egui_colors::TEXT_MUTED),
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
            if et_primary_button(ui, &tr("CREATE FIRETEAM"), egui::vec2(160.0, 24.0)).clicked() {
                sends.push("fireteam create".to_owned());
            }
            ui.add_space(6.0);
            et_subwindow(ui, &tr("APPLY TO JOIN"), |ui| {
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
                        let members_text = tr_n("%s member", "%s members", ft.members.len());
                        let label = if ft.private {
                            tr_fmt(
                                "%s (%s, private)",
                                &[ft.name.as_str(), members_text.as_str()],
                            )
                        } else {
                            format!("{} ({members_text})", ft.name)
                        };
                        ui.label(label);
                        button(
                            ui,
                            &tr("APPLY"),
                            format!("fireteam apply {}", ft.name),
                            sends,
                        );
                    });
                }
                if !any {
                    ui.label(
                        egui::RichText::new(tr("No fireteams on your team."))
                            .color(egui_colors::TEXT_MUTED),
                    );
                }
            });
        }
        Some(ft) => {
            let leader = ft.leader_client_num == local;
            et_subwindow(
                ui,
                &tr_fmt("FIRETEAM %s", &[ft.name.to_ascii_uppercase().as_str()]),
                |ui| {
                    ui.horizontal(|ui| {
                        button(ui, &tr("LEAVE"), "fireteam leave".to_owned(), sends);
                        if leader {
                            button(ui, &tr("DISBAND"), "fireteam disband".to_owned(), sends);
                            let privacy_label = if ft.private {
                                tr("MAKE PUBLIC")
                            } else {
                                tr("MAKE PRIVATE")
                            };
                            button(ui, &privacy_label, "fireteam privacy".to_owned(), sends);
                            if state.territory.is_active() {
                                button(ui, &tr("DEPLOY RALLY"), "rally".to_owned(), sends);
                            }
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
                let outside_title = if leader { tr("INVITE") } else { tr("PROPOSE") };
                et_subwindow(ui, &outside_title, |ui| {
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
                                &outside_title,
                                format!("fireteam {verb} {}", cid + 1),
                                sends,
                            );
                        });
                    }
                });
            }
            if leader {
                ui.add_space(4.0);
                et_subwindow(ui, &tr("MEMBERS"), |ui| {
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
                            button(ui, &tr("KICK"), format!("fireteam kick {}", cid + 1), sends);
                            button(ui, &tr("WARN"), format!("fireteam warn {}", cid + 1), sends);
                            button(
                                ui,
                                &tr("MAKE LEADER"),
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
            et_subwindow(ui, &tr("MESSAGES"), |ui| {
                for (group, title) in [
                    (-1, tr_noop("General")),
                    (0, tr_noop("Soldier")),
                    (1, tr_noop("Medic")),
                    (2, tr_noop("Engineer")),
                    (3, tr_noop("Field Ops")),
                    (4, tr_noop("Covert Ops")),
                ] {
                    ui.collapsing(tr(title), |ui| {
                        for (g, label, id) in
                            FIRETEAM_MESSAGES.iter().filter(|(g, _, _)| *g == group)
                        {
                            button(
                                ui,
                                &tr(label),
                                format!("vsay_buddy {g} {targets} {id}"),
                                sends,
                            );
                        }
                    });
                }
            });
        }
    }
}
