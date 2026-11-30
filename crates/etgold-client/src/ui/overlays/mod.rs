//! Class & weapon context overlays: cursor hints + action progress bar, scoped
//! rifle / binocular / mortar reticles, weapon icon flash, powerup & objective-carried icons,
//! and the underwater breath bar.
//!
//! ET:Legacy references: `cg_newDraw.c` `CG_DrawCursorhint` / `CG_DrawCursorHintBar`,
//! `cg_draw.c` `CG_DrawScopedReticle` / `CG_DrawBinocReticle` / `CG_DrawMortarReticle`,
//! `cg_draw_hud.c` `CG_DrawGunIcon` / `CG_DrawPowerUps` / `CG_DrawBreathBar`.

mod cursor_hint;
mod reticle_quads;
mod scope_gpu;
mod systems;
#[cfg(test)]
mod tests;

use bevy::prelude::*;
use bevy::ui_render::prelude::UiMaterialPlugin;
use etgold_physics::PmFlags;

pub use cursor_hint::{
    CursorHintInput, CursorHintResolver, HintIcon, ResolvedCursorHint, breath_fraction,
    breath_visible, cursor_hint_icon, cursor_hint_progress, cursor_hint_pulse, cursor_hint_visible,
    lerp_rgba, powerup_icon, resolve_local_cursor_hint, weapon_flash_color,
};
pub use etgold_physics::HOLDBREATHTIME;
pub use reticle_quads::{
    MORTAR_REQUEST_SLOTS, QuadKind, Reticle, ReticleInputs, ReticleQuad, ScopeStyle,
    binocular_reticle_quads, mortar_reticle_quads, reticle_for, scope_reticle_quads, scope_style,
    select_reticle_weapon,
};
pub use scope_gpu::{
    RETICLE_BINOC, RETICLE_SCOPE, SCOPE_FLAG_SHOW_DOT, SCOPE_FLAG_SHOW_STADIA,
    SCOPE_FLAG_SHOW_ZOOM_ARC, SCOPE_MODE_BINOC, SCOPE_MODE_SCOPE, SCOPE_RETICLE_SHADER_HANDLE,
    SCOPE_RETICLE_SHADER_SOURCE, ScopeReticleMaterial, ScopeReticleUniform, format_compass_bearing,
    optical_magnification, zoom_progress_fraction,
};
pub use systems::{ReticleRoot, register_overlay_cvars};

#[cfg(test)]
use cursor_hint::CH_KNIFE_FADE_MS;
#[cfg(test)]
use reticle_quads::{BLACK, centred};
#[cfg(test)]
use systems::{overlay_image_paths, same_reticle_topology};

/// `hintType_t` values (`bg_public.h`), re-exported from [`etgold_cgame::cursor_hints`].
pub mod hint {
    use etgold_cgame::cursor_hints as h;

    pub const NONE: i32 = h::HINT_NONE;
    pub const FORCENONE: i32 = h::HINT_FORCENONE;
    pub const ACTIVATE: i32 = h::HINT_ACTIVATE;
    pub const DOOR: i32 = h::HINT_DOOR;
    pub const DOOR_ROTATING: i32 = h::HINT_DOOR_ROTATING;
    pub const DOOR_LOCKED: i32 = h::HINT_DOOR_LOCKED;
    pub const DOOR_ROTATING_LOCKED: i32 = h::HINT_DOOR_ROTATING_LOCKED;
    pub const MG42: i32 = h::HINT_MG42;
    pub const BREAKABLE: i32 = h::HINT_BREAKABLE;
    pub const BREAKABLE_DYNAMITE: i32 = h::HINT_BREAKABLE_DYNAMITE;
    pub const CHAIR: i32 = h::HINT_CHAIR;
    pub const HEALTH: i32 = h::HINT_HEALTH;
    pub const KNIFE: i32 = h::HINT_KNIFE;
    pub const LADDER: i32 = h::HINT_LADDER;
    pub const BUTTON: i32 = h::HINT_BUTTON;
    pub const WATER: i32 = h::HINT_WATER;
    pub const WEAPON: i32 = h::HINT_WEAPON;
    pub const AMMO: i32 = h::HINT_AMMO;
    pub const POWERUP: i32 = h::HINT_POWERUP;
    pub const BUILD: i32 = h::HINT_BUILD;
    pub const DISARM: i32 = h::HINT_DISARM;
    pub const REVIVE: i32 = h::HINT_REVIVE;
    pub const DYNAMITE: i32 = h::HINT_DYNAMITE;
    pub const CONSTRUCTIBLE: i32 = h::HINT_CONSTRUCTIBLE;
    pub const UNIFORM: i32 = h::HINT_UNIFORM;
    pub const LANDMINE: i32 = h::HINT_LANDMINE;
    pub const TANK: i32 = h::HINT_TANK;
    pub const SATCHELCHARGE: i32 = h::HINT_SATCHELCHARGE;
    pub const RESTRICTED: i32 = h::HINT_RESTRICTED;
    pub const BAD_USER: i32 = h::HINT_BAD_USER;
    pub const COMPLETED: i32 = h::HINT_COMPLETED;
    pub const NO_DARM_FIRST_REVIVE: i32 = h::HINT_NO_DARM_FIRST_REVIVE;
}

/// Powerup slots (`powerup_t`), re-exported from [`etgold_cgame::entity_const`].
pub mod pw {
    pub use etgold_cgame::entity_const::{
        PW_ADRENALINE as ADRENALINE, PW_BLUEFLAG as BLUEFLAG, PW_INVULNERABLE as INVULNERABLE,
        PW_OPS_DISGUISED as OPS_DISGUISED, PW_REDFLAG as REDFLAG,
    };
}

const PMF_FOLLOW: i32 = PmFlags::FOLLOW.bits() as i32;
const PMF_LIMBO: i32 = PmFlags::LIMBO.bits() as i32;
const WEAPON_RAISING: i32 = 1;
const WEAPON_DROPPING: i32 = 3;
const WEAPON_DROPPING_TORELOAD: i32 = 4;
const WEAPON_FIRING: i32 = 7;
const WEAPON_FIRINGALT: i32 = 8;
const WEAPON_RELOADING: i32 = 9;

/// Registers the cursor hints, reticles, powerups, and breath bar.
pub struct ContextOverlaysPlugin;

impl Plugin for ContextOverlaysPlugin {
    fn build(&self, app: &mut App) {
        if let Some(mut cvars) = app
            .world_mut()
            .get_resource_mut::<crate::ui::state::CvarStore>()
        {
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
            .add_plugins(crate::ui::hud_extras::HudExtrasPlugin)
            .add_systems(
                Startup,
                systems::spawn_overlays_system.after(crate::ui::hud::spawn_hud_system),
            )
            .add_systems(
                Update,
                (
                    systems::load_overlay_images_system
                        .after(crate::ui::vfs_assets::load_ui_vfs_assets_system)
                        .before(crate::ui::vfs_assets::apply_vfs_image_slots_system),
                    systems::resolve_cursor_hint_system
                        .before(crate::ui::hud_extras::update_hud_extras_state_system),
                    systems::update_hud_overlays_system
                        .after(crate::ui::hud::update_hud_decor_system)
                        .after(systems::resolve_cursor_hint_system)
                        .before(crate::ui::hud::layout_hud_system),
                    systems::update_reticle_system,
                    systems::update_gpu_scope_optics_system,
                ),
            );
    }
}
