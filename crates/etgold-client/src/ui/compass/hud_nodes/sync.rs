use bevy::ecs::system::SystemParam;
use bevy::image::TRANSPARENT_IMAGE_HANDLE;
use bevy::prelude::*;
use bevy::window::PrimaryWindow;
use etgold_cgame::GameStateKind;
use glam::Vec2;

use super::build::{PULSE_RING_BASE_DIAMETER, RIM_BEACON_BASE_SIZE, spawn_icon_slot};
use super::{CompassCaptionCache, CompassHudEntities, CompassIconSlotEntities, CompassNativeCache};
use crate::bridge::ClientGameSession;
use crate::bridge::net_loop::LiveFrame;
use crate::ui::command_map::guidance::{MissionPrompt, local_prompt, local_viewer};
use crate::ui::command_map::{
    AutomapState, CommandMapData, MapIcon, MapIconKind, MapIconPriority, MapProjection,
    collect_map_icons_into, map_distance_cache_key, objective_breathe_alpha,
    primary_objective_summary, write_map_distance,
};
use crate::ui::compass::math::{
    AUTOMAP_ICON_SIZE, COMPASS_CARDINAL_POINTS, COMPASS_DECOR, COMPASS_POINT_TOWARD_NORTH,
    COMPASS_SQUARE, CompassRect, PRIMARY_CARDINALS, bevy_priority_accent_color, bevy_team_color,
    compass_arrow_rotation_rad, compass_caption_rect, compass_icon_draw_order,
    compass_outer_inner_rects, compass_pass_flags, compass_screen_angle, compass_shape_clamp,
    compass_shape_contains, compass_shape_contains_disc, screen_dir,
};
use crate::ui::compass_material::{CompassMapMaterial, CompassMapUniform, CompassProceduralArt};
use crate::ui::fireteam::{FireteamTable, fireteam_of};
use crate::ui::hud::{HudAnchor, layout, visible_if};
use crate::ui::resolve_hud_scale_from_cvar;
use crate::ui::state::{CvarStore, HudViewModel, UiOverlays, UiScreen};
use crate::ui::theme::{self, PULSE_RING_MAX, objective_pulse_ring};
use crate::ui::virtual_screen::{HAnchor, VAnchor, VirtualScreen};

/// Read-only gameplay inputs grouped for [`update_compass_hud_system`].
#[derive(SystemParam)]
pub(in crate::ui::compass) struct CompassReadParams<'w, 's> {
    windows: Query<'w, 's, &'static Window, With<PrimaryWindow>>,
    ui_scale: Option<Res<'w, UiScale>>,
    screen: Res<'w, State<UiScreen>>,
    overlays: Res<'w, UiOverlays>,
    frame: Res<'w, LiveFrame>,
    session: Res<'w, ClientGameSession>,
    cvars: Res<'w, CvarStore>,
    hud: Option<Res<'w, HudViewModel>>,
    automap: Res<'w, AutomapState>,
    data: Res<'w, CommandMapData>,
    fireteams: Res<'w, FireteamTable>,
    layout: Res<'w, crate::ui::hud_layout::HudLayout>,
    mortar: Option<Res<'w, crate::ui::hud_extras::MortarTracker>>,
    time: Option<Res<'w, Time<Real>>>,
    radio: Option<Res<'w, crate::audio::runtime::ObjectiveRadio>>,
    art: Option<Res<'w, CompassProceduralArt>>,
}

/// Disjoint per-component UI queries for [`update_compass_hud_system`].
#[derive(SystemParam)]
pub(in crate::ui::compass) struct CompassUiQueries<'w, 's> {
    nodes: Query<'w, 's, &'static mut Node>,
    vis: Query<'w, 's, &'static mut Visibility>,
    bgs: Query<'w, 's, &'static mut BackgroundColor>,
    borders: Query<'w, 's, &'static mut BorderColor>,
    images: Query<'w, 's, &'static mut ImageNode>,
    transforms: Query<'w, 's, &'static mut UiTransform>,
    z_indices: Query<'w, 's, &'static mut ZIndex>,
    texts: Query<
        'w,
        's,
        (
            &'static mut Text,
            &'static mut TextFont,
            &'static mut TextColor,
        ),
    >,
}

