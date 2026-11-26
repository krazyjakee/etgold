//! Environmental awareness (#83, ET:Legacy `cg_draw.c` `CG_DrawEnvironmentalAwareness` with
//! `cg_draw_hud.c` `CG_GetCompassIcon`): icons for nearby objectives, teammates' medic / ammo
//! requests, spotted landmines and armed dynamite, projected onto the screen and clamped to its
//! edges (with an arrow pointing at off-screen targets) and labelled with their distance.
//!
//! Cvars: `cg_drawEnvAwareness` (bits: `1` items, `2` secondary objectives / hazards,
//! `4` primary objectives), `cg_drawEnvAwarenessScale`, `cg_drawEnvAwarenessIconSize`;
//! distances use `cg_drawUnit`.

use std::collections::HashMap;
use std::sync::Arc;

use bevy::prelude::*;
use bevy_egui::{EguiContexts, EguiPrimaryContextPass, egui};
use etgold_cgame::{CGameModule, PlayerClass, Team, WeaponId};
use etgold_cvar::{CvarFlags, CvarRegistry};
use glam::{Vec2 as GVec2, Vec3 as GVec3};

use crate::bridge::ClientGameSession;
use crate::bridge::net_loop::LiveFrame;
use crate::render::MapVfsResource;
use crate::render::overhead::{
    OverheadVoiceSprites, SpriteViewer, VOICE_AMMO_SHADER, VOICE_MEDIC_SHADER, sprite_image_path,
};
use crate::ui::state::{CvarStore, HudViewModel, UiScreen};
use crate::ui::vfs_assets::{UiVfsImage, UiVfsImages, ensure_ui_image, register_egui_image};
use crate::ui::virtual_screen::VirtualScreen;

/// `MAX_DISTANCE` of `CG_DrawEnvironmentalAwareness`.
pub const ENV_MAX_DISTANCE: f32 = 2000.0;
/// `CH_DIST`: closer entities are skipped.
pub const ENV_MIN_DISTANCE: f32 = 100.0;
/// `UNIT_TO_METER`.
const UNIT_TO_METER: f32 = 0.0254;
/// `UNIT_TO_FEET`.
const UNIT_TO_FEET: f32 = 0.083_333_3;
/// `PMF_FOLLOW`.
const PMF_FOLLOW: i32 = 4096;
/// `PMF_LIMBO`.
const PMF_LIMBO: i32 = 16384;
/// `EF_DEAD`.
const EF_DEAD: i32 = 0x0000_0001;
/// `PW_REDFLAG` / `PW_BLUEFLAG`.
const PW_FLAGS: i32 = (1 << 5) | (1 << 6);

/// `entityType_t` values used here.
mod et {
    pub const PLAYER: i32 = 1;
    pub const MISSILE: i32 = 3;
    pub const EXPLOSIVE_INDICATOR: i32 = 13;
    pub const TRAP: i32 = 18;
    pub const CONSTRUCTIBLE_INDICATOR: i32 = 32;
    pub const TANK_INDICATOR: i32 = 38;
    pub const TANK_INDICATOR_DEAD: i32 = 39;
}

/// `cg_drawEnvAwareness` bit: item objectives (flags).
pub const ENV_ITEMS: i32 = 1;
/// `cg_drawEnvAwareness` bit: secondary objectives, landmines & dynamite.
pub const ENV_SECONDARY: i32 = 2;
/// `cg_drawEnvAwareness` bit: primary objectives.
pub const ENV_PRIMARY: i32 = 4;

/// Environmental awareness cvars.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EnvAwarenessCvars {
    /// `cg_drawEnvAwareness` bit mask (`0` = off).
    pub flags: i32,
    /// `cg_drawEnvAwarenessScale`: fraction of the half-screen icons may move away from centre.
    pub scale: f32,
    /// `cg_drawEnvAwarenessIconSize` (virtual px).
    pub icon_size: f32,
    /// `cg_drawUnit` (`0` units, `1` metres, `2` feet).
    pub unit: i32,
}

impl Default for EnvAwarenessCvars {
    fn default() -> Self {
        Self {
            flags: 7,
            scale: 0.80,
            icon_size: 14.0,
            unit: 0,
        }
    }
}

