//! Credits and changelog screens plus the main-menu extras bar, after ET:Legacy
//! `credits_*.menu`, `changelog.menu` and `options_system_language.menu`.
//!
//! The extras bar (bottom-center of the main menu) opens the changelog and selects the UI
//! language (`cl_lang`, applied live by [`crate::i18n`]); `CREDITS` lives in the primary top-left
//! main menu matching original W:ET `ui/main.menu`.
//! Commands: `credits`, `changelog`.

use bevy::prelude::*;
use bevy_egui::{EguiContexts, EguiPrimaryContextPass, egui};
use etgold_cvar::CmdArgs;

use crate::bridge::ClientGameSession;
use crate::cmd::{CmdContext, CmdSystems, CommandRegistry, LocalCommandEvent};
use crate::i18n::{self, tr, tr_noop};
use crate::ui::theme::{
    egui_colors, et_button, et_cancel_button, et_close_x_button, et_ingame_frame, et_menu_frame,
    et_modal_scrim, et_titlebar,
};
use crate::ui::{CvarStore, UiScreen};

/// Credits sections: `(heading msgid, lines)`.
pub const CREDITS: &[(&str, &[&str])] = &[
    (tr_noop("Programming"), &["The ETGold contributors"]),
    (
        tr_noop("Based on"),
        &[
            "Wolfenstein: Enemy Territory — Splash Damage / id Software / Activision",
            "Enemy Territory GPL source release — id Software (2010)",
            "ET: Legacy — the ET: Legacy team (reference implementation)",
            "Bevy, wgpu and egui — their respective contributors",
        ],
    ),
    (
        tr_noop("Special thanks"),
        &[
            "The Wolfenstein: Enemy Territory community",
            "Server admins and mappers keeping ET alive",
        ],
    ),
];