fn set_box_px(node: &mut Mut<'_, Node>, rect: CompassRect, inv: f32) {
    let (l, t, w, h) = (
        Val::Px(rect.x * inv),
        Val::Px(rect.y * inv),
        Val::Px(rect.w * inv),
        Val::Px(rect.h * inv),
    );
    let cur: &Node = node;
    if cur.left != l || cur.top != t || cur.width != w || cur.height != h {
        let n: &mut Node = node;
        n.left = l;
        n.top = t;
        n.width = w;
        n.height = h;
    }
}

fn set_origin_box(node: &mut Mut<'_, Node>, w: f32, h: f32) {
    let left = Val::Px(0.0);
    let top = Val::Px(0.0);
    let width = Val::Px(w);
    let height = Val::Px(h);
    let cur: &Node = node;
    if cur.left != left || cur.top != top || cur.width != width || cur.height != height {
        let n: &mut Node = node;
        n.left = left;
        n.top = top;
        n.width = width;
        n.height = height;
    }
}

fn set_centered_box(node: &mut Mut<'_, Node>, cx: f32, cy: f32, w: f32, h: f32) {
    let left = Val::Px(cx - w * 0.5);
    let top = Val::Px(cy - h * 0.5);
    let width = Val::Px(w);
    let height = Val::Px(h);
    let cur: &Node = node;
    if cur.left != left || cur.top != top || cur.width != width || cur.height != height {
        let n: &mut Node = node;
        n.left = left;
        n.top = top;
        n.width = width;
        n.height = height;
    }
}

fn write_truncated_caption(out: &mut String, text: &str, max_chars: usize) {
    out.clear();
    let trimmed = text.trim();
    if max_chars == 0 {
        return;
    }
    if trimmed.chars().count() <= max_chars {
        out.push_str(trimmed);
        return;
    }
    if max_chars == 1 {
        out.push('…');
        return;
    }
    for ch in trimmed.chars().take(max_chars - 1) {
        out.push(ch);
    }
    out.push('…');
}

fn update_caption_cache(
    caption: &mut CompassCaptionCache,
    tag: &'static str,
    name: &str,
    distance_units: f32,
    draw_unit: i32,
    cap_w: f32,
    font_px: f32,
) {
    let dist_key = map_distance_cache_key(distance_units, draw_unit);
    if caption.dist_key != Some(dist_key) {
        write_map_distance(&mut caption.dist, distance_units, draw_unit);
        caption.dist_key = Some(dist_key);
    }
    let approx_dist_w = caption.dist.chars().count() as f32 * font_px * 0.62;
    let avail_name_w = (cap_w - 5.0 - approx_dist_w - 6.0 - 14.5).max(20.0);
    let approx_chars = ((avail_name_w / (font_px * 0.56)).floor() as usize).clamp(6, 26);
    if !caption.label_valid
        || caption.label_tag != tag
        || caption.label_max_chars != approx_chars
        || caption.label_name != name
    {
        caption.label_valid = true;
        caption.label_tag = tag;
        caption.label_max_chars = approx_chars;
        caption.label_name.clear();
        caption.label_name.push_str(name);
        if matches!(
            tag,
            "DEFEND"
                | "CUT OFF"
                | "CAPTURE"
                | "BUILD"
                | "DESTROY"
                | "COLLECT"
                | "DELIVER"
                | "BLOCK"
        ) {
            caption.scratch.clear();
            caption.scratch.push_str(tag);
            caption.scratch.push_str(": ");
            caption.scratch.push_str(name);
            write_truncated_caption(&mut caption.label, &caption.scratch, approx_chars);
        } else {
            write_truncated_caption(&mut caption.label, name, approx_chars);
        }
    }
}

fn update_prompt(
    ui: &mut CompassUiQueries<'_, '_>,
    nodes: &CompassHudEntities,
    prompt: MissionPrompt,
    vs: &VirtualScreen,
    center_x: f32,
    inv: f32,
    label: &mut String,
) {
    let accent = if prompt.urgent {
        theme::ACCENT_URGENT
    } else {
        theme::ACCENT_GOLD
    };
    let scale = vs.px(1.0).max(1.0);
    let width = (prompt.text.chars().count() as f32 * 6.5 + 54.).clamp(222., 360.);
    let rect = CompassRect::from_center_size(
        Vec2::new(center_x, 52.0 * scale),
        Vec2::new((width * scale).min(center_x * 1.9), 26.0 * scale),
    );
    if let Ok(mut node) = ui.nodes.get_mut(nodes.prompt_root) {
        set_box_px(&mut node, rect, inv);
    }
    if let Ok(mut border) = ui.borders.get_mut(nodes.prompt_root) {
        border.set_if_neq(BorderColor::all(accent));
    }
    if let Ok((mut text, mut font, _)) = ui.texts.get_mut(nodes.prompt_text) {
        label.clear();
        label.push_str(&prompt.text);
        if let Some(left) = prompt.seconds {
            use std::fmt::Write;
            let _ = write!(label, "   {left}s");
        }
        if text.0 != *label {
            text.0.clone_from(label);
        }
        let size = FontSize::Px(11.0 * scale * inv);
        if font.font_size != size {
            font.font_size = size;
        }
    }
}

