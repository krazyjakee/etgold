//! HUD components driven straight from the live snapshot (ET:Legacy
//! `cg_draw_hud.c` `CG_DrawWeapRecharge` / `CG_CalcPowerState`, `CG_DrawSkills` /
//! `CG_DrawSkillBar` / `CG_ClassSkillForPosition`, `CG_DrawRank`, `CG_DrawPlayerSprint`,
//! `CG_DrawPlayerBreath`, `CG_DrawWeaponCharge`, `CG_DrawClipBar`; `cg_newDraw.c`
//! `CG_DrawCursorHintText`; `cg_draw.c` `CG_DrawBannerPrint`; `cg_event.c` `CG_MortarImpact` /
//! `CG_MortarMiss`; `cg_ents.c` artillery requests):
//!
//! * the class charge bar follows `cg.snap->ps` (the followed player while spectating), the
//!   per-team `CS_CHARGETIMES`, and turns red while the charge is below the current ability's
//!   cost (`chargeTimeCoeff`), with the cost needle,
//! * `statsdisplay` draws the three class skill columns (class skill, Battle Sense, Light /
//!   Heavy Weapons) with stars, greying out levels the server disabled in `CS_UPGRADERANGE`,
//! * the `banner` component shows `bp` bannerprints top-centre (`cg_bannerTime`) instead of the
//!   chat log,
//! * `ranktext`, `cursorhintstext`, `sprinttext`, `breathtext`, `weaponchargetext` and
//!   `clipbar` render when enabled in the HUD layout,
//! * [`MortarTracker`] records `EV_MORTAR_IMPACT` / `EV_MORTAR_MISS` of the followed Soldier,
//!   the last mortar fire angles and team artillery requests for the mortar reticle
//!   ([`crate::ui::overlays`]) and the compass / automap ([`crate::ui::compass`]).

use bevy::prelude::*;

use crate::ui::state::{CvarStore, HudViewModel};

mod charge;
mod live;
mod mortar;
mod nodes;
mod skills;

pub use charge::charge_bar_color;
pub(crate) use live::update_hud_extras_state_system;
pub use live::{HudExtrasState, clip_fraction};
pub use mortar::{MortarImpactMarker, MortarReticleMarkers, MortarTracker, is_set_mortar};
use nodes::{
    HudExtrasImagesLoader, load_hud_extras_images_system, should_load_hud_extras_images,
    spawn_hud_extras_system, update_extra_texts_system, update_hud_extras_nodes_system,
};
pub use skills::skill_available;

/// `SPRINTTIME`.
const SPRINTTIME: f32 = 20_000.0;

/// `NUM_SKILL_LEVELS - 1`.
const SKILL_BLOCKS: usize = 4;

/// `cgs.media.skillPics[SK_*]`.
pub const SKILL_PICS: [&str; 7] = [
    "gfx/limbo/ic_battlesense",
    "gfx/limbo/ic_engineer",
    "gfx/limbo/ic_medic",
    "gfx/limbo/ic_fieldops",
    "gfx/limbo/ic_lightweap",
    "gfx/limbo/ic_soldier",
    "gfx/limbo/ic_covertops",
];
/// `cgs.media.limboStar_roll` (the top half is the lit star).
pub const SKILL_STAR: &str = "gfx/limbo/skill_roll";
/// `cgs.media.mortarTarget`.
pub const MORTAR_TARGET: &str = "gfx/limbo/mort_target";
/// `cgs.media.mortarTargetArrow`.
pub const MORTAR_TARGET_ARROW: &str = "gfx/limbo/mort_targetarrow";

/// `rankTable[team][rank].miniNames` (`bg_misc.c`), `[Axis, Allies]`.
pub const RANK_MINI_NAMES: [[&str; 11]; 2] = [
    [
        "Stz", "Otz", "Gfr", "Fwb", "Ltn", "Hpt", "Mjr", "Obs", "GMj", "GLt", "Gen",
    ],
    [
        "Pvt", "PFC", "Cpl", "Sgt", "Lt", "Cpt", "Maj", "Cnl", "BGn", "LtG", "Gen",
    ],
];

/// Latest `bp` bannerprint (`cg.bannerPrint`, `cg.bannerPrintTime`).
#[derive(Resource, Debug, Clone, Default, PartialEq)]
pub struct BannerPrint {
    /// Text (Quake colour codes, `\n` line breaks).
    pub text: String,
    /// Real time (ms) the banner arrived, `None` when cleared.
    pub start_ms: Option<f64>,
}

/// Removes the banner `ChatEntry` rows the view-model bridge appends for `bp` (they render in
/// the `banner` component instead of the chat log).
pub fn strip_banner_chat(hud: &mut HudViewModel, banner: &str) -> bool {
    let before = hud.chat_log.len();
    hud.chat_log
        .retain(|c| !(c.sender.is_empty() && c.message == banner));
    hud.chat_log.len() != before
}

/// Registers the cvars read here.
pub fn register_hud_extras_cvars(reg: &mut etgold_cvar::CvarRegistry) {
    let _ = reg.register_i32("cg_bannerTime", 10_000, etgold_cvar::CvarFlags::ARCHIVE);
}

/// Plugin for the snapshot-driven HUD extras.
pub struct HudExtrasPlugin;

impl Plugin for HudExtrasPlugin {
    fn build(&self, app: &mut App) {
        if let Some(mut cvars) = app.world_mut().get_resource_mut::<CvarStore>() {
            register_hud_extras_cvars(&mut cvars.0);
        }
        app.init_resource::<HudExtrasState>()
            .init_resource::<MortarTracker>()
            .init_resource::<BannerPrint>()
            .init_resource::<HudExtrasImagesLoader>()
            .add_systems(
                Startup,
                spawn_hud_extras_system.after(crate::ui::hud::spawn_hud_system),
            )
            .add_systems(
                Update,
                (
                    load_hud_extras_images_system
                        .run_if(should_load_hud_extras_images)
                        .after(crate::ui::vfs_assets::load_ui_vfs_assets_system)
                        .before(crate::ui::vfs_assets::apply_vfs_image_slots_system),
                    update_hud_extras_state_system
                        .before(crate::ui::hud::update_hud_feeds_system)
                        .before(crate::ui::hud::update_hud_metrics_system),
                    update_hud_extras_nodes_system
                        .after(update_hud_extras_state_system)
                        .before(crate::ui::vfs_assets::apply_vfs_image_slots_system),
                    update_extra_texts_system
                        .after(update_hud_extras_state_system)
                        .before(crate::ui::hud::layout_hud_system),
                ),
            );
    }
}

#[cfg(test)]
mod tests;
