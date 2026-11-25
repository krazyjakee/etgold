//! Native `bevy_ui` In-Game HUD (Issue #31).
//!
//! Scales cleanly across 1080p, 4K, and ultrawide monitors using percentage viewport anchors and
//! `UiScale`. Displays health, stamina, ammo/clip/overheat, class charge bar, XP/rank pips,
//! reinforcement/round timers, customizable dynamic crosshair + hitmarker, tactical compass strip,
//! Quake-colored kill feed, center-print announcements, chat log + input box, `vsay` menu (`V`),
//! and callvote bar (`F1`/`F2`).

use bevy::input::ButtonState;
use bevy::input::keyboard::{Key, KeyboardInput};
use bevy::prelude::*;
use etgold_cvar::{EtColor, parse_color_spans};

use crate::ui::state::{
    ChatChannel, ChatEntry, ChatSubmitEvent, HudViewModel, Team, UiOverlays, UiScreen,
    VoteActionEvent, VsayEvent,
};
use crate::ui::theme;

/// Single quick-chat `vsay` leaf entry: `(hotkey_digit, canonical_code, display_text)`.
pub type VsayItem = (u8, &'static str, &'static str);
/// Quick-chat `vsay` category menu: `(hotkey_digit, category_label, items)`.
pub type VsayCategory = (u8, &'static str, &'static [VsayItem]);

/// Classic W:ET `vsay` quick-chat categories (`V` menu).
pub const VSAY_CATEGORIES: &[VsayCategory] = &[
    (
        1,
        "Statements",
        &[
            (1, "PathCleared", "Path cleared."),
            (2, "EnemyWeak", "The enemy is weakened!"),
            (3, "AllClear", "All clear."),
            (4, "Incoming", "Incoming!"),
            (5, "FireInTheHole", "Fire in the hole!"),
            (6, "OnDefense", "I'm on defense."),
            (7, "OnOffense", "I'm on offense."),
        ],
    ),
    (
        2,
        "Requests",
        &[
            (1, "Medic", "I need a Medic!"),
            (2, "NeedAmmo", "I need ammo!"),
            (3, "NeedBackup", "I need backup!"),
            (4, "NeedEngineer", "We need an Engineer!"),
            (5, "CoverMe", "Cover me!"),
            (6, "HoldFire", "Hold your fire!"),
            (7, "WhereTo", "Where to?"),
        ],
    ),
    (
        3,
        "Commands",
        &[
            (1, "FollowMe", "Follow me!"),
            (2, "LetsGo", "Let's go!"),
            (3, "Move", "Move!"),
            (4, "ClearPath", "Clear the path!"),
            (5, "DefendObjective", "Defend our objective!"),
            (6, "DisarmDynamite", "Disarm the dynamite!"),
            (7, "ClearMines", "Clear the mines!"),
        ],
    ),
    (
        4,
        "Talk",
        &[
            (1, "Affirmative", "Yes!"),
            (2, "Negative", "No!"),
            (3, "Thanks", "Thanks a lot!"),
            (4, "Welcome", "You're welcome."),
            (5, "Sorry", "Sorry!"),
            (6, "Oops", "Oops!"),
        ],
    ),
    (
        5,
        "Global",
        &[
            (1, "Affirmative", "Affirmative!"),
            (2, "Negative", "Negative!"),
            (3, "Cheer", "Yeah!"),
            (4, "GreatShot", "Great shot!"),
            (5, "GoodGame", "Good game!"),
            (6, "Hi", "Hi!"),
        ],
    ),
    (
        6,
        "Objectives",
        &[
            (1, "CommandAcknowledged", "Command acknowledged."),
            (2, "CommandCompleted", "Objective completed!"),
            (3, "DestroyPrimary", "Destroy primary objective!"),
            (4, "DestroySecondary", "Destroy secondary objective!"),
            (5, "DestroyConstruction", "Destroy construction!"),
            (6, "RepairVehicle", "Repair the vehicle!"),
        ],
    ),
];

/// Root marker for the native `bevy_ui` HUD hierarchy.
#[derive(Component)]
pub struct HudRoot;

#[derive(Component, Clone, Copy, PartialEq, Eq)]
pub enum HudTextRole {
    Compass,
    Timer,
    Objective,
    Health,
    ClassBadge,
    Xp,
    Weapon,
    Ammo,
    CenterPrint,
    Vote,
    ChatInput,
    Vsay,
}

#[derive(Component, Clone, Copy, PartialEq, Eq)]
pub enum HudBarRole {
    Health,
    Stamina,
    Overheat,
    Charge,
}

#[derive(Component, Clone, Copy, PartialEq, Eq)]
pub enum HudPanelRole {
    Vote,
    CenterPrint,
    ChatInput,
    Vsay,
}