/// Updates the native `bevy_ui` compass minimap and objective caption every frame during gameplay
/// without touching `bevy_egui`.
#[allow(clippy::too_many_lines)]
pub(in crate::ui::compass) fn update_compass_hud_system(
    mut commands: Commands,
    params: CompassReadParams<'_, '_>,
    mut entities: Option<ResMut<CompassHudEntities>>,
    mut materials: Option<ResMut<Assets<CompassMapMaterial>>>,
    mut ui: CompassUiQueries<'_, '_>,
    mut cache: Local<CompassNativeCache>,
) {
    let Some(entities_ref) = entities.as_deref() else {
        return;
    };
    let state = &params.session.cgame.state;
    let in_game = *params.screen.get() == UiScreen::InGame
        && params.frame.active
        && !params.overlays.show_limbo
        && state.match_info.game_state != GameStateKind::Intermission;
    let placement = params.layout.place("compass", layout::COMPASS);
    cache.cvars.refresh(&params.cvars.0);
    let (draw_compass, _, _) = compass_pass_flags(
        cache.cvars.draw_2d,
        cache.cvars.draw_compass,
        params.automap.visible,
        params.automap.expanded,
        placement.is_some(),
        state.active_capture_zone.is_some(),
    );

    let prompt = (in_game && cache.cvars.draw_2d && !params.automap.expanded)
        .then(|| local_viewer(&params.session))
        .flatten()
        .and_then(|(team, pos)| local_prompt(state, team, pos));
    if let Ok(mut vis) = ui.vis.get_mut(entities_ref.prompt_root) {
        vis.set_if_neq(visible_if(prompt.is_some()));
    }
    if let Ok(mut vis) = ui.vis.get_mut(entities_ref.root) {
        vis.set_if_neq(if in_game && draw_compass {
            Visibility::Visible
        } else {
            Visibility::Hidden
        });
    }
    if !in_game || (!draw_compass && prompt.is_none()) {
        return;
    }

    let (win_w, win_h) = params
        .windows
        .single()
        .map_or((1920.0, 1080.0), |w| (w.width(), w.height()));
    let inv = 1.0 / params.ui_scale.as_deref().map_or(1.0, |s| s.0).max(0.01);
    let hud_scale = resolve_hud_scale_from_cvar(cache.cvars.hud_scale, params.hud.as_deref());
    let vs = VirtualScreen::new(win_w, win_h, hud_scale);
    if let Some(prompt) = prompt {
        update_prompt(
            &mut ui,
            entities_ref,
            prompt,
            &vs,
            win_w * 0.5,
            inv,
            &mut cache.caption.scratch,
        );
    }
    if !draw_compass {
        return;
    }
    let now_secs = params.time.as_deref().map_or(0.0, Time::elapsed_secs_f64);
    // Quantize highlight, pulse, rim-beacon, and caption breathing animations to 20 Hz so steady
    // gameplay at 125–250 FPS doesn't invalidate Taffy layout or redraw colours every frame.
    let anim_secs = (now_secs * 20.0).floor() / 20.0;

    let anchor = placement.unwrap_or(HudAnchor {
        rect: layout::COMPASS,
        h: HAnchor::Right,
        v: VAnchor::Top,
    });
    let (outer, inner) = compass_outer_inner_rects(anchor, &vs);
    let style = cache.cvars.style;
    let square = style & COMPASS_SQUARE != 0;
    let north_up = style & COMPASS_POINT_TOWARD_NORTH != 0;

    // Position the outer bezel box and inner map viewport.
    if let Ok(mut node) = ui.nodes.get_mut(entities_ref.outer) {
        set_box_px(&mut node, outer, inv);
    }
    let inner_local =
        CompassRect::from_center_size(Vec2::new(outer.w * 0.5, outer.h * 0.5), inner.size());
    if let Ok(mut node) = ui.nodes.get_mut(entities_ref.inner_map) {
        set_box_px(&mut node, inner_local, inv);
        if entities_ref.material.is_none() {
            let br = if square {
                BorderRadius::ZERO
            } else {
                BorderRadius::MAX
            };
            if node.border_radius != br {
                node.border_radius = br;
            }
        }
    }

    // Bezel decor ring (`gfx/2d/compass`) or translucent fallback disc/square.
    let show_decor = style & COMPASS_DECOR != 0;
    if let Ok(mut vis) = ui.vis.get_mut(entities_ref.decor) {
        vis.set_if_neq(visible_if(show_decor));
    }
    if show_decor {
        let compass_art = params.data.icons.get("gfx/2d/compass");
        if let Ok(mut img) = ui.images.get_mut(entities_ref.decor) {
            let target = compass_art.map_or(TRANSPARENT_IMAGE_HANDLE, |i| i.handle.clone());
            if img.image != target {
                img.image = target;
            }
        }
        if let Ok(mut bg) = ui.bgs.get_mut(entities_ref.decor) {
            let target = if compass_art.is_some() {
                Color::NONE
            } else {
                Color::srgba_u8(0x29, 0x33, 0x2b, 128)
            };
            bg.set_if_neq(BackgroundColor(target));
        }
        if let Ok(mut node) = ui.nodes.get_mut(entities_ref.decor) {
            let br = if square || compass_art.is_some() {
                BorderRadius::ZERO
            } else {
                BorderRadius::MAX
            };
            if node.border_radius != br {
                node.border_radius = br;
            }
        }
    }

    // Gather live entities, fireteam, mortar marker, and map projection.
    let CompassNativeCache {
        live,
        icons,
        order,
        cvars: cvar_cache,
        caption,
    } = &mut *cache;
    live.refresh(&params.session);
    let coords = params.data.effective_coords(state);
    let fireteams = params.fireteams.fireteams(state);
    let fireteam =
        fireteam_of(&fireteams, live.local_client).map_or(&[][..], |f| f.members.as_slice());
    let mortar_marker = params.mortar.as_deref().and_then(|m| m.impact_marker());
    collect_map_icons_into(icons, state, live, fireteam, cvar_cache.spawns, false);
    if let Some(marker) = mortar_marker.as_ref() {
        icons.push(MapIcon::mortar_impact(marker, live.team));
    }
    crate::ui::command_map::highlight_announcements(icons, state, live, params.radio.as_deref());
    let primary = primary_objective_summary(icons, live.origin.truncate());

    let centre_local = inner_local.center();
    let inner_size = inner_local.size();
    let proj = if let Some(c) = coords.as_ref() {
        MapProjection::automap(
            c,
            centre_local,
            inner_size,
            live.origin.truncate(),
            cvar_cache.zoom,
            live.yaw,
            north_up,
        )
    } else {
        MapProjection {
            center_px: centre_local,
            center_world: live.origin.truncate(),
            scale: Vec2::new(1.0, -1.0),
            rotation: if north_up {
                0.0
            } else {
                crate::ui::command_map::compass_rotation_deg(live.yaw).to_radians()
            },
        }
    };

    // Update GPU compass map material ONLY when uniforms or levelshot handle actually changed
    // (avoids `materials.get_mut` emitting `AssetEvent::Modified` and re-extracting every frame).
    if let Some(mat_handle) = entities_ref.material.as_ref() {
        let levelshot_handle = params
            .data
            .coords
            .and(params.data.levelshot.as_ref())
            .map(|i| i.handle.clone());
        let has_levelshot = levelshot_handle.is_some();
        let new_params = CompassMapUniform::from_projection(
            &proj,
            coords.as_ref(),
            inner_size,
            has_levelshot,
            square,
            Some(live.yaw),
            1.0,
        );
        let needs_update = materials
            .as_deref()
            .and_then(|mats| mats.get(mat_handle))
            .is_some_and(|mat| mat.params != new_params || mat.levelshot != levelshot_handle);
        if needs_update
            && let Some(mats) = materials.as_deref_mut()
            && let Some(mut mat) = mats.get_mut(mat_handle)
        {
            mat.params = new_params;
            mat.levelshot = levelshot_handle;
        }
    }

    // Sort and position pooled native icon nodes.
    let icon_px = vs.px(AUTOMAP_ICON_SIZE).max(4.0);
    let edge_scale = cvar_cache.edge_scale;
    order.clear();
    if coords.is_some() {
        order.extend(0..icons.len() as u32);
        order.sort_by_key(|&i| compass_icon_draw_order(&icons[i as usize]));
    } else if let Some(me_idx) = icons
        .iter()
        .position(|i| i.kind == MapIconKind::LocalPlayer)
    {
        order.push(me_idx as u32);
    }

    let mut used = 0_usize;
    let mut new_slots: Vec<CompassIconSlotEntities> = Vec::new();
    for &idx in order.iter() {
        let icon = &icons[idx as usize];
        let raw_p = proj.world_to_screen(icon.world);
        let mut p = raw_p;
        let highlighted = icon.highlighted();
        let mut size = icon.display_size(icon_px);
        let mut clamped = false;
        if !compass_shape_contains(inner_local, square, p) {
            // Secondary jobs stay on the full map and appear here when in range.
            if icon.tag_override.is_some() && !highlighted {
                continue;
            }
            if coords.is_some()
                && (icon.announced || icon.kind.clamps_to_edge())
                && edge_scale > 0.0
            {
                let eff_scale = if highlighted {
                    edge_scale.max(0.88)
                } else {
                    edge_scale
                };
                size *= eff_scale;
                p = compass_shape_clamp(inner_local, square, p, size * 0.5);
                clamped = true;
            } else {
                continue;
            }
        }

        if used >= entities_ref.icon_pool.len() {
            new_slots.push(spawn_icon_slot(&mut commands, entities_ref.icons_layer));
            // Deferred entity becomes queryable next frame.
            used += 1;
            continue;
        }
        let slot = entities_ref.icon_pool[used];
        used += 1;

        if let Ok(mut tf) = ui.transforms.get_mut(slot.root) {
            tf.set_if_neq(UiTransform::from_translation(Val2::new(
                Val::Px(p.x * inv),
                Val::Px(p.y * inv),
            )));
        }
        if let Ok(mut vis) = ui.vis.get_mut(slot.root) {
            vis.set_if_neq(Visibility::Inherited);
        }
        if let Ok(mut z) = ui.z_indices.get_mut(slot.root) {
            z.set_if_neq(ZIndex(compass_icon_draw_order(icon)));
        }

        let urgent = icon.announced || icon.priority == MapIconPriority::Urgent;
        let accent = if icon.announced {
            crate::ui::theme::ACCENT_RADIO
        } else {
            bevy_priority_accent_color(icon.priority)
        };
        // Objective highlight backing disc, breathing ring, and expanding radar ripple.
        if highlighted {
            let breathe = objective_breathe_alpha(anim_secs, urgent);
            let rim_tight = coords.is_some()
                && !compass_shape_contains_disc(inner_local, square, p, size * PULSE_RING_MAX);
            let compact = clamped || rim_tight;
            let (ring_r, ring_a) = objective_pulse_ring(anim_secs, urgent);

            let disc_d = size * 1.12 * inv;
            if let Ok(mut node) = ui.nodes.get_mut(slot.highlight_disc) {
                set_centered_box(&mut node, 0.0, 0.0, disc_d, disc_d);
            }
            if let Ok(mut vis) = ui.vis.get_mut(slot.highlight_disc) {
                vis.set_if_neq(Visibility::Inherited);
            }

            let inner_d = size * 1.16 * inv;
            if let Ok(mut node) = ui.nodes.get_mut(slot.highlight_ring) {
                set_centered_box(&mut node, 0.0, 0.0, inner_d, inner_d);
            }
            if let Ok(mut border) = ui.borders.get_mut(slot.highlight_ring) {
                let target_border = BorderColor::all(accent.with_alpha(breathe.clamp(0.0, 1.0)));
                border.set_if_neq(target_border);
            }
            if let Ok(mut vis) = ui.vis.get_mut(slot.highlight_ring) {
                vis.set_if_neq(Visibility::Inherited);
            }

            let (pulse_r, pulse_a) = if compact {
                (0.55 + (ring_r - 0.58) * 0.45, ring_a * 0.85)
            } else {
                (ring_r, ring_a)
            };
            let show_pulse = pulse_a > 0.01;
            if let Ok(mut vis) = ui.vis.get_mut(slot.pulse_ring) {
                vis.set_if_neq(visible_if(show_pulse));
            }
            if show_pulse {
                let pulse_d = size * pulse_r * 2.0 * inv;
                if let Ok(mut tf) = ui.transforms.get_mut(slot.pulse_ring) {
                    tf.set_if_neq(UiTransform::from_scale(bevy::math::Vec2::splat(
                        pulse_d / PULSE_RING_BASE_DIAMETER,
                    )));
                }
                if let Ok(mut border) = ui.borders.get_mut(slot.pulse_ring) {
                    let target_border =
                        BorderColor::all(accent.with_alpha(pulse_a.clamp(0.0, 1.0)));
                    border.set_if_neq(target_border);
                }
            }
        } else {
            for e in [slot.highlight_disc, slot.highlight_ring, slot.pulse_ring] {
                if let Ok(mut vis) = ui.vis.get_mut(e) {
                    vis.set_if_neq(Visibility::Hidden);
                }
            }
        }

        // Selected spawn gold ring.
        if let Ok(mut vis) = ui.vis.get_mut(slot.select_ring) {
            vis.set_if_neq(visible_if(icon.selected));
        }
        if icon.selected {
            let sel_d = size * 1.3 * inv;
            if let Ok(mut node) = ui.nodes.get_mut(slot.select_ring) {
                set_centered_box(&mut node, 0.0, 0.0, sel_d, sel_d);
            }
        }

        // Icon visual body: VFS texture, procedural player arrow, or procedural glyph disc.
        let base_color = match icon.kind {
            MapIconKind::FireteamMate => Color::srgb_u8(0x4e, 0xa6, 0x4e),
            _ if icon.friendly => theme::ACCENT_RADIO,
            MapIconKind::ObjectiveCarrier | MapIconKind::Objective => theme::ACCENT_GOLD,
            MapIconKind::LocalPlayer => Color::WHITE,
            _ => bevy_team_color(icon.team),
        };
        let vfs_art = icon.art_path().and_then(|path| params.data.icons.get(path));
        let is_player_arrow = matches!(
            icon.kind,
            MapIconKind::LocalPlayer
                | MapIconKind::Teammate
                | MapIconKind::FireteamMate
                | MapIconKind::Disguised
                | MapIconKind::SpottedEnemy
        ) && icon.yaw.is_some()
            && !icon.medic;

        if let Some(img_asset) = vfs_art {
            let is_mortar = matches!(
                icon.kind,
                MapIconKind::MortarImpact | MapIconKind::MortarImpactOutOfMap
            );
            let tint = if icon.kind == MapIconKind::MortarImpactOutOfMap {
                Color::srgba(1.0, 1.0, 1.0, 0.5)
            } else if icon.kind == MapIconKind::EnemyVehicle {
                base_color
            } else {
                Color::WHITE
            };
            let angle = if is_mortar {
                let yaw = icon.yaw.unwrap_or(0.0).to_radians();
                let dir = proj.world_dir_to_screen(Vec2::new(yaw.cos(), yaw.sin()));
                dir.y.atan2(dir.x) + 135_f32.to_radians()
            } else {
                0.0
            };
            let sz = size * inv;
            if let Ok(mut node) = ui.nodes.get_mut(slot.art) {
                set_centered_box(&mut node, 0.0, 0.0, sz, sz);
            }
            if let Ok(mut img) = ui.images.get_mut(slot.art) {
                if img.image != img_asset.handle {
                    img.image = img_asset.handle.clone();
                }
                if img.color != tint {
                    img.color = tint;
                }
            }
            if let Ok(mut tf) = ui.transforms.get_mut(slot.art) {
                tf.set_if_neq(UiTransform::from_rotation(Rot2::radians(angle)));
            }
            if let Ok(mut vis) = ui.vis.get_mut(slot.art) {
                vis.set_if_neq(Visibility::Inherited);
            }
            if let Ok(mut vis) = ui.vis.get_mut(slot.glyph_bg) {
                vis.set_if_neq(Visibility::Hidden);
            }
        } else if is_player_arrow && let Some(art_res) = params.art.as_deref() {
            let yaw_rad = icon.yaw.unwrap_or(0.0).to_radians();
            let raw_dir = proj.world_dir_to_screen(Vec2::new(yaw_rad.cos(), yaw_rad.sin()));
            let dir = if raw_dir.length_squared() > 1e-6 {
                raw_dir.normalize()
            } else {
                Vec2::NEG_Y
            };
            let angle = compass_arrow_rotation_rad(dir);
            let sz = size * 1.45 * inv;
            if let Ok(mut node) = ui.nodes.get_mut(slot.art) {
                set_centered_box(&mut node, 0.0, 0.0, sz, sz);
            }
            if let Ok(mut img) = ui.images.get_mut(slot.art) {
                if img.image != art_res.player_arrow {
                    img.image = art_res.player_arrow.clone();
                }
                if img.color != base_color {
                    img.color = base_color;
                }
            }
            if let Ok(mut tf) = ui.transforms.get_mut(slot.art) {
                tf.set_if_neq(UiTransform::from_rotation(Rot2::radians(angle)));
            }
            if let Ok(mut vis) = ui.vis.get_mut(slot.art) {
                vis.set_if_neq(Visibility::Inherited);
            }
            if let Ok(mut vis) = ui.vis.get_mut(slot.glyph_bg) {
                vis.set_if_neq(Visibility::Hidden);
            }
        } else {
            let is_player_dot = matches!(
                icon.kind,
                MapIconKind::LocalPlayer
                    | MapIconKind::Teammate
                    | MapIconKind::FireteamMate
                    | MapIconKind::Disguised
                    | MapIconKind::SpottedEnemy
            );
            let diameter = if is_player_dot { size } else { size * 0.9 } * inv;
            let fill = if is_player_dot {
                base_color
            } else {
                let s = base_color.to_srgba();
                Color::srgba(s.red * 0.85, s.green * 0.85, s.blue * 0.85, s.alpha)
            };
            if let Ok(mut node) = ui.nodes.get_mut(slot.glyph_bg) {
                set_centered_box(&mut node, 0.0, 0.0, diameter, diameter);
                let radius = if icon.medic {
                    BorderRadius::ZERO
                } else {
                    BorderRadius::MAX
                };
                if node.border_radius != radius {
                    node.border_radius = radius;
                }
            }
            if let Ok(mut bg) = ui.bgs.get_mut(slot.glyph_bg) {
                bg.set_if_neq(BackgroundColor(fill));
            }
            if let Ok((mut txt, mut font, _)) = ui.texts.get_mut(slot.glyph_text) {
                let glyph = if icon.medic { "+" } else { icon.kind.glyph() };
                if txt.0 != glyph {
                    txt.0.clear();
                    txt.0.push_str(glyph);
                }
                let scale = if icon.medic { 1.0 } else { 0.55 };
                let font_size = FontSize::Px((size * scale).max(7.0) * inv);
                if font.font_size != font_size {
                    font.font_size = font_size;
                }
            }
            if let Ok(mut vis) = ui.vis.get_mut(slot.glyph_bg) {
                vis.set_if_neq(Visibility::Inherited);
            }
            if let Ok(mut vis) = ui.vis.get_mut(slot.art) {
                vis.set_if_neq(Visibility::Hidden);
            }
        }

        // Outward directional rim-beacon chevron for off-compass primary / urgent objectives.
        let delta = raw_p - centre_local;
        let show_beacon = clamped && highlighted && delta.length() >= 1e-2 && params.art.is_some();
        if let Ok(mut vis) = ui.vis.get_mut(slot.rim_beacon) {
            vis.set_if_neq(visible_if(show_beacon));
        }
        if show_beacon && let Some(art_res) = params.art.as_deref() {
            let dir = delta.normalize();
            let alpha = 0.72 + 0.28 * objective_breathe_alpha(anim_secs, urgent);
            let offset = dir * (size * 0.62 + 2.5) * inv;
            let beacon_sz = 9.0 * inv;
            if let Ok(mut img) = ui.images.get_mut(slot.rim_beacon) {
                if img.image != art_res.rim_chevron {
                    img.image = art_res.rim_chevron.clone();
                }
                let target_color = accent.with_alpha(alpha.clamp(0.0, 1.0));
                if img.color != target_color {
                    img.color = target_color;
                }
            }
            if let Ok(mut tf) = ui.transforms.get_mut(slot.rim_beacon) {
                tf.set_if_neq(UiTransform {
                    translation: Val2::new(Val::Px(offset.x), Val::Px(offset.y)),
                    scale: bevy::math::Vec2::splat(beacon_sz / RIM_BEACON_BASE_SIZE),
                    rotation: Rot2::radians(compass_arrow_rotation_rad(dir)),
                });
            }
        }
    }

    // Park unused pooled icon slots cleanly without mutating `Node::display`.
    for slot in entities_ref.icon_pool.iter().skip(used) {
        if let Ok(mut vis) = ui.vis.get_mut(slot.root) {
            vis.set_if_neq(Visibility::Hidden);
        }
    }

    // Cardinal markers (`N`, `E`, `S`, `W`) around the bezel ring.
    let show_cardinals = style & COMPASS_CARDINAL_POINTS != 0;
    if let Ok(mut vis) = ui.vis.get_mut(entities_ref.cardinals_layer) {
        vis.set_if_neq(visible_if(show_cardinals));
    }
    if show_cardinals {
        let radius = inner.w * 0.5 + (outer.w - inner.w) * 0.25;
        let font_px = vs.px(7.0).max(8.0) * inv;
        let box_w = (font_px * 2.2).max(16.0);
        let box_h = (font_px * 1.5).max(12.0);
        for (idx, &(_, bearing)) in PRIMARY_CARDINALS.iter().enumerate() {
            let dir = screen_dir(compass_screen_angle(bearing, live.yaw, north_up));
            let pos = (centre_local + dir * radius) * inv;
            if let Ok(mut node) = ui.nodes.get_mut(entities_ref.cardinals[idx]) {
                set_origin_box(&mut node, box_w, box_h);
            }
            if let Ok(mut tf) = ui.transforms.get_mut(entities_ref.cardinals[idx]) {
                tf.set_if_neq(UiTransform::from_translation(Val2::new(
                    Val::Px(pos.x - box_w * 0.5),
                    Val::Px(pos.y - box_h * 0.5),
                )));
            }
            if let Ok((_, mut font, _)) = ui.texts.get_mut(entities_ref.cardinal_texts[idx]) {
                let font_size = FontSize::Px(font_px);
                if font.font_size != font_size {
                    font.font_size = font_size;
                }
            }
        }
    }

    // Primary-objective caption below the compass bezel.
    if let Some(obj) = primary.as_ref() {
        let cap = compass_caption_rect(outer, &vs);
        if let Ok(mut vis) = ui.vis.get_mut(entities_ref.caption_root) {
            vis.set_if_neq(Visibility::Inherited);
        }
        if let Ok(mut node) = ui.nodes.get_mut(entities_ref.caption_root) {
            set_box_px(&mut node, cap, inv);
        }
        let urgent = obj.priority == MapIconPriority::Urgent;
        let accent = bevy_priority_accent_color(obj.priority);
        let breathe = objective_breathe_alpha(anim_secs, urgent).clamp(0.0, 1.0);
        let accent_live = BackgroundColor(accent.with_alpha(breathe));
        if let Ok(mut bg) = ui.bgs.get_mut(entities_ref.caption_bar) {
            bg.set_if_neq(accent_live);
        }
        if let Ok(mut bg) = ui.bgs.get_mut(entities_ref.caption_dot) {
            bg.set_if_neq(accent_live);
        }
        if let Ok((mut text, mut font, _)) = ui.texts.get_mut(entities_ref.caption_tab_text) {
            let title = match obj.tag {
                "DEFUSE" => "DEFUSE DYNAMITE",
                "GUARD" => "GUARD DYNAMITE",
                "DYNAMITE" => "PLANT DYNAMITE",
                _ => crate::ui::compass::math::OBJECTIVE_CAPTION_TITLE,
            };
            if text.0 != title {
                text.0.clear();
                text.0.push_str(title);
            }
            let font_size = FontSize::Px(vs.px(4.4).clamp(7.5, 10.0) * inv);
            if font.font_size != font_size {
                font.font_size = font_size;
            }
        }
        let font_px = vs.px(6.6).clamp(9.0, 13.0);
        update_caption_cache(
            caption,
            obj.tag,
            &obj.name,
            obj.distance_units,
            cvar_cache.draw_unit,
            cap.w,
            font_px,
        );
        let name_color = if urgent {
            accent
        } else {
            theme::TEXT_PARCHMENT
        };

        if let Ok((mut txt, mut font, mut col)) = ui.texts.get_mut(entities_ref.caption_name) {
            if txt.0 != caption.label.as_str() {
                txt.0.clone_from(&caption.label);
            }
            let font_size = FontSize::Px(font_px * inv);
            if font.font_size != font_size {
                font.font_size = font_size;
            }
            col.set_if_neq(TextColor(name_color));
        }
        if let Ok((mut txt, mut font, _)) = ui.texts.get_mut(entities_ref.caption_dist) {
            if txt.0 != caption.dist.as_str() {
                txt.0.clone_from(&caption.dist);
            }
            let font_size = FontSize::Px(font_px * inv);
            if font.font_size != font_size {
                font.font_size = font_size;
            }
        }
    } else if let Ok(mut vis) = ui.vis.get_mut(entities_ref.caption_root) {
        vis.set_if_neq(Visibility::Hidden);
    }

    if !new_slots.is_empty()
        && let Some(entities_mut) = entities.as_deref_mut()
    {
        entities_mut.icon_pool.extend(new_slots);
    }
}
