//! PIP window images and their `CG_mvWindowOverlay` text / border, plus the merged-client
//! list (`CG_mvOverlayDisplay`), drawn with egui.

use bevy::prelude::*;
use bevy_egui::{EguiContexts, EguiTextureHandle, egui};
use etgold_cgame::multiview::{MV_WSTATE_FIRE, MvRect, MvWindowPhase};
use etgold_cgame::shoutcast::class_tag;
use etgold_cgame::{MvClientInfo, PlayerClass, Team as CgTeam};

use super::{MultiviewViews, now_ms};
use crate::bridge::ClientGameSession;
use crate::bridge::net_loop::LiveFrame;
use crate::ui::theme::quake_colored_layout_job;
use crate::ui::virtual_screen::{HAnchor, VAnchor, VRect, VirtualScreen};

/// Screen rectangle (egui points, relative to the content origin) of a window rect: PIPs keep
/// their distance to the left / bottom edge, the main view fills the screen.
#[must_use]
pub(super) fn window_screen_rect(vs: &VirtualScreen, rect: MvRect, main: bool) -> egui::Rect {
    if main {
        return egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(vs.width, vs.height));
    }
    let r = vs.to_screen(
        VRect::new(rect.x, rect.y, rect.w, rect.h),
        HAnchor::Left,
        VAnchor::Bottom,
    );
    egui::Rect::from_min_size(egui::pos2(r.x, r.y), egui::vec2(r.w, r.h))
}

pub(super) fn class_border(class: PlayerClass) -> egui::Color32 {
    match class {
        PlayerClass::Soldier => egui::Color32::from_rgb(128, 0, 0),
        PlayerClass::Medic => egui::Color32::from_rgb(128, 128, 128),
        PlayerClass::Engineer => egui::Color32::from_rgb(0, 0, 128),
        PlayerClass::FieldOps => egui::Color32::from_rgb(0, 128, 0),
        PlayerClass::CovertOps => egui::Color32::from_rgb(128, 128, 0),
    }
}

/// Selected-window border pulse (`CG_mvWindowOverlay`): `0.5..=1.5` over ~2 s.
#[must_use]
pub(super) fn border_pulse(ms: i64) -> f32 {
    let mut t = (ms & 0x07FF) as f32;
    if t > 1024.0 {
        t = 2047.0 - t;
    }
    t / 1137.38 + 0.5
}

pub(super) fn pulse_color(base: egui::Color32, scale: f32) -> egui::Color32 {
    let f = |c: u8| {
        let c = f32::from(c) / 255.0;
        let v = if scale <= 1.0 {
            c * scale
        } else {
            (c + scale - 1.0).min(1.0)
        };
        (v * 255.0) as u8
    };
    egui::Color32::from_rgb(f(base.r()), f(base.g()), f(base.b()))
}

/// Text lines of a PIP overlay: `(bottom-left name, class, health, ammo, extra lines)`.
#[must_use]
pub(super) fn window_overlay_lines(
    info: &MvClientInfo,
    class: PlayerClass,
    blink: bool,
) -> (String, String, Vec<String>) {
    let health = if info.health > 0 {
        format!("^7{}", info.health)
    } else if blink {
        "^7*^10".to_owned()
    } else {
        "^1*^70".to_owned()
    };
    let left = format!("{} {health}", class_tag(class));
    let ammo = format!("{}^1/^7{}", info.ammoclip, info.ammo);
    let mut extra = Vec::new();
    if info.sprint_time >= 0 {
        extra.push(format!("^2S^7{}%", info.sprint_time));
    }
    if info.charge_time >= 0 {
        extra.push(format!("^1C^7{}%", info.charge_time));
    }
    if info.hint_time >= 0 {
        extra.push(format!("^3W:^7{}%", info.hint_time));
    }
    (left, ammo, extra)
}