#[derive(Component, Clone, Copy, PartialEq, Eq)]
pub struct HudRankPip(u8);

#[derive(Component)]
pub struct HudCrosshairRoot;

#[derive(Component, Clone, Copy, PartialEq, Eq)]
pub struct HudCrosshairArm(pub CrosshairArm);

#[derive(Component)]
pub struct HudCrosshairDot;

#[derive(Component)]
pub struct HudHitmarker;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum CrosshairArm {
    Top,
    Bottom,
    Left,
    Right,
}

#[derive(Component)]
pub struct HudKillFeedContainer;

#[derive(Component)]
pub struct HudChatLogContainer;

/// Spawns the complete native `bevy_ui` HUD tree at startup (initially hidden until `InGame`).
pub fn spawn_hud_system(mut commands: Commands) {
    commands
        .spawn((
            HudRoot,
            Node {
                position_type: PositionType::Absolute,
                width: Val::Percent(100.0),
                height: Val::Percent(100.0),
                ..default()
            },
            Visibility::Hidden,
            GlobalZIndex(10),
        ))
        .with_children(|root| {
            spawn_top_center_cluster(root);
            spawn_kill_feed_panel(root);
            spawn_crosshair_and_center_print(root);
            spawn_bottom_left_vitals(root);
            spawn_bottom_right_weapon(root);
            spawn_chat_and_vsay_cluster(root);
        });
}

fn panel_node(padding_x: f32, padding_y: f32) -> Node {
    Node {
        padding: UiRect::axes(Val::Px(padding_x), Val::Px(padding_y)),
        border: UiRect::all(Val::Px(1.5)),
        border_radius: BorderRadius::px(2.0, 2.0, 2.0, 2.0),
        ..default()
    }
}

fn spawn_top_center_cluster(root: &mut ChildSpawnerCommands<'_>) {
    root.spawn(Node {
        position_type: PositionType::Absolute,
        top: Val::Px(12.0),
        left: Val::Percent(50.0),
        margin: UiRect::left(Val::Px(-220.0)),
        width: Val::Px(440.0),
        flex_direction: FlexDirection::Column,
        align_items: AlignItems::Center,
        row_gap: Val::Px(6.0),
        ..default()
    })
    .with_children(|col| {
        // Tactical compass + round / reinforce timers bar
        col.spawn((
            Node {
                width: Val::Percent(100.0),
                flex_direction: FlexDirection::Column,
                align_items: AlignItems::Center,
                row_gap: Val::Px(3.0),
                ..panel_node(12.0, 6.0)
            },
            BackgroundColor(theme::BG_PANEL_TRANSLUCENT),
            BorderColor::all(theme::BORDER_GUNMETAL),
        ))
        .with_children(|box_ui| {
            box_ui.spawn((
                HudTextRole::Compass,
                Text::new("NW  ···  [ N ]  ···  NE   000°"),
                TextFont::from_font_size(FontSize::Px(13.0)),
                TextColor(theme::ACCENT_GOLD),
            ));
            box_ui.spawn((
                HudTextRole::Timer,
                Text::new("REINFORCE: 00:15   |   ROUND: 00:00 / 30:00"),
                TextFont::from_font_size(FontSize::Px(12.0)),
                TextColor(theme::TEXT_PARCHMENT),
            ));
            box_ui.spawn((
                HudTextRole::Objective,
                Text::new("Escort the Tank"),
                TextFont::from_font_size(FontSize::Px(11.0)),
                TextColor(theme::TEXT_MUTED),
            ));
        });

        // Callvote banner (`F1` Yes / `F2` No)
        col.spawn((
            HudPanelRole::Vote,
            Node {
                width: Val::Percent(100.0),
                justify_content: JustifyContent::Center,
                ..panel_node(10.0, 5.0)
            },
            BackgroundColor(Color::srgba_u8(0x28, 0x16, 0x14, 230)),
            BorderColor::all(theme::ACCENT_GOLD),
            Visibility::Hidden,
        ))
        .with_children(|vote| {
            vote.spawn((
                HudTextRole::Vote,
                Text::new("VOTE: [F1] YES (0)  /  [F2] NO (0)"),
                TextFont::from_font_size(FontSize::Px(12.5)),
                TextColor(theme::TEXT_PARCHMENT),
            ));
        });
    });
}

fn spawn_kill_feed_panel(root: &mut ChildSpawnerCommands<'_>) {
    root.spawn((
        HudKillFeedContainer,
        Node {
            position_type: PositionType::Absolute,
            top: Val::Px(14.0),
            right: Val::Px(16.0),
            width: Val::Px(360.0),
            flex_direction: FlexDirection::Column,
            align_items: AlignItems::FlexEnd,
            row_gap: Val::Px(3.0),
            ..default()
        },
    ));
}

