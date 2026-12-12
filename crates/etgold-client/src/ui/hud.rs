//! Native `bevy_ui` In-Game HUD.
//!
//! Every component is authored at its stock W:ET / ET:Legacy default position in the classic
//! `640x480` virtual space (`CG_setDefaultHudValues`) and mapped to the window by
//! [`VirtualScreen`]: uniform scale (never stretched), with each component anchored to its
//! nearest screen edge so 16:9 / ultrawide keep the classic quadrant layout:
//!
//! * bottom-left: vertical stamina + health bars with `ic_stamina` / `ic_health`, class
//!   portrait with the rank insignia, HP / XP readouts and the `statsdisplay` skill columns
//!   ([`crate::ui::hud_extras`]),
//! * bottom-right: weapon silhouette with overheat gauge, `clip/reserve` ammo, class charge bar,
//! * top-right: round / reinforcement timer under the compass ([`crate::ui::compass`]),
//! * left: vote text and `vsay` menu; centre-bottom chat ([`crate::ui::chat`]),
//! * centre: `cg_drawCrosshair` crosshairs ([`crate::ui::crosshair`]), hitmarker
//!   ([`crate::ui::damage`]), centre-print.
//!
//! Popup messages, timers / readouts and damage feedback live in [`crate::ui::popups`],
//! [`crate::ui::hud_timers`] and [`crate::ui::damage`], parented to [`HudRoot`].
//!
//! Stock art and the `ariblk_27` glyph font are loaded from the user's VFS at runtime
//! ([`crate::ui::vfs_assets`]); missing assets fall back to procedural shapes and the bundled
//! Noto Sans font.

use bevy::prelude::*;
use bevy::window::PrimaryWindow;

use crate::bridge::ClientGameSession;
use crate::bridge::net_loop::LiveFrame;
use crate::ui::hud_layout::HudLayout;
use crate::ui::state::{HudViewModel, UiOverlays, UiScreen};
use crate::ui::virtual_screen::{HAnchor, VAnchor, VRect, VirtualScreen};

mod chat;
mod crosshair_nodes;
mod map_explorer;
mod readouts;
mod spawn;
mod text;

pub use chat::{handle_hud_interactive_input_system, update_hud_feeds_system};
pub use crosshair_nodes::update_hud_crosshair_system;
pub use map_explorer::render_map_explorer_overlay_system;
pub use readouts::{format_clock, update_hud_decor_system, update_hud_metrics_system};
pub use spawn::spawn_hud_system;
pub use text::{spawn_quake_text, update_hud_bitmap_text_system};

pub(super) fn resolve_hud_scale(cvar: Option<f32>, hud: Option<&HudViewModel>) -> f32 {
    let vm = hud
        .map(|h| h.hud_scale)
        .filter(|s| s.is_finite() && *s > 0.0);
    match (cvar, vm) {
        (Some(c), _) if (c - 1.0).abs() > f32::EPSILON => c,
        (_, Some(v)) if (v - 1.0).abs() > f32::EPSILON => v,
        (Some(c), _) => c,
        (None, Some(v)) => v,
        (None, None) => 1.0,
    }
}

/// Resolves the active HUD scale shared by the compass, fireteam and shoutcaster overlays.
#[must_use]
pub fn overlay_hud_scale(cvars: &etgold_cvar::CvarRegistry, hud: Option<&HudViewModel>) -> f32 {
    let cvar = cvars
        .get_f32("cg_hudScale")
        .filter(|s| s.is_finite() && *s > 0.0);
    resolve_hud_scale(cvar, hud)
}

/// Stock ET:Legacy default HUD component rectangles (`CG_setDefaultHudValues`, 640x480).
pub mod layout {
    use crate::ui::virtual_screen::VRect;