/// Built-in changelog: `(version, entries)`, newest first.
pub const CHANGELOG: &[(&str, &[&str])] = &[
    (
        "0.3.9",
        &[
            "Added a Match monitor FPS cap in Display settings",
            "On Norddal, Allies now defend the tunnel once the train clears the bridge",
            "Made friendly markers easier to spot on the command map and compass",
            "Fixed Native infantry animations and missing first-person Bazooka models",
            "Fixed kick votes for players with duplicate, colored or numeric names",
        ],
    ),
    (
        "0.3.8",
        &[
            "Smoothed steering and driver camera turns, and fixed passenger controls and zoom",
            "Repaired Dublon Island’s causeway, gatehouse guns, boat helms and tunnel collapses",
            "Improved Norddal demolition and avalanche effects and helped bots leave spawn",
            "Fixed Native running animations, missing weapon models and map vote previews",
            "Hid the macOS pointer during mouse capture",
        ],
    ),
    (
        "0.3.7",
        &[
            "Cut input latency and accelerated large-map loading with persistent asset caches",
            "Full-stack rendering, UI, physics and server performance optimizations",
            "Added hull-fitted boat wakes/spray VFX and Norddal’s lookout blasting plunger",
            "Fixed high-ping rubber-banding, distant player animation and weapon fallbacks",
            "Improved bot train assaults, forest detours, objective recovery and Norddal exits",
        ],
    ),
    (
        "0.3.6",
        &[
            "Both teams can build contested objectives in hosted Native matches",
            "Construction flags and supplies stay together as sites change hands",
        ],
    ),
    (
        "0.3.5",
        &[
            "Native objective matches respect each map's arena time limit",
            "Servers find nearby bots for objectives in a single pass",
            "The server browser reuses sort keys for live and cached entries",
        ],
    ),
    (
        "0.3.4",
        &[
            "Bot escorts follow moving players and fireteams spread out at rest",
            "Bot engineers move close enough to repair vehicles",
            "World packs keep the same filename across revisions",
        ],
    ),
    (
        "0.3.3",
        &[
            "Added team HQ calls and minimap highlights for Native objectives",
            "Rebuilt Dublon Island’s harbour and boats and improved driver views",
            "Optimised frame pacing, bot routing and server snapshots",
            "Restored Legacy hit sounds and fixed vehicle reverb feedback",
            "Matched ETJump 3.7.1 jump delays and kept Oasis pump bases visible",
        ],
    ),
    (
        "0.3.2",
        &[
            "Added Norddal winter railway map with articulated train escort, telegraph and avalanche",
            "Unified large-map capture bar, objective badges, compass guidance and classic levelshots",
            "Added preemptive low-VRAM checks and graceful GPU out-of-memory error dialogs",
            "Added live vote panel, vehicle crew HUD, zoomable held map and 128-slot class caps",
            "Upgraded Dublon Island, cave reverb, bot pathing/defusing and moving-train physics",
        ],
    ),
    (
        "0.3.1",
        &[
            "Host a game from the client and install Linux builds from Debian or RPM packages",
            "Fullscreen by default, automatic menu input switching and a scrollable Tab scoreboard",
            "Improved bot map scripts, waypoint routing and obstacle recovery",
            "Repaired Dublon Island terrain and improved Iron Valley rendering performance",
            "Fixed distant uniform colours, stuck binoculars and network desynchronisation",
        ],
    ),
    (
        "0.3.0",
        &[
            "Built-in Bot AI on Classic maps with Omni-Bot parity, .way/.gm, and 3D debug HUD",
            "Added ETPro, Jaymod, silEnT, N!tmod, No Quarter, and ETJump mod compatibility",
            "Modernized W:ET menus, 2-row server browser with inspector, and 6-tab Options",
            "Completed full UI i18n (de/es/fr/pl) and speed-of-sound distant combat audio",
            "Restored W:ET smoke grenade parity, batched FastDL, and EGW ocean/flag upgrades",
        ],
    ),
    (
        "0.2.3",
        &[
            "Hardened client & server against untrusted community .pk3s, maps, and servers",
            "Optimized 128-player server tick, LOS traces, delta encoding, and client startup",
            "Added Iron Valley interior dressing (42 authored props) and upgraded foliage",
            "Added WebP/BCn HD textures, multi-layer explosions, and W:ET flamethrower VFX",
            "Overhauled bot vehicle pathing, enabled enemy vehicle driving, and 128p demos",
        ],
    ),
    (
        "0.2.2",
        &[
            "Major macOS Metal, physical r_scale, Classic mode, and low-end .egw perf upgrades",
            "Prevented false Connection Interrupted / antiwarp lag and fixed pmove_fixed sub-tick",
            "Added realistic gunfire water splashes, underwater explosions, and CC0 PBR upgrades",
            "Added built-in server XP save (24h expiry), Omni-Bot syscalls, and bot config parity",
            "Fixed r_scale target sizing, first-run auto-config after wizard, and tank MG tracers",
        ],
    ),
    (
        "0.2.1",
        &[
            "Fixed macOS ETGold.app AMFI launch crash by removing restricted entitlements",
            "Added fail-closed macOS AMFI entitlement audit and launch smoke check to releases",
            "Published etgold-ded release archives and GHCR server images (glibc-compatible)",
            "Fixed EXEC_INSERT config ordering, raised command queue cap, renamed ironvalley",
        ],
    ),
    (
        "0.2.0",
        &[
            "Dedicated server (etgold-ded), Native 128-256p mode, Territory/Conquest, and Bot AI",
            "ETGold Worlds (.egw), multi-crew drivable vehicles, and Iron Valley showcase map",
            "QUIC pak downloads, pipelined UDP downloads, etgold-modkit, and .etgfx mod effects",
            "BSP deluxemaps, HDR IBL, HD mip streaming, night lighting, flipbook VFX, and reverb",
            "ET Gold/Classic/Custom presets, radial vsay wheel, skill ratings, and gameplay fixes",
        ],
    ),
    (
        "0.1.5",
        &[
            "Submerged underwater visuals, refractive water, and muffled underwater audio",
            "GPU SDF crosshairs, scopes, binoculars, and diagonal hitmarkers; smoother stance/stair motion",
            "Isolated autodownloads in dlcache and kept base menus, audio, fonts, and locales mod-safe",
            "Switched HD textures and map mirror to mirror.etgold.app; enhanced minimap objectives",
            "Fixed additive fog, hit sounds, tank camera, landmines, server browser cache, and UI polish",
        ],
    ),
    (
        "0.1.4",
        &[
            "Redesigned intermission debriefing and map vote to match W:ET 4-panel layout",
            "Rendering performance gains: bindless materials, batched world/models, tuned SSAO",
            "Added Visual Lab CRT monitor shader, VFS path command, and simplified wounded prompt",
            "Fixed HD texture VFS precedence, fog-cleared skies, beam UVs, and tick interp",
            "Matched W:ET knife, breakable, spark, and mortar VFX; fixed modals and chat notify",
        ],
    ),
    (
        "0.1.3",
        &[
            "Aligned menus, Limbo, loading dossier, scoreboard, and backdrop with original W:ET style",
            "Guided team, class, and weapon join flow for live servers",
            "Consolidated .weap script parsing, weapon bank cycling, and no-ammo switch sounds",
            "Fixes for HUD crosshair/hints, mortar tracker, akimbo/landmine ammo, and viewmodels",
            "Fixes for cabinet stock, capture flags, mover animations, mounted guns, and flamethrower",
        ],
    ),
    (
        "0.1.2",
        &[
            "Optional Splatterladder HD textures in onboarding and Graphics settings",
            "Visual Lab VRR pacing, object motion vectors, and smoother sub-frame animation",
            "Improved HUD scaling, input hints, map and compass readability, and loading",
            "Improved lighting, combat effects, weapon rendering, and performance",
            "Fixes for recent servers, scroll-wheel jump, and asset handling",
        ],
    ),
    (
        "0.1.0",
        &[
            "Protocol 84 networking: OOB, netchan, Huffman, delta snapshots, server browser",
            "Layered PK3 VFS with sv_pure checks and HTTP/UDP autodownload",
            "IBSP v47 maps, Q3 shaders, hybrid lighting and visual presets",
            "Character models (.md3/.mdm/.mdx), bg_pmove physics and prediction",
            "GPU particles, dynamic combat lights, decals, weather and spatial audio",
            "HUD, limbo menu, scoreboard, console, settings and first-launch wizard",
            "Command buffer, configs, player profiles and screenshots",
            "Crash reports, versionInfo, opt-in update check",
            "IRC chat, credits / changelog screens, master MOTD and cl_lang localisation",
        ],
    ),
];