fn spawn_crosshair_and_center_print(root: &mut ChildSpawnerCommands<'_>) {
    // Centered crosshair container
    root.spawn((
        HudCrosshairRoot,
        Node {
            position_type: PositionType::Absolute,
            left: Val::Percent(50.0),
            top: Val::Percent(50.0),
            width: Val::Px(0.0),
            height: Val::Px(0.0),
            ..default()
        },
    ))
    .with_children(|ch| {
        for arm in [
            CrosshairArm::Top,
            CrosshairArm::Bottom,
            CrosshairArm::Left,
            CrosshairArm::Right,
        ] {
            ch.spawn((
                HudCrosshairArm(arm),
                Node {
                    position_type: PositionType::Absolute,
                    width: Val::Px(2.0),
                    height: Val::Px(10.0),
                    ..default()
                },
                BackgroundColor(theme::ACCENT_GOLD),
            ));
        }

        ch.spawn((
            HudCrosshairDot,
            Node {
                position_type: PositionType::Absolute,
                left: Val::Px(-1.5),
                top: Val::Px(-1.5),
                width: Val::Px(3.0),
                height: Val::Px(3.0),
                ..default()
            },
            BackgroundColor(theme::ACCENT_GOLD),
        ));

        ch.spawn((
            HudHitmarker,
            Node {
                position_type: PositionType::Absolute,
                left: Val::Px(-11.0),
                top: Val::Px(-11.0),
                width: Val::Px(22.0),
                height: Val::Px(22.0),
                border: UiRect::all(Val::Px(2.0)),
                ..default()
            },
            BorderColor::all(theme::ACCENT_CRIMSON),
            Visibility::Hidden,
        ));
    });

    // Center-print tactical announcement banner
    root.spawn((
        HudPanelRole::CenterPrint,
        Node {
            position_type: PositionType::Absolute,
            top: Val::Percent(24.0),
            left: Val::Percent(50.0),
            margin: UiRect::left(Val::Px(-260.0)),
            width: Val::Px(520.0),
            justify_content: JustifyContent::Center,
            ..panel_node(14.0, 8.0)
        },
        BackgroundColor(Color::srgba_u8(0x13, 0x17, 0x12, 215)),
        BorderColor::all(theme::ACCENT_GOLD),
        Visibility::Hidden,
    ))
    .with_children(|cp| {
        cp.spawn((
            HudTextRole::CenterPrint,
            Text::new(""),
            TextFont::from_font_size(FontSize::Px(16.0)),
            TextColor(theme::ACCENT_GOLD),
        ));
    });
}

fn spawn_bottom_left_vitals(root: &mut ChildSpawnerCommands<'_>) {
    root.spawn((
        Node {
            position_type: PositionType::Absolute,
            left: Val::Px(18.0),
            bottom: Val::Px(18.0),
            width: Val::Px(280.0),
            flex_direction: FlexDirection::Column,
            row_gap: Val::Px(6.0),
            ..panel_node(12.0, 10.0)
        },
        BackgroundColor(theme::BG_PANEL_TRANSLUCENT),
        BorderColor::all(theme::BORDER_GUNMETAL),
    ))
    .with_children(|panel| {
        // Class / Team header + XP
        panel
            .spawn(Node {
                width: Val::Percent(100.0),
                justify_content: JustifyContent::SpaceBetween,
                align_items: AlignItems::Center,
                ..default()
            })
            .with_children(|row| {
                row.spawn((
                    HudTextRole::ClassBadge,
                    Text::new("ALLIES • MED"),
                    TextFont::from_font_size(FontSize::Px(12.5)),
                    TextColor(theme::ACCENT_ALLIES),
                ));
                row.spawn((
                    HudTextRole::Xp,
                    Text::new("XP 0 • Private"),
                    TextFont::from_font_size(FontSize::Px(11.5)),
                    TextColor(theme::ACCENT_GOLD),
                ));
            });

        // Rank pips row (5 military chevrons/pips)
        panel
            .spawn(Node {
                flex_direction: FlexDirection::Row,
                column_gap: Val::Px(4.0),
                ..default()
            })
            .with_children(|pips| {
                for idx in 0..5 {
                    pips.spawn((
                        HudRankPip(idx),
                        Node {
                            width: Val::Px(14.0),
                            height: Val::Px(5.0),
                            border: UiRect::all(Val::Px(1.0)),
                            ..default()
                        },
                        BackgroundColor(theme::BG_DARK),
                        BorderColor::all(theme::BORDER_GUNMETAL),
                    ));
                }
            });

        // Health row + bar
        panel.spawn((
            HudTextRole::Health,
            Text::new("HP 100 / 100"),
            TextFont::from_font_size(FontSize::Px(20.0)),
            TextColor(theme::TEXT_PARCHMENT),
        ));
        spawn_meter_bar(panel, HudBarRole::Health, theme::ACCENT_COMPATIBLE, 10.0);

        // Stamina label + bar
        panel.spawn((
            Text::new("STAMINA"),
            TextFont::from_font_size(FontSize::Px(10.0)),
            TextColor(theme::TEXT_MUTED),
        ));
        spawn_meter_bar(panel, HudBarRole::Stamina, theme::ACCENT_GOLD, 6.0);
    });
}

