//! Class & weapon context overlays: cursor hints + action progress bar, scoped
//! rifle / binocular / mortar reticles, weapon icon flash, powerup & objective-carried icons
//! and the underwater breath bar.
//!
//! ET:Legacy references: `cg_newDraw.c` `CG_DrawCursorhint` / `CG_DrawCursorHintBar`,
//! `cg_draw.c` `CG_DrawScopedReticle` / `CG_DrawBinocReticle` / `CG_DrawMortarReticle`,
//! `cg_draw_hud.c` `CG_DrawGunIcon` / `CG_DrawPowerUps` / `CG_DrawBreathBar`.
//!
//! HUD elements are parented to [`HudRoot`] and placed through the HUD layout registry
//! (`cursorhints`, `cursorhintsbar`, `powerups`, `breathbar`); the reticles live in their own
//! root below the HUD so they stay visible with `cg_draw2D 0` (ET:Legacy draws the crosshair /
//! reticle without the 2D HUD) while the HUD panels still draw over the scope masks.

use bevy::prelude::*;
use bevy::ui_render::prelude::UiMaterialPlugin;
use etgold_cvar::{CvarFlags, CvarRegistry};
use etgold_physics::pmove::{HOLDBREATHTIME, TEAM_SPECTATOR};
use etgold_physics::weapon::WeaponState;
use etgold_physics::PmFlags;

use crate::bridge::viewmodels::PMF_LIMBO;
use crate::ui::state::CvarStore;
use crate::ui::virtual_screen::VRect;

mod cursor_hint;
mod hud_nodes;
mod reticle;
mod reticle_nodes;
mod scope_material;

pub use cursor_hint::{
    CursorHintInput, CursorHintResolver, HintIcon, ResolvedCursorHint, cursor_hint_icon,
    cursor_hint_progress, cursor_hint_pulse, cursor_hint_visible, hint, resolve_local_cursor_hint,
};
pub use reticle::{
    MORTAR_REQUEST_SLOTS, QuadKind, Reticle, ReticleInputs, ReticleQuad, ScopeStyle,
    binocular_reticle_quads, mortar_reticle_quads, reticle_for, scope_reticle_quads, scope_style,
    select_reticle_weapon,
};
pub use scope_material::{
    RETICLE_BINOC, RETICLE_SCOPE, SCOPE_FLAG_SHOW_DOT, SCOPE_FLAG_SHOW_STADIA,
    SCOPE_FLAG_SHOW_ZOOM_ARC, SCOPE_MODE_BINOC, SCOPE_MODE_SCOPE, SCOPE_RETICLE_SHADER_HANDLE,
    SCOPE_RETICLE_SHADER_SOURCE, ScopeReticleMaterial, ScopeReticleUniform, format_compass_bearing,
    optical_magnification, zoom_progress_fraction,
};
use hud_nodes::{
    load_overlay_images_system, resolve_cursor_hint_system, spawn_overlays_system,
    update_hud_overlays_system,
};
use reticle_nodes::{update_gpu_scope_optics_system, update_reticle_system};

/// Powerup slots (`powerup_t`).
pub mod pw {
    /// `PW_INVULNERABLE` (spawn shield).
    pub const INVULNERABLE: usize = 1;
    /// `PW_REDFLAG` (carrying the Allied objective).
    pub const REDFLAG: usize = 5;
    /// `PW_BLUEFLAG` (carrying the Axis objective).
    pub const BLUEFLAG: usize = 6;
    /// `PW_OPS_DISGUISED`.
    pub const OPS_DISGUISED: usize = 7;
    /// `PW_ADRENALINE`.
    pub const ADRENALINE: usize = 11;
}

const TEAM_AXIS: i32 = 1;
const WEAPON_RAISING: i32 = WeaponState::Raising as i32;
const WEAPON_DROPPING: i32 = WeaponState::Dropping as i32;
const WEAPON_DROPPING_TORELOAD: i32 = WeaponState::DroppingToReload as i32;
const WEAPON_FIRING: i32 = WeaponState::Firing as i32;
const WEAPON_FIRINGALT: i32 = WeaponState::FiringAlt as i32;
const WEAPON_RELOADING: i32 = WeaponState::Reloading as i32;
/// `CURSORHINT_SCALE`.
const CURSORHINT_SCALE: f32 = 10.0;
/// `CH_DIST` (`bg_public.h`): max local cursor-hint fallback trace distance.
const CH_DIST: f32 = 100.0;
/// `CH_LADDER_DIST` (`bg_public.h`).
const CH_LADDER_DIST: f32 = 100.0;
/// `CH_WATER_DIST` (`bg_public.h`).
const CH_WATER_DIST: f32 = 100.0;
/// `CH_KNIFE_DIST` (`bg_public.h`).
const CH_KNIFE_DIST: f32 = 48.0;
/// `CG_CheckForCursorHints` knife-hint fade lifetime in ms.
const CH_KNIFE_FADE_MS: i32 = 100;
/// `STATE_INVISIBLE` (`entState_t`).
const STATE_INVISIBLE: i32 = 1;
/// `STATE_UNDERCONSTRUCTION` (`entState_t`).
const STATE_UNDERCONSTRUCTION: i32 = 2;
/// `PMF_LADDER`.
const PMF_LADDER: i32 = PmFlags::LADDER.bits() as i32;

