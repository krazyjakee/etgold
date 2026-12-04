//! Popup message stack (ET:Legacy `cg_popupmessages.c`, `CG_Obituary`):
//!
//! * `popupmessages`: `cpm` / objective lines and obituaries (vanilla sentences per
//!   `MeansOfDeath`, or `attacker [weapon icon] victim` with `POPUP_WEAPON_ICON`), filtered by
//!   the `POPUP_FILTER_*` bits of `cg_popupFilter`, with stay / fade timing,
//! * `pmitemsbig`: rank / skill level-up popups shown one at a time with their sound,
//! * `xpgain`: XP gain stack that adds up repeated reasons (`CG_AddPMItemXP`).
//!
//! The bridge queues requests in [`HudFeedback`](crate::ui::state::HudFeedback); this module
//! owns timing and rendering. Missing VFS art just leaves the icon slot empty.

use std::collections::VecDeque;
use std::sync::Arc;

use bevy::prelude::*;
use etgold_cgame::MeansOfDeath;
use etgold_cvar::CvarFlags;

use crate::audio::{AudioBus, PlaySoundEvent};
use crate::render::MapVfsResource;
use crate::ui::hud::{HudAnchor, HudRoot, HudSized, layout, spawn_quake_text};
use crate::ui::hud_layout::HudComponentTag;
use crate::ui::state::{
    BigPopupKind, BigPopupRequest, CvarStore, HudViewModel, ObituaryInfo, PopupKind, PopupRequest,
    UiScreen, XpGainRequest,
};
use crate::ui::vfs_assets::{UiVfsImages, ensure_ui_image, vfs_image_bundle};
use crate::ui::virtual_screen::{VRect, et_textscale_to_virtual_px};

mod feed;

use feed::*;

/// `POPUP_FILTER_CONNECT`.
pub const POPUP_FILTER_CONNECT: i32 = 1 << 0;
/// `POPUP_FILTER_TEAMJOIN`.
pub const POPUP_FILTER_TEAMJOIN: i32 = 1 << 1;
/// `POPUP_FILTER_MISSION`.
pub const POPUP_FILTER_MISSION: i32 = 1 << 2;
/// `POPUP_FILTER_PICKUP`.
pub const POPUP_FILTER_PICKUP: i32 = 1 << 3;
/// `POPUP_FILTER_DEATH`.
pub const POPUP_FILTER_DEATH: i32 = 1 << 4;
/// `POPUP_FILTER_ECHO` (`PM_MESSAGE`).
pub const POPUP_FILTER_ECHO: i32 = 1 << 5;
/// `POPUP_WEAPON_ICON`.
pub const POPUP_WEAPON_ICON: i32 = 1 << 6;
/// `POPUP_SWAP_VICTIM_KILLER`.
pub const POPUP_SWAP_VICTIM_KILLER: i32 = 1 << 8;
/// `POPUP_SCROLL_DOWN`.
pub const POPUP_SCROLL_DOWN: i32 = 1 << 10;
/// `POPUP_FILTER_ANNOUNCE`.
pub const POPUP_FILTER_ANNOUNCE: i32 = 1 << 11;
/// `POPUP_FILTER_ENEMY`.
pub const POPUP_FILTER_ENEMY: i32 = 1 << 12;
/// `POPUP_FILTER_OWN_TEAM`.
pub const POPUP_FILTER_OWN_TEAM: i32 = 1 << 13;
/// `POPUP_FILTER_SELF`.
pub const POPUP_FILTER_SELF: i32 = 1 << 14;
/// `POPUP_FILTER_SUICIDE`.
pub const POPUP_FILTER_SUICIDE: i32 = 1 << 15;
/// `POPUP_BIG_FILTER_SKILL`.
pub const POPUP_BIG_FILTER_SKILL: i32 = 1 << 0;
/// `POPUP_BIG_FILTER_RANK`.
pub const POPUP_BIG_FILTER_RANK: i32 = 1 << 1;
/// `POPUP_XPGAIN_SCROLL_DOWN`.
pub const POPUP_XPGAIN_SCROLL_DOWN: i32 = 1 << 0;
/// `POPUP_XPGAIN_NO_REASON`.
pub const POPUP_XPGAIN_NO_REASON: i32 = 1 << 1;
/// `POPUP_XPGAIN_NO_STACK`.
pub const POPUP_XPGAIN_NO_STACK: i32 = 1 << 2;
/// `POPUP_XPGAIN_NO_XP_ADD_UP`.
pub const POPUP_XPGAIN_NO_XP_ADD_UP: i32 = 1 << 3;