fn spawn_bottom_right_weapon(root: &mut ChildSpawnerCommands<'_>) {
    root.spawn((
        Node {
            position_type: PositionType::Absolute,
            right: Val::Px(18.0),
            bottom: Val::Px(18.0),
            width: Val::Px(260.0),
            flex_direction: FlexDirection::Column,
            align_items: AlignItems::FlexEnd,
            row_gap: Val::Px(6.0),
            ..panel_node(12.0, 10.0)
        },
        BackgroundColor(theme::BG_PANEL_TRANSLUCENT),
        BorderColor::all(theme::BORDER_GUNMETAL),
    ))
    .with_children(|panel| {
        panel.spawn((
            HudTextRole::Weapon,
            Text::new("THOMPSON"),
            TextFont::from_font_size(FontSize::Px(13.0)),
            TextColor(theme::ACCENT_GOLD),
        ));
        panel.spawn((
            HudTextRole::Ammo,
            Text::new("30 / 90"),
            TextFont::from_font_size(FontSize::Px(24.0)),
            TextColor(theme::TEXT_PARCHMENT),
        ));

        panel.spawn((
            Text::new("WEAPON HEAT"),
            TextFont::from_font_size(FontSize::Px(10.0)),
            TextColor(theme::TEXT_MUTED),
        ));
        spawn_meter_bar(panel, HudBarRole::Overheat, theme::ACCENT_CRIMSON, 6.0);

        panel.spawn((
            Text::new("CLASS CHARGE"),
            TextFont::from_font_size(FontSize::Px(10.0)),
            TextColor(theme::TEXT_MUTED),
        ));
        spawn_meter_bar(panel, HudBarRole::Charge, theme::ACCENT_ALLIES, 8.0);
    });
}

fn spawn_chat_and_vsay_cluster(root: &mut ChildSpawnerCommands<'_>) {
    // Chat log + input bar (above bottom-left vitals)
    root.spawn(Node {
        position_type: PositionType::Absolute,
        left: Val::Px(18.0),
        bottom: Val::Px(176.0),
        width: Val::Px(420.0),
        flex_direction: FlexDirection::Column,
        row_gap: Val::Px(6.0),
        ..default()
    })
    .with_children(|col| {
        col.spawn((
            HudChatLogContainer,
            Node {
                width: Val::Percent(100.0),
                flex_direction: FlexDirection::Column,
                row_gap: Val::Px(2.0),
                ..default()
            },
        ));

        col.spawn((
            HudPanelRole::ChatInput,
            Node {
                width: Val::Percent(100.0),
                ..panel_node(8.0, 5.0)
            },
            BackgroundColor(Color::srgba_u8(0x13, 0x17, 0x12, 235)),
            BorderColor::all(theme::ACCENT_GOLD),
            Visibility::Hidden,
        ))
        .with_children(|input| {
            input.spawn((
                HudTextRole::ChatInput,
                Text::new("[ALL] _"),
                TextFont::from_font_size(FontSize::Px(13.0)),
                TextColor(theme::TEXT_PARCHMENT),
            ));
        });
    });

    // `vsay` quick-chat popup (`V`) on mid-left
    root.spawn((
        HudPanelRole::Vsay,
        Node {
            position_type: PositionType::Absolute,
            left: Val::Px(18.0),
            top: Val::Percent(28.0),
            width: Val::Px(260.0),
            flex_direction: FlexDirection::Column,
            row_gap: Val::Px(4.0),
            ..panel_node(12.0, 10.0)
        },
        BackgroundColor(Color::srgba_u8(0x13, 0x17, 0x12, 232)),
        BorderColor::all(theme::ACCENT_GOLD),
        Visibility::Hidden,
    ))
    .with_children(|vsay| {
        vsay.spawn((
            HudTextRole::Vsay,
            Text::new("VOICE CHAT (V)"),
            TextFont::from_font_size(FontSize::Px(12.5)),
            TextColor(theme::TEXT_PARCHMENT),
        ));
    });
}

fn spawn_meter_bar(
    parent: &mut ChildSpawnerCommands<'_>,
    role: HudBarRole,
    fill_color: Color,
    height_px: f32,
) {
    parent
        .spawn((
            Node {
                width: Val::Percent(100.0),
                height: Val::Px(height_px),
                border: UiRect::all(Val::Px(1.0)),
                ..default()
            },
            BackgroundColor(theme::BG_DARK),
            BorderColor::all(theme::BORDER_GUNMETAL),
        ))
        .with_children(|track| {
            track.spawn((
                role,
                Node {
                    width: Val::Percent(100.0),
                    height: Val::Percent(100.0),
                    ..default()
                },
                BackgroundColor(fill_color),
            ));
        });
}

