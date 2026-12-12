//! Per-frame HUD readouts: text labels, vital bars, panels and dynamic icons.

use bevy::prelude::*;

use crate::i18n::{catalog_generation, tr_fmt, tr_shared};
use crate::ui::state::{
    ChatChannel, CvarStore, HudViewModel, PlayerClass, Team, UiOverlays, UiScreen,
};
use crate::ui::theme::{self, HUD_BORDER};
use crate::ui::vfs_assets::{
    UiVfsImages, VfsFallback, VfsImageSlot, class_icon_path, crosshair_path, rank_icon_path,
    stock_weapon_icon_fallback, weapon_icon_path,
};
use crate::ui::virtual_screen::VRect;

use super::{
    HudBarRole, HudBitmapLabel, HudDynamicIcon, HudPanelRole, HudPortraitFrame, HudTextRole,
    HudVitalsGroup, layout, rgba, visible_if,
};

/// `mm:ss` clock.
#[must_use]
pub fn format_clock(secs: u32) -> String {
    format!("{:02}:{:02}", secs / 60, secs % 60)
}

/// Round clock: time remaining when a limit is set, elapsed time otherwise.
#[must_use]
pub fn round_clock_secs(elapsed: u32, limit: u32) -> u32 {
    if limit > 0 {
        limit.saturating_sub(elapsed)
    } else {
        elapsed
    }
}

/// `ET_HealthColor`-style bar colour: white when healthy, through yellow, to red.
#[must_use]
pub fn health_bar_color(frac: f32) -> Color {
    let f = frac.clamp(0.0, 1.0);
    if f >= 0.5 {
        let t = (f - 0.5) * 2.0;
        Color::srgba(1.0, 1.0, t, 0.6)
    } else {
        let t = f * 2.0;
        Color::srgba(1.0, t, 0.0, 0.6)
    }
}

fn lerp_color(empty: Color, full: Color, frac: f32) -> Color {
    let a = empty.to_srgba();
    let b = full.to_srgba();
    let t = frac.clamp(0.0, 1.0);
    Color::srgba(
        a.red + (b.red - a.red) * t,
        a.green + (b.green - a.green) * t,
        a.blue + (b.blue - a.blue) * t,
        a.alpha + (b.alpha - a.alpha) * t,
    )
}

const fn team_color_code(team: Team) -> char {
    match team {
        Team::Axis => '1',
        Team::Allies => '5',
        Team::Spectator => '9',
    }
}

/// Text for a HUD readout role (`None` = leave unchanged).
pub(super) fn role_text(
    role: HudTextRole,
    hud: &HudViewModel,
    overlays: &UiOverlays,
) -> Option<String> {
    Some(match role {
        HudTextRole::Timer => {
            format_clock(round_clock_secs(hud.round_time_secs, hud.round_limit_secs))
        }
        HudTextRole::Reinforce => hud.reinforce_secs.to_string(),
        HudTextRole::Health => format!("{} HP", hud.health.max(0)),
        HudTextRole::ClassBadge => hud.player_class.short_code().to_owned(),
        HudTextRole::Xp => format!("{} XP", hud.xp),
        HudTextRole::Weapon => hud.weapon_name.to_ascii_uppercase(),
        HudTextRole::Ammo => {
            if hud.ammo_akimbo >= 0 {
                format!(
                    "{}:{}/{}",
                    hud.ammo_akimbo,
                    hud.ammo_clip.max(0),
                    hud.ammo_reserve.max(0)
                )
            } else if hud.ammo_clip < 0
                || (hud.ammo_clip == 0 && hud.ammo_reserve == 0 && hud.weapon_name.is_empty())
            {
                String::new()
            } else if hud.ammo_reserve < 0 {
                hud.ammo_clip.to_string()
            } else {
                format!("{}/{}", hud.ammo_clip, hud.ammo_reserve)
            }
        }
        // Plain text nodes: drop `^N` colour codes rather than printing them raw.
        HudTextRole::CenterPrint => etgold_cvar::strip_colors(hud.center_print.as_deref()?),
        HudTextRole::Vote => {
            let vote = hud.active_vote.as_ref()?;
            let status_owned = match vote.local_voted {
                Some(true) => Some(tr_shared(" (voted YES)")),
                Some(false) => Some(tr_shared(" (voted NO)")),
                None => None,
            };
            let status = status_owned.as_deref().unwrap_or("");
            let secs = format!("{:.0}", vote.time_left_secs.max(0.0));
            let desc = etgold_cvar::strip_colors(&vote.description);
            let yes = vote.yes_votes.to_string();
            let no = vote.no_votes.to_string();
            tr_fmt(
                "VOTE(%s): %s\nYes(F1): %s, No(F2): %s%s",
                &[&secs, &desc, &yes, &no, status],
            )
        }
        HudTextRole::ChatInput => {
            if !overlays.show_chat_input {
                return None;
            }
            let channel = tr_shared(overlays.chat_channel.label());
            format!(
                "{}: {}",
                channel,
                crate::ui::chat::draft_with_cursor(&hud.chat_draft, hud.chat_cursor)
            )
        }
    })
}

