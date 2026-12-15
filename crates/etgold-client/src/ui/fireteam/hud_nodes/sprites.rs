use bevy::image::TRANSPARENT_IMAGE_HANDLE;
use bevy::prelude::*;
use bevy::window::PrimaryWindow;
use etgold_cgame::CGameModule;
use glam::Vec3;

use crate::bridge::ClientGameSession;
use crate::bridge::net_loop::LiveFrame;
use crate::ui::command_map::CommandMapData;
use crate::ui::state::{CvarStore, HudViewModel, UiScreen};
use crate::ui::virtual_screen::VirtualScreen;

use super::super::commands::FireteamUiState;
use super::super::overlay::fireteam_sprite_z_offset;
use super::super::{ET_PLAYER, FireteamTable, MAX_FIRETEAM_MEMBERS, fireteam_of, parse_color};
use super::layout::{FireteamProceduralArt, FireteamSpriteEntities, FireteamSpritesRoot};

/// Projects fireteam teammates' overhead sprites into native `bevy_ui` nodes after camera and
/// transform propagation (zero `bevy_egui` work during gameplay).
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
pub(in crate::ui::fireteam) fn update_fireteam_sprites_system(
    windows: Query<&Window, With<PrimaryWindow>>,
    ui_scale: Option<Res<UiScale>>,
    screen: Res<State<UiScreen>>,
    frame: Res<LiveFrame>,
    session: Res<ClientGameSession>,
    cvars: Res<CvarStore>,
    hud: Option<Res<HudViewModel>>,
    map: Res<CommandMapData>,
    (table, ui_state, art, entities): (
        Res<FireteamTable>,
        Res<FireteamUiState>,
        Option<Res<FireteamProceduralArt>>,
        Option<Res<FireteamSpriteEntities>>,
    ),
    cameras: Query<
        (&Camera, &GlobalTransform),
        (
            With<Camera3d>,
            Without<crate::render::SkyPortalCamera>,
            Without<crate::render::multiview::MultiviewCamera>,
        ),
    >,
    mut slot_q: Query<
        (&mut Node, &mut UiTransform, &mut ImageNode, &mut Visibility),
        Without<FireteamSpritesRoot>,
    >,
    mut root_vis_q: Query<&mut Visibility, With<FireteamSpritesRoot>>,
    mut cached_colors: Local<Option<(u64, Color, Color)>>,
) {
    let Some(entities) = entities.as_deref() else {
        return;
    };
    let state = &session.cgame.state;
    let fireteams = table.fireteams(state);
    let ft = fireteam_of(&fireteams, state.local_client_num);
    let draw_sprites = *screen.get() == UiScreen::InGame
        && frame.active
        && cvars.0.get_i32("cg_fireteamSprites").unwrap_or(1) != 0
        && ft.is_some_and(|f| f.members.len() > 1);

    if !draw_sprites {
        if let Ok(mut vis) = root_vis_q.get_mut(entities.root) {
            vis.set_if_neq(Visibility::Hidden);
        }
        return;
    }

    let Some((camera, cam_tf)) = cameras
        .iter()
        .filter(|(c, _)| c.is_active)
        .min_by_key(|(c, _)| c.order)
    else {
        if let Ok(mut vis) = root_vis_q.get_mut(entities.root) {
            vis.set_if_neq(Visibility::Hidden);
        }
        return;
    };

    if let Ok(mut vis) = root_vis_q.get_mut(entities.root) {
        vis.set_if_neq(Visibility::Visible);
    }

    let generation = cvars.0.generation();
    let (normal, picked) = match *cached_colors {
        Some((g, n, p)) if g == generation => (n, p),
        _ => {
            let n = cvars
                .0
                .get_str("cg_fireteamSpritesColor")
                .and_then(parse_color)
                .unwrap_or([0, 255, 0, 255]);
            let p = cvars
                .0
                .get_str("cg_fireteamSpritesColorSelected")
                .and_then(parse_color)
                .unwrap_or([255, 0, 0, 255]);
            let nc = Color::srgba_u8(n[0], n[1], n[2], n[3]);
            let pc = Color::srgba_u8(p[0], p[1], p[2], p[3]);
            *cached_colors = Some((generation, nc, pc));
            (nc, pc)
        }
    };

    let (win_w, win_h) = windows
        .single()
        .map_or((1920.0, 1080.0), |w| (w.width(), w.height()));
    let inv = 1.0 / ui_scale.as_deref().map_or(1.0, |s| s.0).max(0.01);
    let hud_scale = crate::ui::resolve_hud_scale(&cvars.0, hud.as_deref());
    let vs = VirtualScreen::new(win_w, win_h, hud_scale);
    let ts = (vs.scale / 2.0).clamp(0.6, 2.0);
    let size = 14.0 * ts * inv;

    let sprite_handle = map
        .icons
        .get("sprites/fireteam")
        .map(|img| img.handle.clone())
        .or_else(|| art.as_deref().map(|a| a.diamond.clone()))
        .unwrap_or(TRANSPARENT_IMAGE_HANDLE);

    let members = ft.map_or(&[][..], |f| f.members.as_slice());
    let viewed_client = session.cgame.prediction.predicted_player_state().client_num;
    let mut used = 0_usize;

    for e in session.cgame.interpolated_entities() {
        if used >= MAX_FIRETEAM_MEMBERS {
            break;
        }
        if e.e_type != ET_PLAYER
            || e.number != e.client_num
            || e.client_num == state.local_client_num
            || e.client_num == viewed_client
            || !members.contains(&e.client_num)
        {
            continue;
        }
        let z_offset = fireteam_sprite_z_offset(e.e_flags, e.state.anim_movetype);
        let world = crate::render::coords::et_to_bevy_pos(e.origin + Vec3::new(0.0, 0.0, z_offset));
        let Ok(p) = camera.world_to_viewport(cam_tf, world) else {
            continue;
        };
        let color = if ui_state.selected.contains(&e.client_num) {
            picked
        } else {
            normal
        };
        let slot = entities.slots[used];
        used += 1;
        if let Ok((mut node, mut tf, mut img, mut vis)) = slot_q.get_mut(slot) {
            let zero = Val::Px(0.0);
            let sz = Val::Px(size);
            if node.display != Display::Flex
                || node.left != zero
                || node.top != zero
                || node.width != sz
                || node.height != sz
            {
                node.display = Display::Flex;
                node.left = zero;
                node.top = zero;
                node.width = sz;
                node.height = sz;
            }
            tf.set_if_neq(UiTransform::from_translation(Val2::new(
                Val::Px(p.x * inv - size * 0.5),
                Val::Px(p.y * inv - size * 0.5),
            )));
            if img.image != sprite_handle {
                img.image = sprite_handle.clone();
            }
            if img.color != color {
                img.color = color;
            }
            vis.set_if_neq(Visibility::Inherited);
        }
    }

    for &slot in entities.slots.iter().skip(used) {
        if let Ok((_, _, _, mut vis)) = slot_q.get_mut(slot) {
            vis.set_if_neq(Visibility::Hidden);
        }
    }
}