/// Shows the native HUD exclusively in `UiScreen::InGame` when Limbo isn't covering the viewport.
pub fn update_hud_visibility_system(
    screen: Res<State<UiScreen>>,
    overlays: Res<UiOverlays>,
    hud: Res<HudViewModel>,
    mut ui_scale: ResMut<UiScale>,
    mut root_q: Query<&mut Visibility, With<HudRoot>>,
) {
    let target_scale = hud.hud_scale.clamp(0.75, 1.5);
    if (ui_scale.0 - target_scale).abs() > 0.001 {
        ui_scale.0 = target_scale;
    }

    let visible = *screen.get() == UiScreen::InGame && !overlays.show_limbo;
    for mut vis in &mut root_q {
        *vis = if visible {
            Visibility::Visible
        } else {
            Visibility::Hidden
        };
    }
}

/// Decays transient HUD timers and updates HUD text labels, progress bars, rank pips, and panels.
pub fn update_hud_metrics_system(
    time: Res<Time>,
    overlays: Res<UiOverlays>,
    mut hud: ResMut<HudViewModel>,
    mut texts: Query<(&HudTextRole, &mut Text, &mut TextColor)>,
    mut bars: Query<(&HudBarRole, &mut Node, &mut BackgroundColor), Without<HudRankPip>>,
    mut pips: Query<(&HudRankPip, &mut BackgroundColor), Without<HudBarRole>>,
    mut panels: Query<(&HudPanelRole, &mut Visibility)>,
) {
    let dt = time.delta_secs();

    if hud.crosshair.hitmarker_alpha > 0.0 {
        hud.crosshair.hitmarker_alpha = (hud.crosshair.hitmarker_alpha - dt * 3.5).max(0.0);
    }
    if hud.center_print_ttl > 0.0 {
        hud.center_print_ttl = (hud.center_print_ttl - dt).max(0.0);
        if hud.center_print_ttl == 0.0 {
            hud.center_print = None;
        }
    }
    for entry in &mut hud.kill_feed {
        entry.ttl_secs -= dt;
    }
    hud.kill_feed.retain(|e| e.ttl_secs > 0.0);

    for entry in &mut hud.chat_log {
        entry.ttl_secs -= dt;
    }
    hud.chat_log.retain(|e| e.ttl_secs > 0.0);

    let team_color = match hud.team {
        Team::Axis => theme::ACCENT_CRIMSON,
        Team::Allies => theme::ACCENT_ALLIES,
        Team::Spectator => theme::TEXT_MUTED,
    };

    for (role, mut text, mut color) in &mut texts {
        match role {
            HudTextRole::Compass => {
                **text = format_compass_strip(hud.yaw_deg);
            }
            HudTextRole::Timer => {
                **text = format!(
                    "REINFORCE: {:02}:{:02}   |   ROUND: {:02}:{:02} / {:02}:{:02}",
                    hud.reinforce_secs / 60,
                    hud.reinforce_secs % 60,
                    hud.round_time_secs / 60,
                    hud.round_time_secs % 60,
                    hud.round_limit_secs / 60,
                    hud.round_limit_secs % 60,
                );
            }
            HudTextRole::Objective => {
                text.0.clone_from(&hud.objective_summary);
            }
            HudTextRole::Health => {
                **text = format!("HP {} / {}", hud.health.max(0), hud.max_health.max(1));
            }
            HudTextRole::ClassBadge => {
                **text = format!(
                    "{} • {}",
                    hud.team.label().to_ascii_uppercase(),
                    hud.player_class.short_code()
                );
                color.0 = team_color;
            }
            HudTextRole::Xp => {
                **text = format!("XP {} • {}", hud.xp, hud.rank_name);
            }
            HudTextRole::Weapon => {
                **text = hud.weapon_name.to_ascii_uppercase();
            }
            HudTextRole::Ammo => {
                **text = format!("{} / {}", hud.ammo_clip.max(0), hud.ammo_reserve.max(0));
            }
            HudTextRole::CenterPrint => {
                if let Some(msg) = &hud.center_print {
                    text.0.clone_from(msg);
                }
            }
            HudTextRole::Vote => {
                if let Some(vote) = &hud.active_vote {
                    let status = match vote.local_voted {
                        Some(true) => " (Voted YES)",
                        Some(false) => " (Voted NO)",
                        None => "",
                    };
                    **text = format!(
                        "VOTE ({:.0}s): {}  |  [F1] YES: {}   [F2] NO: {}{}",
                        vote.time_left_secs.max(0.0),
                        vote.description,
                        vote.yes_votes,
                        vote.no_votes,
                        status
                    );
                }
            }
            HudTextRole::ChatInput => {
                if overlays.show_chat_input {
                    **text = format!("[{}] {}_", overlays.chat_channel.label(), hud.chat_draft);
                }
            }
            HudTextRole::Vsay => {
                if overlays.show_vsay {
                    **text = format_vsay_menu(hud.vsay_category);
                }
            }
        }
    }

    let hp_frac = (hud.health as f32 / hud.max_health.max(1) as f32).clamp(0.0, 1.0);
    let hp_color = if hp_frac <= 0.25 {
        theme::ACCENT_CRIMSON
    } else if hp_frac <= 0.55 {
        theme::ACCENT_GOLD
    } else {
        theme::ACCENT_COMPATIBLE
    };

    for (role, mut node, mut bg) in &mut bars {
        match role {
            HudBarRole::Health => {
                node.width = Val::Percent(hp_frac * 100.0);
                bg.0 = hp_color;
            }
            HudBarRole::Stamina => {
                node.width = Val::Percent(hud.stamina.clamp(0.0, 1.0) * 100.0);
            }
            HudBarRole::Overheat => {
                node.width = Val::Percent(hud.weapon_heat.clamp(0.0, 1.0) * 100.0);
            }
            HudBarRole::Charge => {
                node.width = Val::Percent(hud.charge_fraction.clamp(0.0, 1.0) * 100.0);
            }
        }
    }

    let filled_pips = hud.rank.min(5);
    for (pip, mut bg) in &mut pips {
        bg.0 = if pip.0 < filled_pips {
            theme::ACCENT_GOLD
        } else {
            theme::BG_DARK
        };
    }

    for (panel, mut vis) in &mut panels {
        let show = match panel {
            HudPanelRole::Vote => hud.active_vote.is_some(),
            HudPanelRole::CenterPrint => hud.center_print.is_some(),
            HudPanelRole::ChatInput => overlays.show_chat_input,
            HudPanelRole::Vsay => overlays.show_vsay,
        };
        *vis = if show {
            Visibility::Visible
        } else {
            Visibility::Hidden
        };
    }
}