/// Text for a glyph-font readout (timer merges reinforcement + clock with colour codes).
fn bitmap_role_text(
    role: HudTextRole,
    hud: &HudViewModel,
    overlays: &UiOverlays,
) -> Option<String> {
    match role {
        HudTextRole::Timer => Some(format!(
            "^{}{} ^7{}",
            team_color_code(hud.team),
            hud.reinforce_secs,
            format_clock(round_clock_secs(hud.round_time_secs, hud.round_limit_secs))
        )),
        other => role_text(other, hud, overlays),
    }
}

#[derive(Default)]
pub struct HudMetricsCache {
    initialized: bool,
    catalog_gen: u64,
    round_clock: u32,
    reinforce_secs: u32,
    team: Team,
    health: i32,
    max_health: i32,
    player_class: PlayerClass,
    xp: i32,
    weapon_name: String,
    ammo_clip: i32,
    ammo_reserve: i32,
    ammo_akimbo: i32,
    center_print: Option<String>,
    chat_draft: String,
    chat_cursor: usize,
    show_chat_input: bool,
    chat_channel: ChatChannel,
    vote_pad: Option<crate::input::ControllerGlyphStyle>,
    vote_key: Option<(u32, u32, u32, Option<bool>, String)>,
}

/// Decays the hitmarker, centre-print, kill-feed and chat timers by `dt`; returns whether a
/// visible entry expired (centre print cleared, kill-feed / chat lines dropped).
pub fn decay_hud_timers(hud: &mut HudViewModel, dt: f32) -> bool {
    let mut expired = false;
    if hud.crosshair.hitmarker_alpha > 0.0 {
        hud.crosshair.hitmarker_alpha = (hud.crosshair.hitmarker_alpha - dt * 3.5).max(0.0);
    }
    if hud.center_print_ttl > 0.0 {
        hud.center_print_ttl = (hud.center_print_ttl - dt).max(0.0);
        if hud.center_print_ttl == 0.0 {
            expired |= hud.center_print.take().is_some();
        }
    }
    if !hud.kill_feed.is_empty() {
        let before = hud.kill_feed.len();
        for entry in &mut hud.kill_feed {
            entry.ttl_secs -= dt;
        }
        hud.kill_feed.retain(|e| e.ttl_secs > 0.0);
        expired |= hud.kill_feed.len() != before;
    }
    if !hud.chat_log.is_empty() {
        let before = hud.chat_log.len();
        for entry in &mut hud.chat_log {
            entry.ttl_secs -= dt;
        }
        hud.chat_log.retain(|e| e.ttl_secs > 0.0);
        expired |= hud.chat_log.len() != before;
    }
    expired
}