/// `NUM_PM_STACK_ITEMS`.
const MAX_POPUPS: usize = 32;
/// Rows drawn by the `popupmessages` component (96 units / ~line height).
const VISIBLE_POPUPS: usize = 6;
/// Rows drawn by the `xpgain` component.
const VISIBLE_XP: usize = 4;
const TS_POPUP: f32 = 0.22;

/// `pmitemsbig`.
const BIG_RECT: VRect = VRect::new(347.0, 292.0, 290.0, 57.0);
/// `xpgain`.
const XP_RECT: VRect = VRect::new(400.0, 235.0, 178.0, 53.0);

/// Extra stock art used by the popups, crosshair bar and damage feedback (loaded from the VFS
/// next to [`crate::ui::vfs_assets::UI_VFS_IMAGE_PATHS`]).
pub const EXTRA_HUD_IMAGES: &[&str] = &[
    "gfx/hud/pm_death_crack",
    "gfx/hud/pm_slime",
    "gfx/hud/pm_lava",
    "gfx/hud/pm_crush",
    "gfx/hud/pm_falldown",
    "gfx/hud/pm_shove",
    "gfx/hud/pm_radiogreendot",
    "gfx/limbo/pm_dynamite",
    "gfx/limbo/ic_battlesense",
    "gfx/limbo/ic_lightweap",
    "sprites/objective",
];

/// Popup stack state.
#[derive(Resource, Debug, Default)]
pub struct PopupState {
    /// `popupmessages`.
    pub stack: Feed<PopupLine>,
    /// `pmitemsbig`.
    pub big: BigLane,
    /// `xpgain`.
    pub xp: Feed<XpItem>,
}

#[derive(Component)]
struct PopupStackRoot;
#[derive(Component)]
struct BigPopupRoot;
#[derive(Component)]
struct XpGainRoot;

/// Popup messages, big popups and XP gains.
pub struct PopupsPlugin;

impl Plugin for PopupsPlugin {
    fn build(&self, app: &mut App) {
        if let Some(mut cvars) = app.world_mut().get_resource_mut::<CvarStore>() {
            register_popup_cvars(&mut cvars);
        }
        app.init_resource::<PopupState>()
            .add_systems(
                Startup,
                spawn_popup_roots_system.after(crate::ui::hud::spawn_hud_system),
            )
            .add_systems(
                Update,
                (
                    load_extra_hud_images_system
                        .after(crate::ui::vfs_assets::load_ui_vfs_assets_system)
                        .before(crate::ui::vfs_assets::apply_vfs_image_slots_system),
                    update_popups_system
                        .before(crate::ui::hud::layout_hud_system)
                        .before(crate::ui::vfs_assets::apply_vfs_image_slots_system),
                ),
            );
    }
}

/// `cg_popupFilter`, `cg_popupTime` / `StayTime` / `FadeTime`, `cg_popupBigFilter`,
/// `cg_popupXPGainFilter` and `cg_popupXPGain*Time` (ET:Legacy component styles exposed as
/// cvars; defaults from `CG_setDefaultHudValues`, plus `POPUP_WEAPON_ICON`).
pub fn register_popup_cvars(cvars: &mut CvarStore) {
    let reg = &mut cvars.0;
    let _ = reg.register_i32("cg_popupFilter", POPUP_WEAPON_ICON, CvarFlags::ARCHIVE);
    let _ = reg.register_i32("cg_popupTime", 0, CvarFlags::ARCHIVE);
    let _ = reg.register_i32("cg_popupStayTime", 2000, CvarFlags::ARCHIVE);
    let _ = reg.register_i32("cg_popupFadeTime", 2500, CvarFlags::ARCHIVE);
    let _ = reg.register_i32("cg_popupBigFilter", 0, CvarFlags::ARCHIVE);
    let _ = reg.register_i32(
        "cg_popupXPGainFilter",
        POPUP_XPGAIN_SCROLL_DOWN,
        CvarFlags::ARCHIVE,
    );
    let _ = reg.register_i32("cg_popupXPGainTime", 200, CvarFlags::ARCHIVE);
    let _ = reg.register_i32("cg_popupXPGainStayTime", 1000, CvarFlags::ARCHIVE);
    let _ = reg.register_i32("cg_popupXPGainFadeTime", 250, CvarFlags::ARCHIVE);
}