/// Updates the dynamic customizable crosshair arms, center dot, and hitmarker flash.
#[allow(clippy::type_complexity)]
pub fn update_hud_crosshair_system(
    hud: Res<HudViewModel>,
    mut arms: Query<
        (
            &HudCrosshairArm,
            &mut Node,
            &mut BackgroundColor,
            &mut Visibility,
        ),
        (Without<HudCrosshairDot>, Without<HudHitmarker>),
    >,
    mut dot: Query<
        (&mut BackgroundColor, &mut Visibility),
        (
            With<HudCrosshairDot>,
            Without<HudCrosshairArm>,
            Without<HudHitmarker>,
        ),
    >,
    mut hitmarker: Query<
        (&mut BorderColor, &mut Visibility),
        (
            With<HudHitmarker>,
            Without<HudCrosshairArm>,
            Without<HudCrosshairDot>,
        ),
    >,
) {
    let cfg = hud.crosshair;
    let spread = if cfg.dynamic_spread {
        hud.spread_px.clamp(0.0, 48.0)
    } else {
        0.0
    };
    let gap = cfg.gap + spread;
    let arm_len = cfg.size.clamp(2.0, 40.0);
    let thick = cfg.thickness.clamp(1.0, 8.0);
    let half_t = thick * 0.5;

    for (arm, mut node, mut bg, mut vis) in &mut arms {
        *vis = if cfg.visible {
            Visibility::Visible
        } else {
            Visibility::Hidden
        };
        bg.0 = cfg.color;
        match arm.0 {
            CrosshairArm::Top => {
                node.left = Val::Px(-half_t);
                node.top = Val::Px(-(gap + arm_len));
                node.width = Val::Px(thick);
                node.height = Val::Px(arm_len);
            }
            CrosshairArm::Bottom => {
                node.left = Val::Px(-half_t);
                node.top = Val::Px(gap);
                node.width = Val::Px(thick);
                node.height = Val::Px(arm_len);
            }
            CrosshairArm::Left => {
                node.left = Val::Px(-(gap + arm_len));
                node.top = Val::Px(-half_t);
                node.width = Val::Px(arm_len);
                node.height = Val::Px(thick);
            }
            CrosshairArm::Right => {
                node.left = Val::Px(gap);
                node.top = Val::Px(-half_t);
                node.width = Val::Px(arm_len);
                node.height = Val::Px(thick);
            }
        }
    }

    for (mut bg, mut vis) in &mut dot {
        bg.0 = cfg.color;
        *vis = if cfg.visible && cfg.center_dot {
            Visibility::Visible
        } else {
            Visibility::Hidden
        };
    }

    for (mut border, mut vis) in &mut hitmarker {
        if cfg.hitmarker_alpha > 0.01 {
            *vis = Visibility::Visible;
            border.set_all(Color::srgba(0.85, 0.16, 0.14, cfg.hitmarker_alpha));
        } else {
            *vis = Visibility::Hidden;
        }
    }
}