/// Decays transient HUD timers and updates HUD text labels, bars, rank pips, and panels.
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
pub fn update_hud_metrics_system(
    hints: crate::ui::controller_nav::PadHints,
    time: Res<Time>,
    screen: Option<Res<State<UiScreen>>>,
    overlays: Res<UiOverlays>,
    cvars: Option<Res<CvarStore>>,
    mut synced_cvars: Local<bool>,
    mut cache: Local<HudMetricsCache>,
    mut hud: ResMut<HudViewModel>,
    mut texts: Query<(&HudTextRole, &mut Text, &mut TextColor)>,
    mut labels: Query<&mut HudBitmapLabel>,
    extras: Option<Res<crate::ui::hud_extras::HudExtrasState>>,
    mut bars: Query<(&HudBarRole, &mut Node, &mut BackgroundColor)>,
    mut panels: Query<(&HudPanelRole, &mut Visibility), Without<HudVitalsGroup>>,
    mut vitals: Query<&mut Visibility, (With<HudVitalsGroup>, Without<HudPanelRole>)>,
) {
    if let Some(cvars) = cvars
        && (!*synced_cvars || cvars.is_changed())
    {
        *synced_cvars = true;
        if let Some(scale) = cvars.0.get_f32("cg_hudScale").filter(|v| v.is_finite()) {
            let clamped = scale.clamp(0.5, 2.0);
            if (hud.hud_scale - clamped).abs() > 1e-4 {
                hud.hud_scale = clamped;
            }
        }
    }

    if screen.is_some_and(|s| *s.get() != UiScreen::InGame) {
        return;
    }

    // Timers decay every frame without flagging the view-model; only visible transitions
    // (an entry expiring, the centre print clearing) mark it changed so the
    // `hud.is_changed()` early-outs below and in the crosshair / feed systems stay effective.
    if decay_hud_timers(hud.bypass_change_detection(), time.delta_secs()) {
        hud.set_changed();
    }

    let catalog_gen = catalog_generation();
    let lang_changed = cache.catalog_gen != catalog_gen;
    if cache.initialized
        && !lang_changed
        && !hud.is_changed()
        && !overlays.is_changed()
        && !extras.as_ref().is_some_and(|e| e.is_changed())
    {
        return;
    }

    for mut vis in &mut vitals {
        vis.set_if_neq(visible_if(!hud.feedback.free_spectating));
    }

    let round_clock = round_clock_secs(hud.round_time_secs, hud.round_limit_secs);
    let vote_secs = |v: &crate::ui::state::ActiveVote| v.time_left_secs.max(0.0).round() as u32;
    let first = !cache.initialized;
    let timer_changed = first || cache.round_clock != round_clock;
    let reinforce_changed = first || cache.reinforce_secs != hud.reinforce_secs;
    let team_changed = first || cache.team != hud.team;
    let health_changed = first || cache.health != hud.health || cache.max_health != hud.max_health;
    let class_changed = first || cache.player_class != hud.player_class;
    let xp_changed = first || cache.xp != hud.xp;
    let weapon_changed = first || cache.weapon_name != hud.weapon_name;
    let ammo_changed = first
        || weapon_changed
        || cache.ammo_clip != hud.ammo_clip
        || cache.ammo_reserve != hud.ammo_reserve
        || cache.ammo_akimbo != hud.ammo_akimbo;
    let center_changed = first || cache.center_print != hud.center_print;
    // Compared field by field so the description is only cloned when the vote text changes.
    let vote_pad = hints.style();
    let vote_changed = first
        || cache.vote_pad != vote_pad
        || lang_changed
        || match (&cache.vote_key, hud.active_vote.as_ref()) {
            (None, None) => false,
            (Some((secs, yes, no, voted, desc)), Some(v)) => {
                *secs != vote_secs(v)
                    || *yes != v.yes_votes
                    || *no != v.no_votes
                    || *voted != v.local_voted
                    || *desc != v.description
            }
            _ => true,
        };
    let chat_input_changed = first
        || lang_changed
        || cache.show_chat_input != overlays.show_chat_input
        || cache.chat_channel != overlays.chat_channel
        || cache.chat_draft != hud.chat_draft
        || cache.chat_cursor != hud.chat_cursor;

    let role_dirty = |role: HudTextRole, bitmap: bool| match role {
        HudTextRole::Timer => timer_changed || (bitmap && (reinforce_changed || team_changed)),
        HudTextRole::Reinforce => reinforce_changed,
        HudTextRole::Health => health_changed,
        HudTextRole::ClassBadge => class_changed,
        HudTextRole::Xp => xp_changed,
        HudTextRole::Weapon => weapon_changed,
        HudTextRole::Ammo => ammo_changed,
        HudTextRole::CenterPrint => center_changed,
        HudTextRole::Vote => vote_changed,
        HudTextRole::ChatInput => chat_input_changed,
    };

    let formatted = |role, bitmap| {
        if role == HudTextRole::Vote
            && let Some(style) = vote_pad
        {
            let vote = hud.active_vote.as_ref()?;
            if vote.local_voted.is_none() {
                let secs = vote_secs(vote).to_string();
                let desc = etgold_cvar::strip_colors(&vote.description);
                return Some(tr_fmt(
                    "VOTE(%s): %s\nYes: %s, No: %s   [%s] Vote",
                    &[
                        &secs,
                        &desc,
                        &vote.yes_votes.to_string(),
                        &vote.no_votes.to_string(),
                        style.short_label(crate::input::PadKey::Start),
                    ],
                ));
            }
        }
        if bitmap {
            bitmap_role_text(role, &hud, &overlays)
        } else {
            role_text(role, &hud, &overlays)
        }
    };
    let team_color = match hud.team {
        Team::Axis => theme::ACCENT_CRIMSON,
        Team::Allies => theme::ACCENT_ALLIES,
        Team::Spectator => theme::TEXT_MUTED,
    };

    for (role, mut text, mut color) in &mut texts {
        if role_dirty(*role, false)
            && let Some(value) = formatted(*role, false)
            && text.0 != value
        {
            text.0 = value;
        }
        match role {
            HudTextRole::ClassBadge | HudTextRole::Reinforce => {
                if color.0 != team_color {
                    color.0 = team_color;
                }
            }
            HudTextRole::Health => {
                let low = hud.health <= hud.max_health.max(1) / 4;
                let target = if low {
                    theme::ACCENT_CRIMSON
                } else {
                    theme::TEXT_PARCHMENT
                };
                if color.0 != target {
                    color.0 = target;
                }
            }
            _ => {}
        }
    }

    for mut label in &mut labels {
        if role_dirty(label.role, true)
            && let Some(value) = formatted(label.role, true)
            && label.text != value
        {
            label.text = value;
        }
    }

    cache.vote_pad = vote_pad;
    cache.initialized = true;
    cache.catalog_gen = catalog_gen;
    cache.round_clock = round_clock;
    cache.reinforce_secs = hud.reinforce_secs;
    cache.team = hud.team;
    cache.health = hud.health;
    cache.max_health = hud.max_health;
    cache.player_class = hud.player_class;
    cache.xp = hud.xp;
    if weapon_changed {
        cache.weapon_name.clone_from(&hud.weapon_name);
    }
    cache.ammo_clip = hud.ammo_clip;
    cache.ammo_reserve = hud.ammo_reserve;
    cache.ammo_akimbo = hud.ammo_akimbo;
    if center_changed {
        cache.center_print.clone_from(&hud.center_print);
    }
    if chat_input_changed {
        cache.chat_draft.clone_from(&hud.chat_draft);
        cache.chat_cursor = hud.chat_cursor;
        cache.show_chat_input = overlays.show_chat_input;
        cache.chat_channel = overlays.chat_channel;
    }
    if vote_changed {
        cache.vote_key = hud.active_vote.as_ref().map(|v| {
            (
                vote_secs(v),
                v.yes_votes,
                v.no_votes,
                v.local_voted,
                v.description.clone(),
            )
        });
    }

    let hp_frac = (hud.health as f32 / hud.max_health.max(1) as f32).clamp(0.0, 1.0);
    for (role, mut node, mut bg) in &mut bars {
        let (frac, color, vertical) = match role {
            HudBarRole::Health => (hp_frac, health_bar_color(hp_frac), true),
            HudBarRole::Stamina => (
                hud.stamina,
                lerp_color(
                    Color::srgba(1.0, 0.0, 0.1, 0.5),
                    Color::srgba(0.0, 1.0, 0.1, 0.5),
                    hud.stamina,
                ),
                true,
            ),
            // `CG_DrawWeapRecharge`: the followed player's charge, red below the ability cost.
            HudBarRole::Charge => match extras.as_deref().filter(|e| e.player_hud) {
                Some(e) => (
                    e.charge.fraction,
                    rgba(crate::ui::hud_extras::charge_bar_color(&e.charge)),
                    true,
                ),
                None => (
                    hud.charge_fraction,
                    lerp_color(
                        Color::srgba(1.0, 1.0, 0.1, 0.25),
                        Color::srgba(1.0, 1.0, 1.0, 0.75),
                        hud.charge_fraction,
                    ),
                    true,
                ),
            },
            HudBarRole::Overheat => (
                hud.weapon_heat,
                lerp_color(
                    Color::srgba(1.0, 1.0, 0.0, 0.3),
                    Color::srgba(1.0, 0.0, 0.0, 0.7),
                    hud.weapon_heat,
                ),
                false,
            ),
        };
        let pct = Val::Percent(frac.clamp(0.0, 1.0) * 100.0);
        if vertical {
            if node.height != pct {
                node.height = pct;
            }
        } else if node.width != pct {
            node.width = pct;
        }
        if bg.0 != color {
            bg.0 = color;
        }
    }

    for (panel, mut vis) in &mut panels {
        let show = match panel {
            HudPanelRole::Vote => hud.active_vote.is_some(),
            HudPanelRole::CenterPrint => hud.center_print.is_some(),
            HudPanelRole::ChatInput => overlays.show_chat_input,
            HudPanelRole::Overheat => hud.weapon_heat > 0.001,
        };
        vis.set_if_neq(visible_if(show));
    }
}