impl EnvAwarenessCvars {
    /// Reads the cvars (ET:Legacy defaults when unset).
    #[must_use]
    pub fn from_registry(reg: &CvarRegistry) -> Self {
        let d = Self::default();
        Self {
            flags: reg.get_i32("cg_drawEnvAwareness").unwrap_or(d.flags),
            scale: reg.get_f32("cg_drawEnvAwarenessScale").unwrap_or(d.scale),
            icon_size: reg
                .get_i32("cg_drawEnvAwarenessIconSize")
                .map_or(d.icon_size, |v| v as f32),
            unit: reg.get_i32("cg_drawUnit").unwrap_or(0),
        }
    }
}

/// Registers the environmental awareness cvars (ET:Legacy names / defaults).
pub fn register_env_awareness_cvars(reg: &mut CvarRegistry) {
    let a = CvarFlags::ARCHIVE;
    let _ = reg.register_i32("cg_drawEnvAwareness", 7, a);
    let _ = reg.register_f32("cg_drawEnvAwarenessScale", 0.80, a);
    let _ = reg.register_i32("cg_drawEnvAwarenessIconSize", 14, a);
}

/// id Tech 3 `AngleVectors`: `(forward, right, up)` for `[pitch, yaw, roll]` degrees.
#[must_use]
pub fn angle_vectors(angles_deg: GVec3) -> (GVec3, GVec3, GVec3) {
    let (sp, cp) = angles_deg.x.to_radians().sin_cos();
    let (sy, cy) = angles_deg.y.to_radians().sin_cos();
    let (sr, cr) = angles_deg.z.to_radians().sin_cos();
    let forward = GVec3::new(cp * cy, cp * sy, -sp);
    let right = GVec3::new(-sr * sp * cy + cr * sy, -sr * sp * sy - cr * cy, -sr * cp);
    let up = GVec3::new(cr * sp * cy + sr * sy, cr * sp * sy - sr * cy, cr * cp);
    (forward, right, up)
}

/// `Com_Clamp(min, max, value)` (no panic when `min > max`).
fn com_clamp(min: f32, max: f32, value: f32) -> f32 {
    if value < min {
        min
    } else if value > max {
        max
    } else {
        value
    }
}

/// Projected icon position (top-left, virtual px) before and after edge clamping.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EnvProjection {
    /// Unclamped projection.
    pub raw: GVec2,
    /// Position clamped to the awareness rectangle.
    pub clamped: GVec2,
}

/// `CG_DrawEnvironmentalAwareness` projection of `dir` (entity - view origin, ET space) onto a
/// `width x height` virtual screen, clamped to `scale` of the half-screen around the centre.
#[must_use]
#[allow(clippy::too_many_arguments)]
pub fn project_env_icon(
    dir: GVec3,
    view_angles: GVec3,
    fov_x_deg: f32,
    fov_y_deg: f32,
    width: f32,
    height: f32,
    scale: f32,
    icon_size: f32,
) -> EnvProjection {
    let (forward, right, up) = angle_vectors(view_angles);
    let left = -right;
    let xc = width * 0.5;
    let yc = height * 0.5;
    let z = dir.dot(forward);
    let px = (fov_x_deg.to_radians() * 0.5).tan() * z.abs().max(1e-3);
    let py = (fov_y_deg.to_radians() * 0.5).tan() * z.max(0.1);
    let raw = GVec2::new(xc - dir.dot(left) * xc / px, yc - dir.dot(up) * yc / py);
    let clamped = GVec2::new(
        com_clamp(
            xc - xc * scale,
            (xc + xc * scale).min(width - icon_size),
            raw.x,
        ),
        com_clamp(
            yc - yc * scale,
            (yc + yc * scale).min(height - (icon_size + 12.0)),
            raw.y,
        ),
    );
    EnvProjection { raw, clamped }
}

/// Icon size shrinking with distance (`size * (1 - clamp(0, .75, len / MAX_DISTANCE))`).
#[must_use]
pub fn env_icon_size(len: f32, icon_size: f32) -> f32 {
    icon_size * (1.0 - com_clamp(0.0, 0.75, len / ENV_MAX_DISTANCE))
}