/// Rebuilds the Quake-colored Kill Feed and Chat Log `TextSpan` rows when [`HudViewModel`] changes.
pub fn update_hud_feeds_system(
    mut commands: Commands,
    hud: Res<HudViewModel>,
    mut last_counts: Local<(usize, usize)>,
    kill_feed_root: Query<Entity, With<HudKillFeedContainer>>,
    chat_log_root: Query<Entity, With<HudChatLogContainer>>,
) {
    let counts = (hud.kill_feed.len(), hud.chat_log.len());
    if !hud.is_changed() && *last_counts == counts {
        return;
    }
    *last_counts = counts;

    if let Ok(kf_entity) = kill_feed_root.single() {
        commands.entity(kf_entity).despawn_related::<Children>();
        commands.entity(kf_entity).with_children(|parent| {
            let start = hud.kill_feed.len().saturating_sub(6);
            for entry in &hud.kill_feed[start..] {
                let formatted =
                    format!("{} ^9[{}]^7 {}", entry.attacker, entry.weapon, entry.victim);
                spawn_quake_colored_row(parent, &formatted, 12.0);
            }
        });
    }

    if let Ok(chat_entity) = chat_log_root.single() {
        commands.entity(chat_entity).despawn_related::<Children>();
        commands.entity(chat_entity).with_children(|parent| {
            let start = hud.chat_log.len().saturating_sub(6);
            for entry in &hud.chat_log[start..] {
                let prefix = match entry.channel {
                    ChatChannel::Global => "^7",
                    ChatChannel::Team => "^5[TEAM] ",
                    ChatChannel::Fireteam => "^3[FT] ",
                };
                let formatted = format!("{prefix}{}^7: {}", entry.sender, entry.message);
                spawn_quake_colored_row(parent, &formatted, 12.5);
            }
        });
    }
}

fn spawn_quake_colored_row(parent: &mut ChildSpawnerCommands<'_>, quake_text: &str, font_px: f32) {
    let spans = parse_color_spans(quake_text);
    parent
        .spawn((
            Node {
                padding: UiRect::axes(Val::Px(8.0), Val::Px(2.0)),
                border_radius: BorderRadius::px(2.0, 2.0, 2.0, 2.0),
                ..default()
            },
            BackgroundColor(Color::srgba_u8(0x13, 0x17, 0x12, 180)),
        ))
        .with_children(|row| {
            row.spawn((
                Text::new(""),
                TextFont::from_font_size(FontSize::Px(font_px)),
                TextColor(theme::TEXT_PARCHMENT),
            ))
            .with_children(|text_root| {
                for span in spans {
                    let color = if span.color == EtColor::WHITE {
                        theme::TEXT_PARCHMENT
                    } else {
                        theme::et_color_to_bevy(span.color)
                    };
                    text_root.spawn((
                        TextSpan::new(span.text),
                        TextFont::from_font_size(FontSize::Px(font_px)),
                        TextColor(color),
                    ));
                }
            });
        });
}