/// Which extra screens are open.
#[derive(Resource, Debug, Default)]
pub struct CreditsUiState {
    /// Credits window.
    pub show_credits: bool,
    /// Changelog window.
    pub show_changelog: bool,
}

/// Credits, changelog and the main-menu extras bar.
pub struct CreditsUiPlugin;

impl Plugin for CreditsUiPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<CreditsUiState>()
            .add_systems(Startup, register_credits_commands_system)
            .add_systems(Update, credits_command_system.after(CmdSystems::Execute))
            .add_systems(
                EguiPrimaryContextPass,
                (render_extras_bar_system, render_credits_windows_system).chain(),
            );
    }
}

fn cmd_dispatch_local(ctx: &mut CmdContext<'_>, args: &CmdArgs) {
    ctx.dispatched.push(args.clone());
}

fn register_credits_commands_system(registry: Option<ResMut<CommandRegistry>>) {
    if let Some(mut registry) = registry {
        registry.add("credits", "Shows the credits.", cmd_dispatch_local);
        registry.add("changelog", "Shows the changelog.", cmd_dispatch_local);
    }
}

fn credits_command_system(
    mut local: MessageReader<LocalCommandEvent>,
    mut state: ResMut<CreditsUiState>,
) {
    for ev in local.read() {
        match ev.name().as_str() {
            "credits" => state.show_credits = !state.show_credits,
            "changelog" => state.show_changelog = !state.show_changelog,
            _ => {}
        }
    }
}

/// Bottom-center main-menu extras bar: changelog and the language selector.
fn render_extras_bar_system(
    mut contexts: EguiContexts,
    screen: Res<State<UiScreen>>,
    mut state: ResMut<CreditsUiState>,
    mut cvars: ResMut<CvarStore>,
    session: Res<ClientGameSession>,
) {
    if *screen.get() != UiScreen::MainMenu {
        return;
    }
    let Ok(ctx) = contexts.ctx_mut() else {
        return;
    };
    let current = cvars
        .0
        .get_str("cl_lang")
        .unwrap_or(i18n::DEFAULT_LANGUAGE)
        .to_owned();
    let mut chosen: Option<String> = None;
    egui::Area::new(egui::Id::new("etgold_menu_extras"))
        .anchor(egui::Align2::CENTER_BOTTOM, egui::vec2(0.0, -14.0))
        .show(ctx, |ui| {
            et_menu_frame().show(ui, |ui| {
                ui.horizontal(|ui| {
                    if et_button(ui, &tr("CHANGELOG"), egui::vec2(92.0, 22.0)).clicked() {
                        state.show_changelog = !state.show_changelog;
                    }
                    ui.separator();
                    ui.label(
                        egui::RichText::new(tr("Language"))
                            .size(11.5)
                            .color(egui_colors::ET_TEXT_BUTTON),
                    );
                    egui::ComboBox::from_id_salt("etgold_cl_lang")
                        .selected_text(i18n::language_name(&current))
                        .show_ui(ui, |ui| {
                            for code in i18n::available_languages(session.vfs.as_deref()) {
                                let selected = code.eq_ignore_ascii_case(&current);
                                if ui
                                    .selectable_label(selected, i18n::language_name(&code))
                                    .clicked()
                                    && !selected
                                {
                                    chosen = Some(code);
                                }
                            }
                        });
                });
            });
        });
    if let Some(code) = chosen {
        // `cl_lang` is applied on the next frame by `i18n::apply_language_system`.
        let _ = cvars.0.set("cl_lang", &code);
    }
}