/// Distance label for `cg_drawUnit`.
#[must_use]
pub fn format_distance(len: f32, unit: i32) -> String {
    match unit {
        1 => format!("{:.0}m", len * UNIT_TO_METER),
        2 => format!("{:.0}ft", len * UNIT_TO_FEET),
        _ => format!("{len:.0}"),
    }
}

/// Screen angle (radians, `0` = right, `+` = clockwise / down) of the edge arrow for an icon
/// pushed onto the clamp rectangle; `None` while it sits at its true position.
#[must_use]
pub fn edge_arrow_angle(center: GVec2, p: &EnvProjection) -> Option<f32> {
    if p.raw.distance_squared(p.clamped) < 0.25 {
        return None;
    }
    let d = p.raw - center;
    (d.length_squared() > 1e-6).then(|| d.y.atan2(d.x))
}

/// An environmental awareness icon.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EnvIcon {
    /// A teammate's medic / ammo request (voice sprite shader).
    Voice(String),
    /// Objective carried by a teammate.
    Objective,
    /// Engineer: destroy this objective.
    Destroy,
    /// Engineer: construct / repair.
    Construct,
    /// Escort (tank).
    Escort,
    /// Attack primary objective.
    Attack,
    /// Defend primary objective.
    Defend,
    /// Regroup (command post trap frames).
    Regroup,
    /// Spotted landmine of `team`.
    Landmine(Team),
    /// Armed dynamite.
    Dynamite,
}

impl EnvIcon {
    /// Shader / image path.
    #[must_use]
    pub fn shader(&self) -> &str {
        match self {
            Self::Voice(s) => s.as_str(),
            Self::Objective => "sprites/objective",
            Self::Destroy => "sprites/destroy",
            Self::Construct => "sprites/construct",
            Self::Escort => "sprites/escort",
            Self::Attack => "sprites/attack",
            Self::Defend => "sprites/defend",
            Self::Regroup => "sprites/regroup",
            Self::Landmine(Team::Axis) => "sprites/landmine_axis",
            Self::Landmine(_) => "sprites/landmine_allied",
            Self::Dynamite => "gfx/limbo/cm_dynamite",
        }
    }

    /// Procedural fallback colour and glyph.
    fn fallback(&self) -> (egui::Color32, &'static str) {
        match self {
            Self::Voice(s) if s.eq_ignore_ascii_case(VOICE_AMMO_SHADER) => {
                (egui::Color32::from_rgb(200, 170, 40), "A")
            }
            Self::Voice(_) => (egui::Color32::from_rgb(200, 30, 30), "+"),
            Self::Objective => (egui::Color32::from_rgb(230, 200, 40), "O"),
            Self::Destroy | Self::Attack => (egui::Color32::from_rgb(200, 50, 40), "X"),
            Self::Construct => (egui::Color32::from_rgb(60, 160, 60), "C"),
            Self::Escort | Self::Defend => (egui::Color32::from_rgb(60, 110, 210), "D"),
            Self::Regroup => (egui::Color32::from_rgb(60, 160, 60), "R"),
            Self::Landmine(_) => (egui::Color32::from_rgb(220, 120, 20), "M"),
            Self::Dynamite => (egui::Color32::from_rgb(220, 40, 40), "!"),
        }
    }
}

/// Entity fields `CG_GetCompassIcon` looks at.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct EnvEntity<'a> {
    /// `eType`.
    pub e_type: i32,
    /// `eFlags`.
    pub e_flags: i32,
    /// `teamNum` (players: client team).
    pub team: Team,
    /// `weapon`.
    pub weapon: i32,
    /// `effect1Time` (landmine armed = `1`, dynamite armed = non-zero, covert-visible = `1`).
    pub effect1_time: i32,
    /// `modelindex2` (landmine spotted when non-zero).
    pub modelindex2: i32,
    /// `frame` (`ET_TRAP` command post state).
    pub frame: i32,
    /// `powerups` (players).
    pub powerups: i32,
    /// Player's active voice sprite shader.
    pub voice_sprite: Option<&'a str>,
    /// Main objective of its team (`CS_MAIN_*_OBJECTIVE` / oid spawnflags; not yet exposed).
    pub primary: bool,
}

