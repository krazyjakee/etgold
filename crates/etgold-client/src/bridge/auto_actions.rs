//! End-of-round automatic actions driven by the live cgame state (`cg_autoAction`).

use bevy::prelude::*;
use etgold_cgame::GameStateKind;

use super::ClientGameSession;
use crate::screenshot::{IntermissionAutoAction, ScreenshotRequest};
use crate::ui::CvarStore;

/// Latch state for `cg_autoAction` behaviours that fire once per intermission.
#[derive(Resource, Debug, Default)]
pub struct AutoActionState {
    screenshot: IntermissionAutoAction,
}

/// Requests one automatic screenshot shortly after intermission begins when
/// `cg_autoAction & 2` is set (`CG_autoScreenShot_f` at intermission).
pub fn intermission_autoscreenshot_system(
    time: Res<Time<Real>>,
    session: Res<ClientGameSession>,
    cvars: Res<CvarStore>,
    mut state: ResMut<AutoActionState>,
    mut writer: MessageWriter<ScreenshotRequest>,
) {
    let info = &session.cgame.state.match_info;
    let intermission = session.is_connected() && info.game_state == GameStateKind::Intermission;
    if let Some(request) = state.screenshot.update(
        intermission,
        time.elapsed_secs_f64(),
        &cvars.0,
        &info.map_name,
    ) {
        writer.write(request);
    }
}
