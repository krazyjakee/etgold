//! Demo recording (#98): `record [name]` / `stoprecord` / `autoRecord` into
//! `fs_homepath/<fs_game>/demos/<name>.dm_84`, `cl_autorecord`, `cg_autoAction & 1`
//! (record from warmup end / late join, stop 5 s into intermission) and the recording
//! indicator state (`CG_DrawDemoMessage`).

use std::time::{SystemTime, UNIX_EPOCH};

use bevy::prelude::*;
use etgold_cgame::GameStateKind;
use etgold_cvar::{CmdArgs, CvarRegistry};
use etgold_net::{
    AA_DEMORECORD, ConnectionState, DEMO_DIR, autorecord_name, cl_autorecord_name,
    demo_relative_path, next_free_demo_name,
};

use crate::bridge::ClientGameSession;
use crate::cmd::home_game_dir;
use crate::ui::{ConsoleState, CvarStore};

/// Seconds into intermission before `cg_autoAction` stops the demo (stats are shown).
pub const AUTO_STOP_DELAY_SECS: f64 = 5.0;

/// HUD recording indicator feed (`cl_demorecording`, `cl_demofilename`, `cl_demooffset`).
#[derive(Resource, Debug, Clone, Default, PartialEq, Eq)]
pub struct DemoRecordingState {
    /// A demo is being recorded.
    pub recording: bool,
    /// Demo name (`cl_demofilename`).
    pub name: String,
    /// Bytes written (`cl_demooffset`).
    pub bytes_written: u64,
    /// Waiting for the first uncompressed snapshot.
    pub waiting: bool,
}

impl DemoRecordingState {
    /// `CG_DrawDemoMessage` text (`" demo <name>: <n>k "`), `None` when not recording.
    #[must_use]
    pub fn hud_text(&self) -> Option<String> {
        self.recording
            .then(|| format!(" demo {}: {}k ", self.name, self.bytes_written / 1024))
    }
}

/// What the `cg_autoAction` demo latch wants this frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AutoRecordAction {
    /// `autoRecord`.
    Start,
    /// `stoprecord`.
    Stop,
}

/// `cg_autoAction & AA_DEMORECORD` latch (`CG_DrawIntermission`, warmup end and late join in
/// `cg_view.c`) and the once-per-level `cl_autorecord` latch.
#[derive(Resource, Debug, Clone, Default)]
pub struct AutoRecordLatch {
    prev: Option<GameStateKind>,
    stop_due: Option<f64>,
    /// Level (`sv_serverid`) for which `cl_autorecord` already fired.
    autorecord_level: Option<i32>,
}

impl AutoRecordLatch {
    /// Advances the latch. `in_game` is `false` while not in a level (resets the latch).
    pub fn update(
        &mut self,
        in_game: bool,
        state: GameStateKind,
        now: f64,
        auto_action: i32,
        recording: bool,
    ) -> Option<AutoRecordAction> {
        if !in_game {
            *self = Self::default();
            return None;
        }
        let enabled = auto_action & AA_DEMORECORD != 0;
        let prev = self.prev.replace(state);
        let mut action = None;
        match (prev, state) {
            // Late join into a running round (`cg.clientFrame == 0`).
            (None, GameStateKind::Playing) => {
                if enabled && !recording {
                    action = Some(AutoRecordAction::Start);
                }
            }
            // "PREPARE TO FIGHT!": warmup ended.
            (
                Some(GameStateKind::Warmup | GameStateKind::WarmupCountdown),
                GameStateKind::Playing,
            ) => {
                if enabled && !recording {
                    action = Some(AutoRecordAction::Start);
                }
            }
            (Some(p), GameStateKind::Intermission)
                if p != GameStateKind::Intermission && enabled =>
            {
                self.stop_due = Some(now + AUTO_STOP_DELAY_SECS);
            }
            _ => {}
        }
        if state != GameStateKind::Intermission {
            self.stop_due = None;
        }
        if self.stop_due.is_some_and(|due| now >= due) {
            self.stop_due = None;
            if recording {
                action = Some(AutoRecordAction::Stop);
            }
        }
        action
    }