fn render_credits_windows_system(mut contexts: EguiContexts, mut state: ResMut<CreditsUiState>) {
    if !state.show_credits && !state.show_changelog {
        return;
    }
    let Ok(ctx) = contexts.ctx_mut() else {
        return;
    };
    let escape_pressed = ctx.input(|i| i.key_pressed(egui::Key::Escape));
    let viewport = ctx.content_rect().size();
    if state.show_credits {
        et_modal_scrim(ctx, "etgold_credits_scrim");
        let mut close = escape_pressed;
        let win_w = (viewport.x - 24.0).clamp(320.0, 480.0);
        egui::Window::new(tr("CREDITS"))
            .id(egui::Id::new("etgold_credits"))
            .title_bar(false)
            .frame(et_ingame_frame())
            .order(egui::Order::Foreground)
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
            .default_width(win_w)
            .max_width(win_w)
            .show(ctx, |ui| {
                et_titlebar(ui, &tr("CREDITS"), |ui| {
                    if et_close_x_button(ui).clicked() {
                        close = true;
                    }
                });
                ui.add_space(8.0);
                ui.vertical_centered(|ui| {
                    crate::ui::brand::wordmark(ui);
                    ui.label(
                        egui::RichText::new(crate::crash::version_string())
                            .color(egui_colors::TEXT_MUTED),
                    );
                    for (heading, lines) in CREDITS {
                        ui.add_space(10.0);
                        ui.label(
                            egui::RichText::new(tr(heading))
                                .strong()
                                .color(egui_colors::ET_TEXT_HEADER),
                        );
                        for line in *lines {
                            ui.label(*line);
                        }
                    }
                    ui.add_space(10.0);
                    ui.label(
                        egui::RichText::new(tr(
                            "Wolfenstein: Enemy Territory is a trademark of id Software. ETGold \
                             ships no game assets.",
                        ))
                        .size(11.0)
                        .color(egui_colors::TEXT_MUTED),
                    );
                    ui.add_space(10.0);
                    if et_cancel_button(ui, &tr("CLOSE"), egui::vec2(140.0, 26.0)).clicked() {
                        close = true;
                    }
                });
            });
        if close {
            state.show_credits = false;
        }
    }
    if state.show_changelog {
        et_modal_scrim(ctx, "etgold_changelog_scrim");
        let mut close = escape_pressed;
        let win_w = (viewport.x - 24.0).clamp(340.0, 520.0);
        let win_h = (viewport.y - 80.0).clamp(260.0, 380.0);
        egui::Window::new(tr("CHANGELOG"))
            .id(egui::Id::new("etgold_changelog"))
            .title_bar(false)
            .frame(et_ingame_frame())
            .order(egui::Order::Foreground)
            .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
            .collapsible(false)
            .resizable(false)
            .default_size([win_w, win_h])
            .max_size([win_w, win_h])
            .show(ctx, |ui| {
                et_titlebar(ui, &tr("CHANGELOG"), |ui| {
                    if et_close_x_button(ui).clicked() {
                        close = true;
                    }
                });
                ui.add_space(6.0);
                egui::ScrollArea::vertical()
                    .max_height((win_h - 82.0).max(160.0))
                    .show(ui, |ui| {
                        for (version, entries) in CHANGELOG {
                            ui.label(
                                egui::RichText::new(format!("ETGold {version}"))
                                    .strong()
                                    .color(egui_colors::ET_TEXT_HOVER),
                            );
                            for entry in *entries {
                                ui.label(format!("• {entry}"));
                            }
                            ui.add_space(8.0);
                        }
                    });
                ui.add_space(6.0);
                ui.vertical_centered(|ui| {
                    if et_cancel_button(ui, &tr("CLOSE"), egui::vec2(140.0, 26.0)).clicked() {
                        close = true;
                    }
                });
            });
        if close {
            state.show_changelog = false;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn changelog_lists_this_version() {
        assert!(
            CHANGELOG
                .iter()
                .any(|(v, _)| *v == env!("CARGO_PKG_VERSION"))
        );
        assert!(CREDITS.iter().all(|(_, lines)| !lines.is_empty()));
    }
}
