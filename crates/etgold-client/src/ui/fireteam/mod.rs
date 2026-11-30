//! Fireteams (ET:Legacy `cg_fireteamoverlay.c`, `cg_fireteams.c`, `cg_servercmds.c`,
//! `cg_draw.c` `CG_DrawVote`, `cg_players.c` fireteam sprites).
//!
//! * Live fireteam overlay from `CS_FIRETEAMS` + `tinfo`: health, area names from the
//!   [`crate::ui::command_map::LocationTable`] (location files / `target_location`, grid
//!   fallback), `cg_fireteamOverlayStyle` `FT_*` flags, `cg_fireteamNameMaxChars` /
//!   `cg_fireteamNameAlign`, `cg_locations` / `cg_locationMaxChars`.
//! * `invitation` / `proposition` / `application` / `aft` / `aftc` / `aftj` prompts answered with
//!   `vote yes` / `vote no` (the vote keys, keyboard-only), and their status replies.
//! * `mp_fireteammsg` / `mp_fireteamadmin`: keyboard menus (`cg_fireteams.c` `ftMenuMode`,
//!   letters or `cg_quickMessageAlt` digits) drawn by the quick-message menu without releasing
//!   mouse look, plus `mp_fireteamwindow` for the mouse-driven window.
//! * `selectbuddy <0..7|-1|-2>` selection and overhead fireteam sprites (`cg_fireteamSprites`,
//!   `cg_fireteamSpritesColor`, `cg_fireteamSpritesColorSelected`).

mod menus;
mod model;
mod overlay;
#[cfg(test)]
mod tests;

use bevy::prelude::*;
use bevy_egui::EguiPrimaryContextPass;

use crate::ui::virtual_screen::VRect;

pub use etgold_cgame::objectives::{FIRETEAM_NAMES_ALLIES, FIRETEAM_NAMES_AXIS};
pub use menus::{
    FIRETEAM_MESSAGES, FT_ADMIN_LIST_MAX, FT_ADMIN_MENU, FT_MSG_MENU, fireteam_admin_menus,
    fireteam_message_menus,
};
pub use model::{
    FIRETEAM_COMMANDS, FireteamNotice, FireteamPromptKind, FireteamRow, FireteamTable,
    FireteamUiState, align_name, apply_selectbuddy, build_rows, fireteam_of,
    handle_fireteam_system, parse_color, parse_fireteam_cs, parse_fireteam_notice, prompt_text,
    register_fireteam_system, selected_buddy_string, sorted_members, status_color,
    track_fireteam_configstrings_system, truncate_visible, vsay_buddy_command,
};
pub use overlay::{
    FireteamRenderCache, fireteam_hud_scale, fireteam_sprite_z_offset, render_fireteam_system,
    rows_signature, viewport_to_egui_pos,
};

/// Compact `fireteam` HUD component rectangle (640x480 virtual; auto-fits active members).
pub const FIRETEAM_RECT: VRect = VRect::new(10.0, 10.0, 210.0, 76.0);
/// Stock `votetext` rectangle, also used for fireteam prompts.
pub const PROMPT_RECT: VRect = VRect::new(4.0, 202.0, 278.0, 28.0);
/// `MAX_FIRETEAM_MEMBERS` (ET:Legacy).
pub const MAX_FIRETEAM_MEMBERS: usize = 8;

/// `FT_LATCHED_CLASS`: show the class the member will respawn as.
pub const FT_LATCHED_CLASS: i32 = 1;
pub const FT_NO_HEADER: i32 = 1 << 1;
pub const FT_COLORLESS_NAME: i32 = 1 << 2;
/// `FT_STATUS_COLOR_NAME`: name coloured by health status.
pub const FT_STATUS_COLOR_NAME: i32 = 1 << 3;
/// `FT_STATUS_COLOR_ROW`: row background coloured by health status.
pub const FT_STATUS_COLOR_ROW: i32 = 1 << 4;
/// `FT_SPAWN_POINT`: selected spawn point (local player).
pub const FT_SPAWN_POINT: i32 = 1 << 5;
/// `FT_SPAWN_POINT_LOC`: spawn point instead of the location.
pub const FT_SPAWN_POINT_LOC: i32 = 1 << 6;
pub const FT_HEALTH_TEXT: i32 = 1 << 8;
pub const FT_MINI_HEALTH_BAR: i32 = 1 << 9;

/// `MAX_FIRETEAMS`.
pub const MAX_FIRETEAMS: u16 = 12;

/// Bevy plugin wiring fireteam configstring tracking, commands, and HUD overlay rendering.
pub struct FireteamPlugin;

impl Plugin for FireteamPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<FireteamUiState>()
            .init_resource::<FireteamTable>()
            .add_systems(Startup, register_fireteam_system)
            .add_systems(
                Update,
                (
                    track_fireteam_configstrings_system,
                    handle_fireteam_system
                        .after(track_fireteam_configstrings_system)
                        .after(crate::cmd::CmdSystems::Execute),
                ),
            )
            .add_systems(EguiPrimaryContextPass, render_fireteam_system);
    }
}