    /// `staminabar`.
    pub const STAMINA_BAR: VRect = VRect::new(4.0, 388.0, 12.0, 72.0);
    /// `healthbar`.
    pub const HEALTH_BAR: VRect = VRect::new(24.0, 388.0, 12.0, 72.0);
    /// `weaponchargebar`.
    pub const CHARGE_BAR: VRect = VRect::new(624.0, 388.0, 12.0, 72.0);
    /// `hudhead` (class/3D head portrait, aligned `388..460` with bars & stats).
    pub const PORTRAIT: VRect = VRect::new(44.0, 388.0, 58.0, 72.0);
    /// `healthtext` (aligned `464..476` with bar icons).
    pub const HEALTH_TEXT: VRect = VRect::new(44.0, 464.0, 58.0, 12.0);
    /// `xptext` (aligned `464..476` with bar icons).
    pub const XP_TEXT: VRect = VRect::new(106.0, 464.0, 52.0, 12.0);
    /// `statsdisplay` (skill columns, aligned `388..460` with bars & portrait).
    pub const STATS: VRect = VRect::new(110.0, 388.0, 44.0, 72.0);
    /// `weaponicon` / `weaponheatbar`.
    pub const WEAPON_ICON: VRect = VRect::new(552.0, 428.0, 60.0, 32.0);
    /// `weaponammo`.
    pub const AMMO_TEXT: VRect = VRect::new(558.0, 458.0, 57.0, 14.0);
    /// `compass`.
    pub const COMPASS: VRect = VRect::new(504.0, 0.0, 132.0, 132.0);
    /// `roundtimer` (reinforcement + round clock).
    /// Spans the compass bezel (`compass` inset by 4) so it lines up with the objective caption.
    pub const ROUND_TIMER: VRect = VRect::new(508.0, 152.0, 124.0, 14.0);
    /// `popupmessages` (kill feed).
    pub const POPUPS: VRect = VRect::new(4.0, 245.0, 422.0, 96.0);
    /// `votetext`.
    pub const VOTE: VRect = VRect::new(4.0, 202.0, 278.0, 28.0);
    /// `chat`.
    pub const CHAT: VRect = VRect::new(165.0, 406.0, 364.0, 72.0);
    /// `messagemode` input line above the chat.
    pub const CHAT_INPUT: VRect = VRect::new(165.0, 388.0, 364.0, 16.0);
    /// `centerprint`.
    pub const CENTER_PRINT: VRect = VRect::new(109.0, 378.0, 422.0, 24.0);
    /// `crosshair`.
    pub const CROSSHAIR: VRect = VRect::new(296.0, 216.0, 48.0, 48.0);
    /// Screen centre (procedural crosshair arms origin).
    pub const CENTER: VRect = VRect::new(320.0, 240.0, 0.0, 0.0);

    /// Icon below a vertical bar (`CG_FilledBar` `BAR_ICON`: `y + h + 4`, `w x w`).
    #[must_use]
    pub const fn bar_icon(bar: VRect) -> VRect {
        VRect::new(bar.x, bar.y + bar.h + 4.0, bar.w, bar.w)
    }
}

/// ET `textscale` values used by the stock HUD components.
const TS_HUD: f32 = 0.25;
const TS_SMALL: f32 = 0.19;
const TS_POPUP: f32 = 0.22;
const TS_CHAT: f32 = 0.20;

/// Root marker for the native `bevy_ui` HUD hierarchy.
#[derive(Component)]
pub struct HudRoot;

/// Places a node at a `640x480` virtual rectangle with screen-edge anchors.
#[derive(Component, Debug, Clone, Copy, PartialEq)]
pub struct HudAnchor {
    /// Virtual rectangle.
    pub rect: VRect,
    /// Horizontal anchor.
    pub h: HAnchor,
    /// Vertical anchor.
    pub v: VAnchor,
}

impl HudAnchor {
    /// Anchor chosen by [`VRect::auto_anchor`] (ET:Legacy closest-anchor rule).
    #[must_use]
    pub fn auto(rect: VRect) -> Self {
        let (h, v) = rect.auto_anchor();
        Self { rect, h, v }
    }

    /// Top-right anchor (components stacked under the compass, parented to it in ET:Legacy).
    #[must_use]
    pub const fn top_right(rect: VRect) -> Self {
        Self {
            rect,
            h: HAnchor::Right,
            v: VAnchor::Top,
        }
    }
}