fn timing(cvars: &CvarStore, feed: &str, stay: &str, fade: &str, d: [i32; 3]) -> FeedTiming {
    let get = |name: &str, default: i32| f64::from(cvars.0.get_i32(name).unwrap_or(default).max(0));
    FeedTiming {
        feed_ms: get(feed, d[0]),
        stay_ms: get(stay, d[1]),
        fade_ms: get(fade, d[2]),
    }
}

/// Loads [`EXTRA_HUD_IMAGES`] into [`UiVfsImages`] whenever the VFS is (re)mounted.
fn load_extra_hud_images_system(
    vfs: Option<Res<MapVfsResource>>,
    mut images: ResMut<Assets<Image>>,
    mut ui_images: ResMut<UiVfsImages>,
    mut loaded_from: Local<Option<usize>>,
) {
    let source = vfs.as_ref().map(|v| Arc::as_ptr(&v.vfs) as usize);
    if source == *loaded_from {
        return;
    }
    *loaded_from = source;
    let Some(vfs) = vfs else {
        return;
    };
    // Shared cache: art other modules already loaded (`sprites/objective`) is not decoded twice.
    for path in EXTRA_HUD_IMAGES {
        let _ = ensure_ui_image(&vfs, path, &mut images, &mut ui_images);
    }
}

fn spawn_popup_roots_system(mut commands: Commands, root: Query<Entity, With<HudRoot>>) {
    let Ok(root) = root.single() else {
        return;
    };
    commands.entity(root).with_children(|hud| {
        for (rect, marker, name) in [
            (layout::POPUPS, 0, "popupmessages"),
            (BIG_RECT, 1, "pmitemsbig"),
            (XP_RECT, 2, "xpgain"),
        ] {
            let mut e = hud.spawn((
                HudComponentTag::new(name, rect),
                HudAnchor::auto(rect),
                Node {
                    position_type: PositionType::Absolute,
                    flex_direction: FlexDirection::Column,
                    justify_content: JustifyContent::FlexEnd,
                    overflow: Overflow::clip(),
                    ..default()
                },
            ));
            match marker {
                0 => e.insert(PopupStackRoot),
                1 => e.insert(BigPopupRoot),
                _ => e.insert(XpGainRoot),
            };
        }
    });
}

#[derive(Default)]
struct PopupLaneCache {
    /// Ordered item keys (matching spawned child order) and quantized fade alpha (`0..=16`).
    entries: Vec<(u64, u8)>,
    scroll_down: bool,
}

impl PopupLaneCache {
    fn same_items(&self, next: &[(u64, u8)], scroll_down: bool) -> bool {
        self.scroll_down == scroll_down
            && self.entries.len() == next.len()
            && self
                .entries
                .iter()
                .zip(next.iter())
                .all(|((a, _), (b, _))| a == b)
    }
}

fn apply_popup_alpha_recursive(
    entity: Entity,
    alpha: f32,
    children_q: &Query<&Children>,
    visuals_q: &mut Query<(
        Option<&mut TextColor>,
        Option<&mut TextShadow>,
        Option<&mut ImageNode>,
    )>,
) {
    if let Ok((text_color, shadow, image)) = visuals_q.get_mut(entity) {
        if let Some(mut tc) = text_color {
            let next = tc.0.with_alpha(alpha);
            if tc.0 != next {
                tc.0 = next;
            }
        }
        if let Some(mut sh) = shadow {
            let next = sh.color.with_alpha(0.8 * alpha);
            if sh.color != next {
                sh.color = next;
            }
        }
        if let Some(mut img) = image {
            let next = img.color.with_alpha(alpha);
            if img.color != next {
                img.color = next;
            }
        }
    }
    if let Ok(children) = children_q.get(entity) {
        let list: &[Entity] = children;
        for &child in list {
            apply_popup_alpha_recursive(child, alpha, children_q, visuals_q);
        }
    }
}

/// Cached popup filter / timing cvars, refreshed only when `CvarRegistry::generation` changes.
struct PopupCvarCache {
    generation: Option<u64>,
    filter: i32,
    big_filter: i32,
    xp_style: i32,
    pm_timing: FeedTiming,
    xp_timing: FeedTiming,
}