/// Handles interactive `vsay` quick-chat menu (`V` -> `1..6` -> `1..7`), chat typing, and `F1`/`F2` votes.
#[allow(clippy::too_many_arguments)]
pub fn handle_hud_interactive_input_system(
    screen: Res<State<UiScreen>>,
    keys: Res<ButtonInput<KeyCode>>,
    mut key_messages: MessageReader<KeyboardInput>,
    mut overlays: ResMut<UiOverlays>,
    mut hud: ResMut<HudViewModel>,
    mut vsay_writer: MessageWriter<VsayEvent>,
    mut vote_writer: MessageWriter<VoteActionEvent>,
    mut chat_writer: MessageWriter<ChatSubmitEvent>,
) {
    if *screen.get() != UiScreen::InGame || overlays.show_console || overlays.show_settings {
        return;
    }

    // Active chat input typing capture
    if overlays.show_chat_input {
        for ev in key_messages.read() {
            if ev.state != ButtonState::Pressed {
                continue;
            }
            match &ev.logical_key {
                Key::Escape => {
                    overlays.show_chat_input = false;
                    hud.chat_draft.clear();
                }
                Key::Enter => {
                    let text = std::mem::take(&mut hud.chat_draft);
                    let trimmed = text.trim();
                    if !trimmed.is_empty() {
                        let channel = overlays.chat_channel;
                        chat_writer.write(ChatSubmitEvent {
                            channel,
                            text: trimmed.to_owned(),
                        });
                        hud.chat_log.push(ChatEntry {
                            channel,
                            sender: "^3You".to_owned(),
                            message: trimmed.to_owned(),
                            ttl_secs: 10.0,
                        });
                    }
                    overlays.show_chat_input = false;
                }
                Key::Backspace => {
                    hud.chat_draft.pop();
                }
                Key::Space => {
                    if hud.chat_draft.len() < 160 {
                        hud.chat_draft.push(' ');
                    }
                }
                Key::Character(s) if hud.chat_draft.len() < 160 => {
                    for ch in s.chars().filter(|c| !c.is_control()) {
                        hud.chat_draft.push(ch);
                    }
                }
                _ => {}
            }
        }
        return;
    }

    // `vsay` quick-chat digit selection when menu is open
    if overlays.show_vsay {
        if keys.just_pressed(KeyCode::Escape) || keys.just_pressed(KeyCode::Digit0) {
            overlays.show_vsay = false;
            hud.vsay_category = None;
            return;
        }
        if let Some(digit) = pressed_digit(&keys) {
            if let Some(cat_id) = hud.vsay_category {
                if let Some((_, _, phrases)) =
                    VSAY_CATEGORIES.iter().find(|(id, _, _)| *id == cat_id)
                    && let Some((_, code, text)) = phrases.iter().find(|(id, _, _)| *id == digit)
                {
                    vsay_writer.write(VsayEvent {
                        code: (*code).to_owned(),
                        text: (*text).to_owned(),
                    });
                    overlays.show_vsay = false;
                    hud.vsay_category = None;
                }
            } else if VSAY_CATEGORIES.iter().any(|(id, _, _)| *id == digit) {
                hud.vsay_category = Some(digit);
            }
        }
        return;
    }

    // Active callvote quick-keys (`F1` Yes / `F2` No)
    if let Some(vote) = &mut hud.active_vote
        && vote.local_voted.is_none()
    {
        if keys.just_pressed(KeyCode::F1) {
            vote.local_voted = Some(true);
            vote.yes_votes += 1;
            vote_writer.write(VoteActionEvent::Yes);
        } else if keys.just_pressed(KeyCode::F2) {
            vote.local_voted = Some(false);
            vote.no_votes += 1;
            vote_writer.write(VoteActionEvent::No);
        }
    }
}

fn pressed_digit(keys: &ButtonInput<KeyCode>) -> Option<u8> {
    const DIGITS: [(KeyCode, u8); 7] = [
        (KeyCode::Digit1, 1),
        (KeyCode::Digit2, 2),
        (KeyCode::Digit3, 3),
        (KeyCode::Digit4, 4),
        (KeyCode::Digit5, 5),
        (KeyCode::Digit6, 6),
        (KeyCode::Digit7, 7),
    ];
    DIGITS
        .iter()
        .find_map(|&(code, num)| keys.just_pressed(code).then_some(num))
}

/// Formats a compact tactical compass strip for the given yaw angle in degrees (`0..360`).
#[must_use]
pub fn format_compass_strip(yaw_deg: f32) -> String {
    const DIRECTIONS: [&str; 8] = ["N", "NE", "E", "SE", "S", "SW", "W", "NW"];
    let norm = yaw_deg.rem_euclid(360.0);
    let idx = ((norm + 22.5) / 45.0).floor() as usize % 8;
    let left = DIRECTIONS[(idx + 7) % 8];
    let center = DIRECTIONS[idx];
    let right = DIRECTIONS[(idx + 1) % 8];
    format!("{left}   ···   [ {center} ]   ···   {right}    {norm:03.0}°")
}

fn format_vsay_menu(category: Option<u8>) -> String {
    let mut out = String::new();
    match category {
        None => {
            out.push_str("QUICK VOICE CHAT (V)\n");
            for (id, label, _) in VSAY_CATEGORIES {
                out.push_str(&format!("  [{id}] {label}\n"));
            }
            out.push_str("  [0/Esc] Cancel");
        }
        Some(cat_id) => {
            if let Some((_, label, phrases)) =
                VSAY_CATEGORIES.iter().find(|(id, _, _)| *id == cat_id)
            {
                out.push_str(&format!("VOICE CHAT › {label}\n"));
                for (id, _, text) in *phrases {
                    out.push_str(&format!("  [{id}] {text}\n"));
                }
                out.push_str("  [0/Esc] Cancel");
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compass_strip_wraps_cardinals_cleanly() {
        assert!(format_compass_strip(0.0).contains("[ N ]"));
        assert!(format_compass_strip(90.0).contains("[ E ]"));
        assert!(format_compass_strip(-90.0).contains("[ W ]"));
        assert!(format_compass_strip(180.0).contains("[ S ]"));
    }
}