/// Draws PIP images with their overlays and the merged-client list (`CG_mvOverlayDisplay`).
pub(super) fn render_multiview_overlay_system(
    mut contexts: EguiContexts,
    frame: Res<LiveFrame>,
    session: Res<ClientGameSession>,
    time: Res<Time<Real>>,
    mut views: ResMut<MultiviewViews>,
) {
    if !frame.active || !views.state.is_active() {
        return;
    }
    for t in views.targets.values_mut() {
        if t.texture.is_none() {
            // Weak: removing the image asset also frees the egui texture slot.
            t.texture = Some(contexts.add_image(EguiTextureHandle::Weak(t.image.id())));
        }
    }
    let Ok(ctx) = contexts.ctx_mut() else {
        return;
    };
    let now = now_ms(&time);
    let content = ctx.content_rect();
    let vs = VirtualScreen::new(content.width(), content.height(), 1.0);
    let painter = ctx.layer_painter(egui::LayerId::new(
        egui::Order::Background,
        egui::Id::new("etgold_multiview"),
    ));
    let state = &session.cgame.state;
    let ps = session.cgame.interpolator.snap().map(|s| &s.player_state);
    let font = egui::FontId::proportional(vs.px(9.0).max(8.0));
    let blink = now % 500 > 250;
    let text = |pos: egui::Pos2, align: egui::Align2, s: &str| {
        let galley = ctx.fonts_mut(|f| {
            f.layout_job(quake_colored_layout_job(
                s,
                font.clone(),
                egui::Color32::WHITE,
            ))
        });
        let rect = align.anchor_size(pos, galley.size());
        painter.galley(rect.min, galley, egui::Color32::WHITE);
    };

    for w in views.state.layout(now, vs.virtual_width) {
        if w.main || w.rect.w < 1.0 {
            continue;
        }
        let rect = window_screen_rect(&vs, w.rect, false).translate(content.min.to_vec2());
        if let Some(tex) = views.targets.get(&w.pid).and_then(|t| t.texture) {
            painter.image(
                tex,
                rect,
                egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                egui::Color32::WHITE,
            );
        } else {
            painter.rect_filled(rect, 0.0, egui::Color32::BLACK);
        }
        let player = state.players.get(&w.pid);
        let class = player.map_or(PlayerClass::Soldier, |p| p.class);
        let border = class_border(class);
        let border = if w.active && w.phase == MvWindowPhase::Open {
            pulse_color(border, border_pulse(now))
        } else {
            border
        };
        painter.rect_stroke(
            rect.expand(1.0),
            0.0,
            egui::Stroke::new(2.0, border),
            egui::StrokeKind::Outside,
        );
        if w.scale < 0.99 {
            continue;
        }
        let info = ps
            .and_then(|ps| MvClientInfo::decode(ps, w.pid))
            .unwrap_or_default();
        let (left, ammo, extra) = window_overlay_lines(&info, class, blink);
        let line = font.size * 1.1;
        let name = player.map_or_else(|| format!("#{}", w.pid), |p| p.name.clone());
        text(
            rect.left_bottom() + egui::vec2(2.0, -line * 2.0),
            egui::Align2::LEFT_BOTTOM,
            &name,
        );
        text(
            rect.left_bottom() + egui::vec2(2.0, -1.0),
            egui::Align2::LEFT_BOTTOM,
            &left,
        );
        let ammo_color = match info.weapon_state {
            MV_WSTATE_FIRE => "^1",
            1 | 3 => "^3",
            _ => "",
        };
        text(
            rect.right_bottom() + egui::vec2(-2.0, -1.0),
            egui::Align2::RIGHT_BOTTOM,
            &format!("{ammo_color}{ammo}"),
        );
        for (i, l) in extra.iter().enumerate() {
            text(
                rect.right_bottom() + egui::vec2(-2.0, -line * (i as f32 + 2.0)),
                egui::Align2::RIGHT_BOTTOM,
                l,
            );
        }
    }

    // CG_mvOverlayDisplay: merged clients per team, `*` marks the main view.
    let right = content.min.x + vs.px(vs.virtual_width - 6.0);
    let top = content.min.y + vs.px(8.0);
    let col = vs.px(32.0);
    let row = font.size * 1.6;
    for (ti, team) in [CgTeam::Axis, CgTeam::Allies].into_iter().enumerate() {
        let x = right - col * (1 - ti) as f32;
        let mut y = top + row;
        for pid in views.state.merged_clients() {
            let Some(p) = state.players.get(&pid).filter(|p| p.team == team) else {
                continue;
            };
            let windowed = views.state.window(pid).is_some();
            let main = views.state.main_pid() == Some(pid);
            let tag = class_tag(p.class);
            let label = format!(
                "{}{}{pid:2}",
                if windowed { &tag[..2] } else { "^9" },
                if main { "*" } else { "" }
            );
            text(egui::pos2(x, y), egui::Align2::RIGHT_TOP, &label);
            y += row;
        }
    }
}