/// Linear RGBA interpolation (`BAR_LERP_COLOR`).
#[must_use]
pub fn lerp_rgba(from: [f32; 4], to: [f32; 4], t: f32) -> [f32; 4] {
    let t = t.clamp(0.0, 1.0);
    std::array::from_fn(|i| from[i] + (to[i] - from[i]) * t)
}

/// Breath bar fill (`stats[STAT_AIRLEFT] / HOLDBREATHTIME`).
#[must_use]
pub fn breath_fraction(air_left_ms: i32) -> f32 {
    (air_left_ms as f32 / HOLDBREATHTIME as f32).clamp(0.0, 1.0)
}

/// Breath bar shown for a living, non-spectating player losing air (underwater).
#[must_use]
pub const fn breath_visible(team: i32, health: i32, air_left_ms: i32) -> bool {
    team != TEAM_SPECTATOR && health > 0 && air_left_ms < HOLDBREATHTIME
}

/// `CG_DrawPowerUps`: `(icon, adrenaline pulse)`.
#[must_use]
pub fn powerup_icon(powerups: &[i32], team: i32, pm_flags: i32) -> Option<(&'static str, bool)> {
    let pw = |i: usize| powerups.get(i).copied().unwrap_or(0);
    if team == TEAM_SPECTATOR {
        None
    } else if pw(pw::REDFLAG) != 0 || pw(pw::BLUEFLAG) != 0 {
        Some(("sprites/objective", false))
    } else if pw(pw::OPS_DISGUISED) != 0 {
        Some((
            if team == TEAM_AXIS {
                "sprites/uniform_allied_hud"
            } else {
                "sprites/uniform_axis_hud"
            },
            false,
        ))
    } else if pw(pw::ADRENALINE) > 0 {
        Some(("gfx/hud/adrenaline", true))
    } else if pw(pw::INVULNERABLE) != 0 && pm_flags & PMF_LIMBO == 0 {
        Some(("sprites/shield", false))
    } else {
        None
    }
}

/// `CG_DrawGunIcon` style `1`: yellow while switching / reloading, red while firing.
#[must_use]
pub fn weapon_flash_color(style: i32, weaponstate: i32, main: [f32; 4]) -> [f32; 4] {
    if style & 1 == 0 {
        return main;
    }
    let rgb = match weaponstate {
        WEAPON_RAISING | WEAPON_DROPPING | WEAPON_DROPPING_TORELOAD | WEAPON_RELOADING => {
            [1.0, 1.0, 0.0]
        }
        WEAPON_FIRING | WEAPON_FIRINGALT => [1.0, 0.0, 0.0],
        _ => [main[0], main[1], main[2]],
    };
    [rgb[0], rgb[1], rgb[2], main[3]]
}

/// Every VFS image the overlays may use.
fn overlay_image_paths() -> Vec<&'static str> {
    let mut out = vec![
        RETICLE_SCOPE,
        RETICLE_BINOC,
        "sprites/objective",
        "sprites/uniform_allied_hud",
        "sprites/uniform_axis_hud",
        "gfx/hud/adrenaline",
        "sprites/shield",
    ];
    for hint_type in 0..=hint::NO_DARM_FIRST_REVIVE {
        if let HintIcon::Paths(paths) = cursor_hint_icon(hint_type) {
            for p in paths {
                if !out.contains(p) {
                    out.push(p);
                }
            }
        }
    }
    out
}