/// Resolves the VFS weapon icon path, falling back from an ET:Legacy-only icon (Browning,
/// Bazooka, Granatwerfer, MP 34) to its stock W:ET counterpart on vanilla 2.60b installs that
/// lack it.
fn resolved_weapon_icon_path(
    weapon_name: &str,
    ui_images: Option<&UiVfsImages>,
) -> Option<&'static str> {
    let path = weapon_icon_path(weapon_name)?;
    if let Some(stock) = stock_weapon_icon_fallback(path)
        && let Some(imgs) = ui_images
        && !imgs.contains(path)
        && imgs.contains(stock)
    {
        return Some(stock);
    }
    Some(path)
}

/// VFS path for a dynamic HUD icon.
pub(super) fn dynamic_icon_path(
    icon: HudDynamicIcon,
    hud: &HudViewModel,
    draw_crosshair: i32,
    ui_images: Option<&UiVfsImages>,
) -> String {
    let crosshair = || {
        if hud.crosshair.visible {
            crosshair_path(draw_crosshair)
        } else {
            None
        }
    };
    match icon {
        HudDynamicIcon::Weapon => resolved_weapon_icon_path(&hud.weapon_name, ui_images)
            .unwrap_or_default()
            .to_owned(),
        HudDynamicIcon::Class => {
            if hud.team == Team::Spectator {
                String::new()
            } else {
                class_icon_path(hud.player_class).to_owned()
            }
        }
        HudDynamicIcon::Rank => rank_icon_path(hud.rank).unwrap_or_default(),
        HudDynamicIcon::Crosshair => crosshair().unwrap_or_default(),
        HudDynamicIcon::CrosshairAlt => crosshair().map(|p| format!("{p}_alt")).unwrap_or_default(),
    }
}