/// `CG_GetCompassIcon(ent, drawAllVoicesChat = false, drawFireTeam = false, flags & 4,
/// flags & 2, flags & 1, drawDynamic = false)`, plus spotted landmines / armed dynamite under the
/// secondary bit (ETGold, #83).
#[must_use]
pub fn env_awareness_icon(
    ent: &EnvEntity<'_>,
    viewer: &SpriteViewer,
    flags: i32,
) -> Option<EnvIcon> {
    let primary = flags & ENV_PRIMARY != 0;
    let secondary = flags & ENV_SECONDARY != 0;
    let class = viewer.class;
    let my_team = viewer.team;
    let attack_defend = |owner: Team| {
        if (owner == Team::Axis) == (my_team == Team::Axis) {
            EnvIcon::Defend
        } else {
            EnvIcon::Attack
        }
    };
    match ent.e_type {
        et::PLAYER => {
            let same_team = ent.team == my_team;
            if same_team && ent.powerups & PW_FLAGS != 0 {
                return Some(EnvIcon::Objective);
            }
            if ent.e_flags & EF_DEAD != 0 {
                return None;
            }
            let voice = ent.voice_sprite?;
            let wanted = (class == Some(PlayerClass::Medic)
                && voice.eq_ignore_ascii_case(VOICE_MEDIC_SHADER))
                || (class == Some(PlayerClass::FieldOps)
                    && voice.eq_ignore_ascii_case(VOICE_AMMO_SHADER));
            (same_team && wanted).then(|| EnvIcon::Voice(voice.to_owned()))
        }
        et::EXPLOSIVE_INDICATOR => {
            if primary && ent.primary {
                return Some(attack_defend(ent.team));
            }
            let can_see = class == Some(PlayerClass::Engineer)
                || (class == Some(PlayerClass::CovertOps) && ent.effect1_time == 1);
            if secondary && can_see && ent.team != my_team {
                return Some(EnvIcon::Destroy);
            }
            None
        }
        et::CONSTRUCTIBLE_INDICATOR => {
            if primary && ent.primary {
                return Some(attack_defend(ent.team));
            }
            // Only the owning team builds it (neutral `teamNum` is buildable by both).
            let other_team = matches!(ent.team, Team::Axis | Team::Allies) && ent.team != my_team;
            (secondary && class == Some(PlayerClass::Engineer) && !other_team)
                .then_some(EnvIcon::Construct)
        }
        et::TANK_INDICATOR => {
            if primary && ent.primary {
                return Some(attack_defend(ent.team));
            }
            secondary.then(|| {
                if ent.team == my_team {
                    EnvIcon::Escort
                } else {
                    EnvIcon::Destroy
                }
            })
        }
        et::TANK_INDICATOR_DEAD => {
            if primary && ent.primary {
                return Some(attack_defend(ent.team));
            }
            (secondary && class == Some(PlayerClass::Engineer) && ent.team == my_team)
                .then_some(EnvIcon::Construct)
        }
        et::TRAP if secondary => match ent.frame {
            0 => Some(EnvIcon::Regroup),
            4 if my_team == Team::Axis => Some(EnvIcon::Regroup),
            4 => Some(EnvIcon::Defend),
            3 if my_team == Team::Allies => Some(EnvIcon::Regroup),
            3 => Some(EnvIcon::Defend),
            _ => None,
        },
        et::MISSILE if secondary => {
            if ent.weapon == WeaponId::Landmine as i32 {
                // Armed enemy mines once spotted (`modelindex2`, as `CG_Missile` draws them).
                let armed = ent.effect1_time == 1;
                let spotted = ent.team != my_team && ent.modelindex2 != 0;
                (armed && spotted).then_some(EnvIcon::Landmine(ent.team))
            } else if ent.weapon == WeaponId::Dynamite as i32 {
                (ent.effect1_time != 0).then_some(EnvIcon::Dynamite)
            } else {
                None
            }
        }
        _ => None,
    }
}

/// Whether the local state allows awareness icons (alive, playing, not following / in limbo).
#[must_use]
pub fn env_awareness_allowed(viewer: &SpriteViewer, pm_flags: i32) -> bool {
    pm_flags & (PMF_LIMBO | PMF_FOLLOW) == 0 && viewer.team != Team::Spectator && viewer.health > 0
}