impl Default for PopupCvarCache {
    fn default() -> Self {
        Self {
            generation: None,
            filter: POPUP_WEAPON_ICON,
            big_filter: 0,
            xp_style: POPUP_XPGAIN_SCROLL_DOWN,
            pm_timing: FeedTiming {
                feed_ms: 0.0,
                stay_ms: 2000.0,
                fade_ms: 2500.0,
            },
            xp_timing: FeedTiming {
                feed_ms: 200.0,
                stay_ms: 1000.0,
                fade_ms: 250.0,
            },
        }
    }
}

impl PopupCvarCache {
    fn refresh(&mut self, cvars: &CvarStore) {
        let generation = cvars.0.generation();
        if self.generation == Some(generation) {
            return;
        }
        self.generation = Some(generation);
        self.filter = cvars
            .0
            .get_i32("cg_popupFilter")
            .unwrap_or(POPUP_WEAPON_ICON);
        self.big_filter = cvars.0.get_i32("cg_popupBigFilter").unwrap_or(0);
        self.xp_style = cvars
            .0
            .get_i32("cg_popupXPGainFilter")
            .unwrap_or(POPUP_XPGAIN_SCROLL_DOWN);
        self.pm_timing = timing(
            cvars,
            "cg_popupTime",
            "cg_popupStayTime",
            "cg_popupFadeTime",
            [0, 2000, 2500],
        );
        self.xp_timing = timing(
            cvars,
            "cg_popupXPGainTime",
            "cg_popupXPGainStayTime",
            "cg_popupXPGainFadeTime",
            [200, 1000, 250],
        );
    }
}