    /// `cl_autorecord` (`CL_ParseSnapshot`): fires once when entering a level (`level` is the
    /// server id of the current gamestate), not on every frame, so a failed start is not
    /// retried each frame and `stoprecord` is not undone (and its file overwritten) on the
    /// next frame.
    pub fn autorecord_due(
        &mut self,
        in_game: bool,
        level: i32,
        enabled: bool,
        recording: bool,
    ) -> bool {
        if !in_game {
            self.autorecord_level = None;
            return false;
        }
        if self.autorecord_level == Some(level) {
            return false;
        }
        self.autorecord_level = Some(level);
        enabled && !recording
    }
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// `CG_generateFilename` for the current map (`cg_autoFolders` adds a `YYYY-MM/` folder).
#[must_use]
pub fn auto_name(session: &ClientGameSession, cvars: &CvarRegistry) -> String {
    let folders = cvars.get_i32("cg_autoFolders").unwrap_or(0) != 0;
    autorecord_name(
        &session.cgame.state.match_info.map_name,
        unix_now(),
        folders,
    )
}

/// `CL_Record`: opens `demos/<name>.dm_84` (next free `demoNNNN` when `name` is `None`).
pub fn start_recording(
    session: &mut ClientGameSession,
    cvars: &CvarRegistry,
    name: Option<String>,
) -> Vec<String> {
    let Some(net) = session.net.as_mut() else {
        return vec!["You must be in a level to record.".to_owned()];
    };
    if net.demo_status().is_some() {
        return vec!["Already recording.".to_owned()];
    }
    if net.state() != ConnectionState::Active {
        return vec!["You must be in a level to record.".to_owned()];
    }
    let Some(game_dir) = home_game_dir(cvars) else {
        return vec!["^1record: fs_homepath is not set".to_owned()];
    };
    let name = name.unwrap_or_else(|| next_free_demo_name(&game_dir.join(DEMO_DIR)));
    let rel = match demo_relative_path(&name) {
        Ok(rel) => rel,
        Err(err) => return vec![format!("^1{err}")],
    };
    match net.start_demo_recording(&game_dir.join(&rel), &name) {
        Ok(()) => vec![format!("Recording to {}.", rel.display())],
        Err(err) => vec![format!("^1{err}")],
    }
}

/// `CL_StopRecord_f`.
pub fn stop_recording(session: &mut ClientGameSession) -> String {
    match session
        .net
        .as_mut()
        .map(etgold_net::NetClient::stop_demo_recording)
    {
        Some(Ok(Some(_))) => "Stopped demo.".to_owned(),
        Some(Err(err)) => format!("^1stoprecord: {err}"),
        _ => "Not recording a demo.".to_owned(),
    }
}

/// `CL_Record_f`: `record [demoname]`.
pub fn record_command(
    session: &mut ClientGameSession,
    cvars: &CvarRegistry,
    args: &CmdArgs,
) -> Vec<String> {
    if args.argc() > 2 {
        return vec!["record <demoname>".to_owned()];
    }
    let name = (args.argc() == 2).then(|| args.argv(1).to_owned());
    start_recording(session, cvars, name)
}

/// `Update`: `cg_autoAction` / `cl_autorecord`, then mirrors the recording into
/// [`DemoRecordingState`] and the `cl_demo*` cvars.
pub fn demo_record_system(
    time: Res<Time<Real>>,
    mut session: ResMut<ClientGameSession>,
    mut cvars: ResMut<CvarStore>,
    mut console: ResMut<ConsoleState>,
    mut latch: ResMut<AutoRecordLatch>,
    mut indicator: ResMut<DemoRecordingState>,
    mut cvar_cache: Local<Option<(u64, i32, bool)>>,
) {
    let now = time.elapsed_secs_f64();
    let in_game = session
        .net
        .as_ref()
        .is_some_and(|n| n.state() == ConnectionState::Active);
    let mut status = session
        .net
        .as_ref()
        .and_then(etgold_net::NetClient::demo_status);
    let mut status_dirty = false;
    let game_state = session.cgame.state.match_info.game_state;
    let cvar_gen = cvars.0.generation();
    let (auto_action, autorecord) = match *cvar_cache {
        Some((cached_gen, aa, ar)) if cached_gen == cvar_gen => (aa, ar),
        _ => {
            let aa = cvars.0.get_i32("cg_autoAction").unwrap_or(0);
            let ar = cvars.0.get_i32("cl_autorecord").unwrap_or(0) != 0;
            *cvar_cache = Some((cvar_gen, aa, ar));
            (aa, ar)
        }
    };

    match latch.update(in_game, game_state, now, auto_action, status.is_some()) {
        Some(AutoRecordAction::Start) => {
            let name = auto_name(&session, &cvars.0);
            for line in start_recording(&mut session, &cvars.0, Some(name)) {
                console.push_line(line);
            }
            status_dirty = true;
        }
        Some(AutoRecordAction::Stop) => {
            console.push_line(stop_recording(&mut session));
            status_dirty = true;
        }
        None => {}
    }

    // `cl_autorecord` (`CL_ParseSnapshot`): record once per level entry when not recording.
    if status_dirty {
        status = session
            .net
            .as_ref()
            .and_then(etgold_net::NetClient::demo_status);
        status_dirty = false;
    }
    let level = session
        .net
        .as_ref()
        .map_or(0, etgold_net::NetClient::server_id);
    if latch.autorecord_due(in_game, level, autorecord, status.is_some()) {
        let name = cl_autorecord_name(&session.cgame.state.match_info.map_name, unix_now());
        for line in start_recording(&mut session, &cvars.0, Some(name)) {
            console.push_line(line);
        }
        status_dirty = true;
    }

    if status_dirty {
        status = session
            .net
            .as_ref()
            .and_then(etgold_net::NetClient::demo_status);
    }
    let next = status.map_or_else(DemoRecordingState::default, |s| DemoRecordingState {
        recording: true,
        name: s.name,
        bytes_written: s.bytes_written,
        waiting: s.waiting,
    });
    // Only touch the cvars on start / stop / every 64 KiB so the userinfo check stays idle.
    let changed_file = next.recording != indicator.recording || next.name != indicator.name;
    let offset_step = next.bytes_written / 65_536 != indicator.bytes_written / 65_536;
    if changed_file || offset_step {
        let reg = &mut cvars.0;
        let _ = reg.force_set("cl_demorecording", if next.recording { "1" } else { "0" });
        let _ = reg.force_set("cl_demofilename", &next.name);
        let _ = reg.force_set("cl_demooffset", &next.bytes_written.to_string());
        *cvar_cache = Some((reg.generation(), auto_action, autorecord));
    }
    if *indicator != next {
        *indicator = next;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auto_action_records_one_demo_per_round() {
        use GameStateKind::{Intermission, Playing, Warmup, WarmupCountdown};
        let mut latch = AutoRecordLatch::default();
        let aa = AA_DEMORECORD;
        assert_eq!(latch.update(true, Warmup, 0.0, aa, false), None);
        assert_eq!(latch.update(true, WarmupCountdown, 1.0, aa, false), None);
        assert_eq!(
            latch.update(true, Playing, 2.0, aa, false),
            Some(AutoRecordAction::Start)
        );
        assert_eq!(latch.update(true, Playing, 3.0, aa, true), None);
        assert_eq!(latch.update(true, Intermission, 100.0, aa, true), None);
        assert_eq!(latch.update(true, Intermission, 104.0, aa, true), None);
        assert_eq!(
            latch.update(true, Intermission, 105.0, aa, true),
            Some(AutoRecordAction::Stop)
        );
        assert_eq!(latch.update(true, Intermission, 106.0, aa, false), None);
        // Next round: warmup again, then a new demo.
        assert_eq!(latch.update(true, Warmup, 120.0, aa, false), None);
        assert_eq!(
            latch.update(true, Playing, 130.0, aa, false),
            Some(AutoRecordAction::Start)
        );
    }

    #[test]
    fn auto_action_late_join_and_disabled() {
        let mut latch = AutoRecordLatch::default();
        assert_eq!(
            latch.update(true, GameStateKind::Playing, 0.0, AA_DEMORECORD, false),
            Some(AutoRecordAction::Start)
        );
        let mut off = AutoRecordLatch::default();
        assert_eq!(
            off.update(true, GameStateKind::Playing, 0.0, 2, false),
            None
        );
        // Leaving the level resets the latch.
        assert_eq!(
            latch.update(false, GameStateKind::Playing, 1.0, AA_DEMORECORD, true),
            None
        );
        assert_eq!(
            latch.update(true, GameStateKind::Playing, 2.0, AA_DEMORECORD, false),
            Some(AutoRecordAction::Start)
        );
    }

    #[test]
    fn cl_autorecord_fires_once_per_level() {
        let mut latch = AutoRecordLatch::default();
        assert!(latch.autorecord_due(true, 7, true, false));
        // Recording failed or was stopped with `stoprecord`: no restart in the same level.
        assert!(!latch.autorecord_due(true, 7, true, false));
        assert!(!latch.autorecord_due(true, 7, true, false));
        // Next map (new server id) records again.
        assert!(latch.autorecord_due(true, 8, true, false));
        // Leaving the level re-arms it; disabled or already recording does nothing.
        assert!(!latch.autorecord_due(false, 8, true, false));
        assert!(latch.autorecord_due(true, 8, true, false));
        assert!(!latch.autorecord_due(true, 9, false, false));
        assert!(!latch.autorecord_due(true, 10, true, true));
    }

    #[test]
    fn indicator_text() {
        let mut state = DemoRecordingState::default();
        assert_eq!(state.hud_text(), None);
        state.recording = true;
        state.name = "2026-11-25-130405-oasis".to_owned();
        state.bytes_written = 4096;
        assert_eq!(
            state.hud_text().as_deref(),
            Some(" demo 2026-11-25-130405-oasis: 4k ")
        );
    }

    #[test]
    fn record_without_connection_is_refused() {
        let mut session = ClientGameSession::default();
        let cvars = CvarRegistry::new();
        assert_eq!(
            record_command(&mut session, &cvars, &CmdArgs::tokenize("record a b")),
            vec!["record <demoname>".to_owned()]
        );
        assert_eq!(
            record_command(&mut session, &cvars, &CmdArgs::tokenize("record")),
            vec!["You must be in a level to record.".to_owned()]
        );
        assert_eq!(stop_recording(&mut session), "Not recording a demo.");
    }
}