/// Font size in virtual units (rescaled with the viewport).
#[derive(Component, Debug, Clone, Copy, PartialEq)]
pub struct HudFontPx(pub f32);

/// Fixed in-flow node size in virtual units (e.g. kill feed icons).
#[derive(Component, Debug, Clone, Copy, PartialEq)]
pub struct HudSized {
    /// Width.
    pub w: f32,
    /// Height.
    pub h: f32,
}

/// Current virtual-screen mapping of the primary window (updated by [`layout_hud_system`]).
#[derive(Resource, Debug, Clone, Copy, PartialEq)]
pub struct HudViewport(pub VirtualScreen);

impl Default for HudViewport {
    fn default() -> Self {
        Self(VirtualScreen::new(1.0, 1.0, 1.0))
    }
}

#[derive(Component, Clone, Copy, PartialEq, Eq, Debug)]
pub enum HudTextRole {
    Timer,
    Reinforce,
    Health,
    ClassBadge,
    Xp,
    Weapon,
    Ammo,
    CenterPrint,
    Vote,
    ChatInput,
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
    Overheat,
}

/// Dynamic VFS icon whose path follows the live [`HudViewModel`].
#[derive(Component, Clone, Copy, PartialEq, Eq, Debug)]
pub enum HudDynamicIcon {
    Weapon,
    Class,
    Rank,
    Crosshair,
    CrosshairAlt,
}

/// Container of the local player's vitals (health / stamina / weapon / ammo / charge).
#[derive(Component)]
pub struct HudVitalsGroup;

/// Team-coloured class portrait frame.
#[derive(Component)]
pub struct HudPortraitFrame;

/// Container around the 2D class-icon fallback inside [`HudPortraitFrame`], hidden whenever the
/// live 3D character head portrait ([`HudHeadPortraitImage`]) is active.
#[derive(Component)]
pub struct HudPortraitClassFallback;

/// Native `bevy_ui` `ImageNode` displaying the 3D rendered player head (`CG_DrawHead`).
#[derive(Component)]
pub struct HudHeadPortraitImage;

#[derive(Component)]
pub struct HudCrosshairRoot;

/// GPU SDF procedural crosshair layer (takes over from the rectangle arms/dot whenever
/// [`crate::ui::crosshair::CrosshairMaterial`] is registered).
#[derive(Component)]
pub struct HudCrosshairSdf;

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
pub struct HudChatLogContainer;

/// HUD readout drawn with the stock W:ET `ariblk_27` glyph atlas when present in the VFS.
#[derive(Component, Debug, Clone, PartialEq)]
pub struct HudBitmapLabel {
    /// Value source.
    pub role: HudTextRole,
    /// Current text (Quake colour codes allowed).
    pub text: String,
    /// ET `textscale`.
    pub textscale: f32,
    /// Horizontal alignment inside the box.
    pub align: Justify,
    /// Box size in virtual units.
    pub box_size: Vec2,
    /// Colour for `^7` / uncoloured spans.
    pub color: Color,
}

/// TTF fallback twin of a [`HudBitmapLabel`] (hidden while the VFS glyph font is loaded).
#[derive(Component)]
pub struct HudBitmapTwin;

/// `[r, g, b, a]` sRGB floats as a Bevy colour.
pub(crate) fn rgba(c: [f32; 4]) -> Color {
    Color::srgba(c[0], c[1], c[2], c[3])
}

/// `Inherited` when `on`, else `Hidden` (hidden nodes are skipped by the UI renderer).
pub(crate) fn visible_if(on: bool) -> Visibility {
    if on {
        Visibility::Inherited
    } else {
        Visibility::Hidden
    }
}

