//! Match Scoreboard (`Tab`) and end-of-round awards.
//!
//! Layout follows the classic W:ET scoreboard: two Axis / Allies header cards with the stock
//! faction flags (`gfx/limbo/flag_*`) and class icons (`gfx/limbo/ic_*`) loaded from the VFS.
//! While connected, rows come straight from the cgame `sc0` / `sc1` scores (`CG_DrawPlayer_*`
//! columns: fireteam, rank, XP, time, lives, ping / BOT, ready); offline the
//! [`ScoreboardViewModel`] is shown. At intermission the `CS_ENDGAME_STATS` awards from the
//! [`crate::ui::debriefing`] are listed. The fireteam overlay lives in [`crate::ui::fireteam`].
//! Holding `+scores` asks the server for fresh `sc0` / `sc1` with `score`
//! ([`request_scores_system`]).

mod draw;
mod model;
#[cfg(test)]
mod tests;

#[cfg(doc)]
use crate::ui::state::ScoreboardViewModel;

pub use draw::{SbIcons, ScoreboardScrollState, render_scoreboard_and_fireteam_system};
pub use model::{
    SCORE_REQUEST_INTERVAL_SECS, ScoreRequestTimer, ScoreRow, ScoreboardCache,
    ScoreboardTerritoryInfo, build_score_rows, format_kd_ratio, format_scoreboard_banner_territory,
    format_scoreboard_map_bias, format_scoreboard_team_territory, format_skill_rating,
    kd_ratio_color, live_header, rank_short, request_scores_system, scoreboard_signature,
    scoreboard_territory_info,
};