/// Drains the bridge queues, applies filters and timing, plays big-popup sounds and rebuilds the
/// three popup components when their content changes (updating fade alpha in-place).
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
fn update_popups_system(
    mut commands: Commands,
    time: Res<Time>,
    screen: Option<Res<State<UiScreen>>>,
    cvars: Res<CvarStore>,
    mut hud: ResMut<HudViewModel>,
    mut state: ResMut<PopupState>,
    mut sounds: MessageWriter<PlaySoundEvent>,
    mut stack_root: Query<(Entity, &mut Node), (With<PopupStackRoot>, Without<XpGainRoot>)>,
    big_root: Query<Entity, With<BigPopupRoot>>,
    mut xp_root: Query<(Entity, &mut Node), (With<XpGainRoot>, Without<PopupStackRoot>)>,
    children_q: Query<&Children>,
    mut visuals_q: Query<(
        Option<&mut TextColor>,
        Option<&mut TextShadow>,
        Option<&mut ImageNode>,
    )>,
    mut last: Local<[PopupLaneCache; 3]>,
    mut cvar_cache: Local<PopupCvarCache>,
) {
    if screen.is_some_and(|s| *s.get() != UiScreen::InGame) {
        return;
    }

    let has_incoming = !hud.feedback.popups.is_empty()
        || !hud.feedback.big_popups.is_empty()
        || !hud.feedback.xp_gains.is_empty();
    let has_active = !state.stack.shown.is_empty()
        || !state.stack.waiting.is_empty()
        || state.big.current.is_some()
        || !state.big.queue.is_empty()
        || !state.xp.shown.is_empty()
        || !state.xp.waiting.is_empty();
    let has_rendered = last.iter().any(|l| !l.entries.is_empty());
    if !has_incoming && !has_active && !has_rendered {
        return;
    }

    let now = time.elapsed_secs_f64() * 1000.0;
    cvar_cache.refresh(&cvars);
    let filter = cvar_cache.filter;
    let big_filter = cvar_cache.big_filter;
    let xp_style = cvar_cache.xp_style;
    let pm_timing = cvar_cache.pm_timing;
    let xp_timing = cvar_cache.xp_timing;

    let mut new_big = Vec::new();
    let state = &mut *state;
    if has_incoming {
        let fb = &mut hud.feedback;
        for req in fb.popups.drain(..) {
            let line = match req {
                PopupRequest::Message { kind, text } => {
                    (!kind_filtered(kind, filter)).then(|| PopupLine {
                        icon: Some(
                            match kind {
                                PopupKind::Connect => "gfx/hud/pm_radiogreendot",
                                PopupKind::Mission => "sprites/objective",
                                _ => "",
                            }
                            .to_owned(),
                        )
                        .filter(|s| !s.is_empty()),
                        text,
                        weapon_icon: None,
                        text2: String::new(),
                    })
                }
                PopupRequest::Obituary(ob) => {
                    if obituary_filtered(&ob, filter) {
                        None
                    } else {
                        obituary_line(&ob, filter)
                    }
                }
            };
            if let Some(line) = line {
                state.stack.push(line, now, &pm_timing);
            }
        }
        for req in fb.big_popups.drain(..) {
            let filtered = match req.kind {
                BigPopupKind::Rank => big_filter & POPUP_BIG_FILTER_RANK != 0,
                BigPopupKind::Skill => big_filter & POPUP_BIG_FILTER_SKILL != 0,
            };
            if !filtered {
                new_big.extend(state.big.push(req, now));
            }
        }
        for gain in fb.xp_gains.drain(..) {
            add_xp_gain(&mut state.xp, &gain, xp_style, now, &xp_timing);
        }
    }
    state.stack.update(now, &pm_timing);
    state.xp.update(now, &xp_timing);
    new_big.extend(state.big.update(now));
    for kind in new_big {
        sounds.write(PlaySoundEvent::Global {
            path: match kind {
                BigPopupKind::Rank => "sound/misc/rank_up.wav",
                BigPopupKind::Skill => "sound/misc/skill_up.wav",
            }
            .to_owned(),
            volume: 1.0,
            bus: AudioBus::Effects,
        });
    }

    let quant = |a: f32| (a * 16.0).round() as u8;
    let font_px = et_textscale_to_virtual_px(TS_POPUP);

    // `popupmessages`.
    if !state.stack.shown.is_empty() || !last[0].entries.is_empty() {
        let down = filter & POPUP_SCROLL_DOWN != 0;
        let mut rows: Vec<(&FeedItem<PopupLine>, f32)> = state
            .stack
            .shown()
            .rev()
            .filter_map(|i| pm_timing.alpha(i.shown_ms, now).map(|a| (i, a)))
            .take(VISIBLE_POPUPS)
            .collect();
        if !down {
            rows.reverse();
        }
        let sig: Vec<(u64, u8)> = rows.iter().map(|(i, a)| (i.id, quant(*a))).collect();
        if let Ok((entity, mut node)) = stack_root.single_mut() {
            sync_popup_lane(
                &mut commands,
                (entity, &mut node),
                &mut last[0],
                sig,
                down,
                &children_q,
                &mut visuals_q,
                |parent| {
                    for (item, alpha) in &rows {
                        spawn_popup_row(parent, &item.item, *alpha, font_px);
                    }
                },
            );
        }
    }

    // `pmitemsbig`.
    if state.big.current.is_some() || !last[1].entries.is_empty() {
        let big = state
            .big
            .current()
            .and_then(|c| BigLane::TIMING.alpha(c.shown_ms, now).map(|a| (c, a)));
        let sig: Vec<(u64, u8)> = big.iter().map(|(c, a)| (c.id, quant(*a))).collect();
        if let Ok(entity) = big_root.single()
            && sig != last[1].entries
        {
            if last[1].same_items(&sig, false)
                && let Some(&(_, new_q)) = sig.first()
                && children_q.get(entity).is_ok()
            {
                apply_popup_alpha_recursive(
                    entity,
                    f32::from(new_q) / 16.0,
                    &children_q,
                    &mut visuals_q,
                );
            } else {
                if children_q.get(entity).is_ok() {
                    commands.entity(entity).despawn_related::<Children>();
                }
                if let Some((cur, alpha)) = big {
                    commands.entity(entity).with_children(|parent| {
                        parent
                            .spawn(Node {
                                align_items: AlignItems::Center,
                                column_gap: Val::Px(4.0),
                                ..default()
                            })
                            .with_children(|row| {
                                let mut icon = row.spawn((
                                    Node::default(),
                                    HudSized { w: 48.0, h: 48.0 },
                                    vfs_image_bundle(cur.item.icon.clone()),
                                ));
                                icon.insert(ImageNode {
                                    color: Color::srgba(1.0, 1.0, 1.0, alpha),
                                    image_mode: NodeImageMode::Stretch,
                                    ..default()
                                });
                                spawn_quake_text(row, &cur.item.text, font_px, alpha);
                            });
                    });
                }
            }
            last[1].entries = sig;
        }
    }

    // `xpgain`.
    if !state.xp.shown.is_empty() || !last[2].entries.is_empty() {
        let down = xp_style & POPUP_XPGAIN_SCROLL_DOWN != 0;
        let mut rows: Vec<(&FeedItem<XpItem>, f32)> = state
            .xp
            .shown()
            .rev()
            .filter_map(|i| xp_timing.alpha(i.shown_ms, now).map(|a| (i, a)))
            .take(VISIBLE_XP)
            .collect();
        if !down {
            rows.reverse();
        }
        let sig: Vec<(u64, u8)> = rows
            .iter()
            .map(|(i, a)| ((i.id << 16) | u64::from(i.item.revision), quant(*a)))
            .collect();
        if let Ok((entity, mut node)) = xp_root.single_mut() {
            sync_popup_lane(
                &mut commands,
                (entity, &mut node),
                &mut last[2],
                sig,
                down,
                &children_q,
                &mut visuals_q,
                |parent| {
                    for (item, alpha) in &rows {
                        spawn_quake_text(
                            parent,
                            &format!("^7{}", item.item.text()),
                            font_px,
                            *alpha,
                        );
                    }
                },
            );
        }
    }
}