/// Computes `(width_pct, height_pct)` inside `slot` so an image of `natural` pixels preserves its
/// natural aspect ratio without stretching (e.g. square/vertical tool icons inside the 60x32
/// weapon slot).
#[must_use]
pub fn fit_icon_percent(natural: UVec2, slot: VRect) -> (f32, f32) {
    if natural.x == 0 || natural.y == 0 || slot.w <= 0.0 || slot.h <= 0.0 {
        return (100.0, 100.0);
    }
    let img_aspect = natural.x as f32 / natural.y as f32;
    let box_aspect = slot.w / slot.h;
    if img_aspect >= box_aspect {
        (100.0, ((box_aspect / img_aspect) * 100.0).clamp(1.0, 100.0))
    } else {
        (((img_aspect / box_aspect) * 100.0).clamp(1.0, 100.0), 100.0)
    }
}

/// Updates dynamic icon paths, aspect-preserving weapon icon sizing, and portrait border.
#[allow(clippy::type_complexity, clippy::too_many_arguments)]
pub fn update_hud_decor_system(
    screen: Option<Res<State<UiScreen>>>,
    hud: Res<HudViewModel>,
    cvars: Res<CvarStore>,
    ui_images: Option<Res<UiVfsImages>>,
    mut last: Local<Option<(String, Team, PlayerClass, u8, bool, i32, Option<UVec2>)>>,
    mut icons: Query<(
        &HudDynamicIcon,
        Option<&mut VfsImageSlot>,
        Option<&mut VfsFallback>,
        Option<&mut Node>,
    )>,
    mut frames: Query<&mut BorderColor, With<HudPortraitFrame>>,
) {
    if screen.is_some_and(|s| *s.get() != UiScreen::InGame) {
        return;
    }
    let draw_crosshair = cvars.0.get_i32("cg_drawCrosshair").unwrap_or(0);
    let weapon_img_size = resolved_weapon_icon_path(&hud.weapon_name, ui_images.as_deref())
        .and_then(|p| ui_images.as_deref().and_then(|imgs| imgs.get(p)))
        .map(|img| img.size);
    if let Some((w, t, c, r, v, d, sz)) = last.as_ref()
        && *w == hud.weapon_name
        && *t == hud.team
        && *c == hud.player_class
        && *r == hud.rank
        && *v == hud.crosshair.visible
        && *d == draw_crosshair
        && *sz == weapon_img_size
    {
        return;
    }
    *last = Some((
        hud.weapon_name.clone(),
        hud.team,
        hud.player_class,
        hud.rank,
        hud.crosshair.visible,
        draw_crosshair,
        weapon_img_size,
    ));

    for (icon, slot, fallback, node) in &mut icons {
        let path = dynamic_icon_path(*icon, &hud, draw_crosshair, ui_images.as_deref());
        if let Some(mut slot) = slot {
            if slot.path != path {
                slot.path.clone_from(&path);
            }
            if *icon == HudDynamicIcon::Weapon
                && let Some(mut node) = node
            {
                let (w_pct, h_pct) = weapon_img_size.map_or((100.0, 100.0), |sz| {
                    fit_icon_percent(sz, layout::WEAPON_ICON)
                });
                node.width = Val::Percent(w_pct);
                node.height = Val::Percent(h_pct);
            }
        }
        if let Some(mut fallback) = fallback
            && fallback.path != path
        {
            fallback.path = path;
        }
    }

    for mut border in &mut frames {
        if border.top != Color::NONE && border.top != HUD_BORDER {
            border.set_all(HUD_BORDER);
        }
    }
}