/// Latest camera from the cgame (`refdef`): origin, angles, `fov_x`, `fov_y`.
#[derive(Resource, Debug, Default, Clone, Copy)]
pub struct EnvAwarenessView(Option<(GVec3, GVec3, f32, f32)>);

/// Awareness icon images loaded from the VFS (`None` = procedural fallback).
#[derive(Resource, Default)]
pub struct EnvAwarenessIcons {
    vfs: Option<usize>,
    images: HashMap<String, Option<UiVfsImage>>,
}

/// Caches the latest `CameraUpdate` (the render events are per cgame frame).
fn track_env_view_system(frame: Res<LiveFrame>, mut view: ResMut<EnvAwarenessView>) {
    if !frame.active {
        view.0 = None;
        return;
    }
    for ev in &frame.output.render {
        if let etgold_cgame::CGameRenderEvent::CameraUpdate {
            origin,
            angles_deg,
            fov_x_deg,
            fov_y_deg,
            ..
        } = ev
        {
            view.0 = Some((*origin, *angles_deg, *fov_x_deg, *fov_y_deg));
        }
    }
}

/// Resolves the active HUD scale (`cg_hudScale` cvar / [`HudViewModel::hud_scale`]) so
/// environmental awareness icons scale consistently with the rest of the HUD.
#[must_use]
pub fn hazards_hud_scale(cvars: &CvarRegistry, hud: Option<&HudViewModel>) -> f32 {
    let cvar = cvars
        .get_f32("cg_hudScale")
        .filter(|s| s.is_finite() && *s > 0.0);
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

/// Draws the environmental awareness icons.
#[allow(clippy::too_many_arguments)]
pub fn render_env_awareness_system(
    mut contexts: EguiContexts,
    screen: Res<State<UiScreen>>,
    frame: Res<LiveFrame>,
    session: Res<ClientGameSession>,
    cvars: Res<CvarStore>,
    hud: Option<Res<HudViewModel>>,
    view: Res<EnvAwarenessView>,
    voice: Res<OverheadVoiceSprites>,
    time: Res<Time<Real>>,
    vfs: Option<Res<MapVfsResource>>,
    mut icons: ResMut<EnvAwarenessIcons>,
    mut images: ResMut<Assets<Image>>,
    mut ui_images: ResMut<UiVfsImages>,
    mut resolved_textures: Local<Vec<Option<egui::TextureId>>>,
    mut found: Local<Vec<(EnvIcon, GVec3, f32)>>,
) {
    if *screen.get() != UiScreen::InGame || !frame.active {
        return;
    }
    let cv = EnvAwarenessCvars::from_registry(&cvars.0);
    let Some((vieworg, angles, fov_x, fov_y)) = view.0 else {
        return;
    };
    if cv.flags == 0 {
        return;
    }
    let cg = &session.cgame;
    let ps = cg.prediction.predicted_player_state();
    let viewer = SpriteViewer::from_player_state(ps);
    if !env_awareness_allowed(&viewer, ps.pm_flags) {
        return;
    }
    let now = time.elapsed_secs_f64();

    found.clear();
    for ent in cg.interpolated_entities() {
        if ent.e_type == et::PLAYER && ent.client_num == frame.local_client_num {
            continue;
        }
        let dir = ent.origin - vieworg;
        let len = dir.length();
        if !(ENV_MIN_DISTANCE..=ENV_MAX_DISTANCE).contains(&len) {
            continue;
        }
        let is_player = ent.e_type == et::PLAYER;
        let team = if is_player {
            match cg.state.players.get(&ent.client_num) {
                Some(p) => p.team,
                None => continue, // `infoValid`
            }
        } else {
            Team::from_i32(ent.team_num)
        };
        let env = EnvEntity {
            e_type: ent.e_type,
            e_flags: ent.e_flags,
            team,
            weapon: ent.weapon,
            effect1_time: ent.state.effect1_time,
            modelindex2: ent.state.modelindex2,
            frame: ent.state.frame,
            powerups: ent.state.powerups,
            voice_sprite: is_player
                .then(|| voice.active(ent.client_num, now))
                .flatten(),
            primary: false,
        };
        if let Some(icon) = env_awareness_icon(&env, &viewer, cv.flags) {
            found.push((icon, dir, len));
        }
    }
    if found.is_empty() {
        return;
    }

    // Icon textures (VFS, else procedural), reusing scratch storage with zero HashMap allocation.
    let vfs_ptr = vfs.as_ref().map(|v| Arc::as_ptr(&v.vfs) as usize);
    if vfs_ptr != icons.vfs {
        icons.vfs = vfs_ptr;
        icons.images.clear();
    }
    resolved_textures.clear();
    for (icon, ..) in found.iter() {
        let shader = icon.shader();
        let cached = if let Some(entry) = icons.images.get(shader) {
            entry.as_ref()
        } else {
            let key = shader.to_ascii_lowercase();
            icons
                .images
                .entry(key)
                .or_insert_with(|| {
                    // Shared with the command map / popups (`sprites/landmine_*`,
                    // `gfx/limbo/cm_dynamite`, `sprites/objective`): decoded once per mount.
                    let v = vfs.as_deref()?;
                    let path = sprite_image_path(Some(v), shader);
                    ensure_ui_image(v, &path, &mut images, &mut ui_images)
                })
                .as_ref()
        };
        let tex_id = cached.map(|image| register_egui_image(&mut contexts, &image.egui_handle));
        resolved_textures.push(tex_id);
    }

    let Ok(ctx) = contexts.ctx_mut() else {
        return;
    };
    let content = ctx.content_rect();
    let hud_scale = hazards_hud_scale(&cvars.0, hud.as_deref());
    let vs = VirtualScreen::new(content.width(), content.height(), hud_scale);
    let (w, h) = (vs.virtual_width, vs.virtual_height);
    let center = GVec2::new(w * 0.5, h * 0.5);
    let painter = ctx.layer_painter(egui::LayerId::new(
        egui::Order::Background,
        egui::Id::new("etgold_env_awareness"),
    ));
    let to_screen = |p: GVec2| {
        egui::pos2(
            content.min.x + p.x * vs.scale,
            content.min.y + p.y * vs.scale,
        )
    };

    for ((icon, dir, len), tex_opt) in found.iter().zip(resolved_textures.iter().copied()) {
        let proj = project_env_icon(*dir, angles, fov_x, fov_y, w, h, cv.scale, cv.icon_size);
        let size = env_icon_size(*len, cv.icon_size);
        let p = proj.clamped;
        let rect = egui::Rect::from_min_size(to_screen(p), egui::vec2(size, size) * vs.scale);
        match tex_opt {
            Some(tex) => {
                painter.image(
                    tex,
                    rect,
                    egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                    egui::Color32::WHITE,
                );
            }
            None => {
                let (color, glyph) = icon.fallback();
                painter.circle(
                    rect.center(),
                    rect.width() * 0.5,
                    color,
                    egui::Stroke::new(1.0, egui::Color32::WHITE),
                );
                painter.text(
                    rect.center(),
                    egui::Align2::CENTER_CENTER,
                    glyph,
                    egui::FontId::proportional(rect.height() * 0.8),
                    egui::Color32::WHITE,
                );
            }
        }
        if let Some(angle) = edge_arrow_angle(center, &proj) {
            let (s, c) = angle.sin_cos();
            let fwd = egui::vec2(c, s);
            let side = egui::vec2(-s, c);
            let tip = rect.center() + fwd * (size * 0.5 + 6.0) * vs.scale;
            let base = tip - fwd * 5.0 * vs.scale;
            painter.add(egui::Shape::convex_polygon(
                vec![
                    tip,
                    base + side * 3.0 * vs.scale,
                    base - side * 3.0 * vs.scale,
                ],
                egui::Color32::WHITE,
                egui::Stroke::new(1.0, egui::Color32::BLACK),
            ));
        }
        let label = to_screen(GVec2::new(p.x + size * 0.5, p.y + size + 1.0));
        painter.text(
            label,
            egui::Align2::CENTER_TOP,
            format_distance(*len, cv.unit),
            egui::FontId::proportional(7.0 * vs.scale),
            egui::Color32::WHITE,
        );
    }
}

fn register_env_awareness_cvars_system(cvars: Option<ResMut<CvarStore>>) {
    if let Some(mut cvars) = cvars {
        register_env_awareness_cvars(&mut cvars.0);
    }
}

/// Environmental awareness plugin.
pub struct EnvAwarenessPlugin;

impl Plugin for EnvAwarenessPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<EnvAwarenessView>()
            .init_resource::<EnvAwarenessIcons>()
            .init_resource::<OverheadVoiceSprites>()
            .add_systems(Startup, register_env_awareness_cvars_system)
            .add_systems(Update, track_env_view_system)
            .add_systems(EguiPrimaryContextPass, render_env_awareness_system);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn viewer(team: Team, class: PlayerClass) -> SpriteViewer {
        SpriteViewer {
            team,
            class: Some(class),
            health: 100,
        }
    }

    #[test]
    fn angle_vectors_match_quake_axes() {
        let (f, r, u) = angle_vectors(GVec3::new(0.0, 90.0, 0.0));
        assert!((f - GVec3::Y).length() < 1e-5);
        assert!((r - GVec3::X).length() < 1e-5);
        assert!((u - GVec3::Z).length() < 1e-5);
    }

    #[test]
    fn centre_target_projects_to_screen_centre() {
        let p = project_env_icon(
            GVec3::new(500.0, 0.0, 0.0),
            GVec3::ZERO,
            90.0,
            73.74,
            640.0,
            480.0,
            0.8,
            14.0,
        );
        assert!((p.raw - GVec2::new(320.0, 240.0)).length() < 1e-3);
        assert_eq!(p.raw, p.clamped);
        assert_eq!(edge_arrow_angle(GVec2::new(320.0, 240.0), &p), None);
    }

    #[test]
    fn off_screen_targets_clamp_to_the_edges() {
        // Far to the left (+Y is left when facing +X).
        let left = project_env_icon(
            GVec3::new(100.0, 1000.0, 0.0),
            GVec3::ZERO,
            90.0,
            73.74,
            640.0,
            480.0,
            0.8,
            14.0,
        );
        assert!((left.clamped.x - (320.0 - 256.0)).abs() < 1e-3);
        let a = edge_arrow_angle(GVec2::new(320.0, 240.0), &left).unwrap();
        assert!(
            (a.abs() - std::f32::consts::PI).abs() < 0.1,
            "points left: {a}"
        );
        // Right edge leaves room for the icon.
        let right = project_env_icon(
            GVec3::new(100.0, -1000.0, 0.0),
            GVec3::ZERO,
            90.0,
            73.74,
            640.0,
            480.0,
            1.0,
            14.0,
        );
        assert!((right.clamped.x - 626.0).abs() < 1e-3);
    }

    #[test]
    fn landmine_behind_and_below_goes_to_the_bottom_edge() {
        // Eye at 40 units, mine on the floor 300 units behind.
        let p = project_env_icon(
            GVec3::new(-300.0, 0.0, -40.0),
            GVec3::ZERO,
            90.0,
            73.74,
            640.0,
            480.0,
            0.8,
            14.0,
        );
        assert!((p.clamped.y - (240.0 + 192.0)).abs() < 1e-3, "{p:?}");
        let a = edge_arrow_angle(GVec2::new(320.0, 240.0), &p).unwrap();
        assert!(
            (a - std::f32::consts::FRAC_PI_2).abs() < 0.1,
            "points down: {a}"
        );
    }

    #[test]
    fn icon_shrinks_with_distance_and_labels_units() {
        assert!((env_icon_size(0.0, 14.0) - 14.0).abs() < 1e-5);
        assert!((env_icon_size(1000.0, 14.0) - 7.0).abs() < 1e-5);
        assert!((env_icon_size(1900.0, 14.0) - 3.5).abs() < 1e-5);
        assert_eq!(format_distance(512.4, 0), "512");
        assert_eq!(format_distance(1000.0, 1), "25m");
        assert_eq!(format_distance(120.0, 2), "10ft");
    }

    #[test]
    fn spotted_landmines_and_armed_dynamite() {
        let me = viewer(Team::Allies, PlayerClass::Soldier);
        let mut mine = EnvEntity {
            e_type: et::MISSILE,
            team: Team::Axis,
            weapon: WeaponId::Landmine as i32,
            effect1_time: 1,
            ..default()
        };
        assert_eq!(
            env_awareness_icon(&mine, &me, 7),
            None,
            "unspotted enemy mine"
        );
        mine.modelindex2 = 1;
        assert_eq!(
            env_awareness_icon(&mine, &me, 7),
            Some(EnvIcon::Landmine(Team::Axis))
        );
        assert_eq!(
            env_awareness_icon(&mine, &me, ENV_PRIMARY | ENV_ITEMS),
            None
        );
        mine.effect1_time = 0;
        assert_eq!(env_awareness_icon(&mine, &me, 7), None, "unarmed");
        mine.effect1_time = 1;
        mine.team = Team::Allies;
        assert_eq!(
            env_awareness_icon(&mine, &me, 7),
            None,
            "friendly mines are harmless"
        );
        let dyn_ = EnvEntity {
            e_type: et::MISSILE,
            weapon: WeaponId::Dynamite as i32,
            effect1_time: 12345,
            ..default()
        };
        assert_eq!(env_awareness_icon(&dyn_, &me, 7), Some(EnvIcon::Dynamite));
    }

    #[test]
    fn requests_show_to_the_class_that_can_answer() {
        let call = EnvEntity {
            e_type: et::PLAYER,
            team: Team::Allies,
            voice_sprite: Some(VOICE_MEDIC_SHADER),
            ..default()
        };
        assert_eq!(
            env_awareness_icon(&call, &viewer(Team::Allies, PlayerClass::Medic), 7),
            Some(EnvIcon::Voice(VOICE_MEDIC_SHADER.to_owned()))
        );
        assert_eq!(
            env_awareness_icon(&call, &viewer(Team::Allies, PlayerClass::FieldOps), 7),
            None
        );
        assert_eq!(
            env_awareness_icon(&call, &viewer(Team::Axis, PlayerClass::Medic), 7),
            None
        );
    }

    #[test]
    fn objectives_follow_class_and_team() {
        let eng = viewer(Team::Allies, PlayerClass::Engineer);
        let wall = EnvEntity {
            e_type: et::EXPLOSIVE_INDICATOR,
            team: Team::Axis,
            ..default()
        };
        assert_eq!(env_awareness_icon(&wall, &eng, 7), Some(EnvIcon::Destroy));
        assert_eq!(
            env_awareness_icon(&wall, &viewer(Team::Allies, PlayerClass::Soldier), 7),
            None
        );
        let primary = EnvEntity {
            primary: true,
            ..wall
        };
        assert_eq!(env_awareness_icon(&primary, &eng, 7), Some(EnvIcon::Attack));
        let tank = EnvEntity {
            e_type: et::TANK_INDICATOR,
            team: Team::Allies,
            ..default()
        };
        assert_eq!(env_awareness_icon(&tank, &eng, 7), Some(EnvIcon::Escort));
    }

    #[test]
    fn hidden_when_dead_spectating_or_in_limbo() {
        let me = viewer(Team::Allies, PlayerClass::Soldier);
        assert!(env_awareness_allowed(&me, 0));
        assert!(!env_awareness_allowed(&me, PMF_LIMBO));
        assert!(!env_awareness_allowed(&me, PMF_FOLLOW));
        assert!(!env_awareness_allowed(&SpriteViewer { health: 0, ..me }, 0));
        assert!(!env_awareness_allowed(
            &viewer(Team::Spectator, PlayerClass::Soldier),
            0
        ));
    }

    #[test]
    fn hazards_honors_cg_hud_scale() {
        let mut reg = CvarRegistry::new();
        let _ = reg.register_f32("cg_hudScale", 1.4, CvarFlags::ARCHIVE);
        assert!((hazards_hud_scale(&reg, None) - 1.4).abs() < 1e-4);
        let vs = VirtualScreen::new(1920.0, 1080.0, hazards_hud_scale(&reg, None));
        let base = VirtualScreen::new(1920.0, 1080.0, 1.0);
        assert!((vs.scale - base.scale * 1.4).abs() < 1e-3);
    }
}