/// Maps every [`HudAnchor`] / [`HudFontPx`] / [`HudSized`] from virtual to window units when the
/// window size, `cg_hudScale`, or the set of HUD nodes changes.
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
pub fn layout_hud_system(
    windows: Query<&Window, With<PrimaryWindow>>,
    hud: Res<HudViewModel>,
    ui_scale: Res<UiScale>,
    mut viewport: ResMut<HudViewport>,
    mut anchors: Query<(Ref<HudAnchor>, &mut Node), Without<HudSized>>,
    mut sized: Query<(Ref<HudSized>, &mut Node), Without<HudAnchor>>,
    mut fonts: Query<(Ref<HudFontPx>, &mut TextFont)>,
) {
    let Ok(window) = windows.single() else {
        return;
    };
    let vs = VirtualScreen::new(window.width(), window.height(), hud.hud_scale);
    let all = viewport.0 != vs || ui_scale.is_changed();
    if viewport.0 != vs {
        viewport.0 = vs;
    }
    let inv = 1.0 / ui_scale.0.max(0.01);

    for (anchor, mut node) in &mut anchors {
        if !all && !anchor.is_changed() {
            continue;
        }
        let r = vs.to_screen(anchor.rect, anchor.h, anchor.v);
        node.left = Val::Px(r.x * inv);
        node.top = Val::Px(r.y * inv);
        node.width = Val::Px(r.w * inv);
        node.height = Val::Px(r.h * inv);
    }
    for (size, mut node) in &mut sized {
        if !all && !size.is_changed() {
            continue;
        }
        node.width = Val::Px(vs.px(size.w) * inv);
        node.height = Val::Px(vs.px(size.h) * inv);
    }
    for (px, mut font) in &mut fonts {
        if !all && !px.is_changed() {
            continue;
        }
        font.font_size = FontSize::Px((vs.px(px.0) * inv).max(1.0));
    }
}

/// Returns `true` when the client is exploring a map offline (neither connected to a server
/// nor replaying a live cgame/demo frame).
///
/// Returns `false` if neither [`ClientGameSession`] nor [`LiveFrame`] is installed (standalone
/// UI-only test harnesses).
#[must_use]
pub fn is_offline_map_explorer(
    session: Option<&ClientGameSession>,
    frame: Option<&LiveFrame>,
) -> bool {
    if session.is_none() && frame.is_none() {
        return false;
    }
    let connected = session.is_some_and(ClientGameSession::is_connected);
    let live_replay = frame.is_some_and(|f| f.active && !f.synthetic);
    !connected && !live_replay
}

/// Shows the native combat HUD exclusively in `UiScreen::InGame` during live matches/replays
/// (or deterministic HUD previews where `hud.feedback.playing` is set) when Limbo and Debriefing
/// aren't covering the viewport and `cg_draw2D` is on (hidden during offline Map Explorer sessions
/// unless the HUD editor is active).
#[allow(clippy::too_many_arguments)]
pub fn update_hud_visibility_system(
    screen: Res<State<UiScreen>>,
    overlays: Res<UiOverlays>,
    hud: Option<Res<HudViewModel>>,
    debriefing: Option<Res<crate::ui::debriefing::DebriefingState>>,
    layout: Option<Res<HudLayout>>,
    session: Option<Res<ClientGameSession>>,
    frame: Option<Res<LiveFrame>>,
    mut root_q: Query<&mut Visibility, With<HudRoot>>,
) {
    let preview_playing = hud.as_deref().is_some_and(|h| h.feedback.playing);
    let offline_explorer =
        is_offline_map_explorer(session.as_deref(), frame.as_deref()) && !preview_playing;
    let (draw_2d, editing) = layout.map_or((true, false), |l| (l.draw_2d, l.editing));
    let debrief_open = debriefing.as_deref().is_some_and(|d| d.show);
    let in_game = *screen.get() == UiScreen::InGame
        && !overlays.show_limbo
        && !debrief_open
        && (!offline_explorer || editing);
    let visible = crate::ui::hud_layout::draw_2d_gate(in_game, draw_2d || editing, false).0;
    for mut vis in &mut root_q {
        vis.set_if_neq(if visible {
            Visibility::Visible
        } else {
            Visibility::Hidden
        });
    }
}

#[cfg(test)]
mod tests;