/// Registers the overlay cvars.
pub fn register_overlay_cvars(reg: &mut CvarRegistry) {
    let _ = reg.register_i32("cg_cursorHints", 1, CvarFlags::ARCHIVE);
    let _ = reg.register_i32("cg_cursorHintsFade", 50, CvarFlags::ARCHIVE);
    let _ = reg.register_f32("cg_cursorHintsAlpha", 1.0, CvarFlags::ARCHIVE);
    let _ = reg.register_i32("cg_scopeOptics", 1, CvarFlags::ARCHIVE);
    let _ = reg.register_i32("cg_scopeReticleStyle", 0, CvarFlags::ARCHIVE);
    let _ = reg.register("cg_scopeReticleColor", "#000000FF", CvarFlags::ARCHIVE);
    let _ = reg.register("cg_scopeReticleDotColor", "#000000FF", CvarFlags::ARCHIVE);
    let _ = reg.register_f32("cg_scopeReticleLineThickness", 2.0, CvarFlags::ARCHIVE);
    let _ = reg.register_f32("cg_scopeReticleDotThickness", 2.0, CvarFlags::ARCHIVE);
    let _ = reg.register_f32("cg_zoomDefaultSniper", 20.0, CvarFlags::ARCHIVE);
    let _ = reg.register_f32("cg_scopedSensitivityScaler", 0.6, CvarFlags::ARCHIVE);
}

#[derive(Component)]
struct CursorHintIcon;
#[derive(Component)]
struct CursorHintBar;
#[derive(Component)]
struct CursorHintBarFill;
#[derive(Component)]
struct PowerupIcon;
#[derive(Component)]
struct BreathBar;
#[derive(Component)]
struct BreathBarFill;
/// Full-screen reticle layer (below the HUD) for classic VFS reticles and mortar scales.
#[derive(Component)]
pub struct ReticleRoot;
/// Full-screen GPU SDF optics layer (below the HUD) for enhanced sniper scope & binoculars.
#[derive(Component)]
struct ScopeGpuRoot;
#[derive(Component)]
struct ScopeGpuSurface;
#[derive(Component)]
struct ScopeZoomLabel;
#[derive(Component)]
struct ScopeBearingLabel;

const CURSORHINT_RECT: VRect = VRect::new(296.0, 260.0, 48.0, 48.0);
const CURSORHINTBAR_RECT: VRect = VRect::new(296.0, 316.0, 48.0, 8.0);
const POWERUPS_RECT: VRect = VRect::new(600.0, 344.0, 36.0, 36.0);
const BREATHBAR_RECT: VRect = VRect::new(4.0, 388.0, 12.0, 72.0);
/// Warm muted brass colour for etched optical rim readouts (magnification, bearing).
const OPTICS_READOUT_COLOR: Color = Color::srgba(0.84, 0.78, 0.64, 0.86);

fn abs_node() -> Node {
    Node {
        position_type: PositionType::Absolute,
        ..default()
    }
}

/// Context overlays plugin.
pub struct ContextOverlaysPlugin;

impl Plugin for ContextOverlaysPlugin {
    fn build(&self, app: &mut App) {
        if let Some(mut cvars) = app.world_mut().get_resource_mut::<CvarStore>() {
            register_overlay_cvars(&mut cvars.0);
        }
        if let Some(mut shaders) = app.world_mut().get_resource_mut::<Assets<Shader>>() {
            let shader = Shader::from_wgsl(
                SCOPE_RETICLE_SHADER_SOURCE,
                "embedded://etgold_client/scope_reticle.wgsl",
            );
            let _ = shaders.insert(&SCOPE_RETICLE_SHADER_HANDLE, shader);
        }
        // `UiMaterialPlugin` needs the asset server; headless apps keep the classic quad fallback.
        if app.world().contains_resource::<AssetServer>()
            && !app.is_plugin_added::<UiMaterialPlugin<ScopeReticleMaterial>>()
        {
            app.add_plugins(UiMaterialPlugin::<ScopeReticleMaterial>::default());
        }
        app.init_resource::<ResolvedCursorHint>()
            .add_plugins(crate::ui::hud_extras::HudExtrasPlugin);
        app.add_systems(
            Startup,
            spawn_overlays_system.after(crate::ui::hud::spawn_hud_system),
        )
        .add_systems(
            Update,
            (
                load_overlay_images_system
                    .after(crate::ui::vfs_assets::load_ui_vfs_assets_system)
                    .before(crate::ui::vfs_assets::apply_vfs_image_slots_system),
                resolve_cursor_hint_system
                    .before(crate::ui::hud_extras::update_hud_extras_state_system),
                update_hud_overlays_system
                    .after(crate::ui::hud::update_hud_decor_system)
                    .after(resolve_cursor_hint_system)
                    .before(crate::ui::hud::layout_hud_system),
                update_reticle_system,
                update_gpu_scope_optics_system,
            ),
        );
    }
}

#[cfg(test)]
mod tests;