/// Updates a scrolling popup lane: when only the fade alphas changed the existing rows are
/// re-tinted in place, otherwise the rows are despawned and rebuilt with `spawn_rows`.
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
fn sync_popup_lane(
    commands: &mut Commands,
    (entity, node): (Entity, &mut Node),
    last: &mut PopupLaneCache,
    sig: Vec<(u64, u8)>,
    down: bool,
    children_q: &Query<&Children>,
    visuals_q: &mut Query<(
        Option<&mut TextColor>,
        Option<&mut TextShadow>,
        Option<&mut ImageNode>,
    )>,
    spawn_rows: impl FnOnce(&mut ChildSpawnerCommands<'_>),
) {
    if sig == last.entries && last.scroll_down == down {
        return;
    }
    let desired_justify = if down {
        JustifyContent::FlexStart
    } else {
        JustifyContent::FlexEnd
    };
    if node.justify_content != desired_justify {
        node.justify_content = desired_justify;
    }
    if last.same_items(&sig, down)
        && let Ok(children) = children_q.get(entity)
        && children.len() == sig.len()
    {
        let child_list: &[Entity] = children;
        for ((&child, &(_, old_q)), &(_, new_q)) in
            child_list.iter().zip(last.entries.iter()).zip(sig.iter())
        {
            if old_q != new_q {
                apply_popup_alpha_recursive(child, f32::from(new_q) / 16.0, children_q, visuals_q);
            }
        }
    } else {
        if children_q.get(entity).is_ok() {
            commands.entity(entity).despawn_related::<Children>();
        }
        if !sig.is_empty() {
            commands.entity(entity).with_children(spawn_rows);
        }
    }
    last.entries = sig;
    last.scroll_down = down;
}

fn spawn_popup_row(
    parent: &mut ChildSpawnerCommands<'_>,
    line: &PopupLine,
    alpha: f32,
    font_px: f32,
) {
    let tint = Color::srgba(1.0, 1.0, 1.0, alpha);
    let icon_node = |path: &str, w: f32| {
        (
            Node::default(),
            HudSized {
                w,
                h: font_px * 1.2,
            },
            vfs_image_bundle(path.to_owned()),
        )
    };
    parent
        .spawn(Node {
            align_items: AlignItems::Center,
            column_gap: Val::Px(3.0),
            ..default()
        })
        .with_children(|row| {
            if let Some(icon) = &line.icon {
                row.spawn(icon_node(icon, font_px * 1.2)).insert(ImageNode {
                    color: tint,
                    image_mode: NodeImageMode::Stretch,
                    ..default()
                });
            }
            spawn_quake_text(row, &line.text, font_px, alpha);
            if let Some(icon) = &line.weapon_icon {
                let w = if icon.starts_with("icons/iconw_") {
                    font_px * 2.4
                } else {
                    font_px * 1.2
                };
                row.spawn(icon_node(icon, w)).insert(ImageNode {
                    color: tint,
                    image_mode: NodeImageMode::Stretch,
                    ..default()
                });
            }
            if !line.text2.is_empty() {
                spawn_quake_text(row, &line.text2, font_px, alpha);
            }
        });
}

#[cfg(test)]
mod tests;
