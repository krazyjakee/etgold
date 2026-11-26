//! End-of-round automatic actions driven by the live cgame state (`cg_autoAction`): the
//! intermission screenshot (`& 2`) and the stats file dump (`& 4`, also the `statsdump`
//! console command).

use std::path::{Path, PathBuf};

use bevy::prelude::*;
use etgold_cgame::{GameStateKind, rank_title};
use etgold_cvar::{CmdArgs, CvarRegistry, strip_colors};

use super::ClientGameSession;
use crate::cmd::{LocalCommandEvent, home_game_dir};
use crate::screenshot::{IntermissionAutoAction, ScreenshotRequest};
use crate::ui::CvarStore;
use crate::ui::console::ConsolePrintEvent;
use crate::ui::stats::{PlayerStats, UiServerCommand};

/// `cg_autoAction` bit: dump stats at intermission (`AA_STATSDUMP`).
pub const AA_STATSDUMP: i32 = 0x04;
/// Stats files folder under `<fs_game>/` (`CG_dumpStats`).
pub const STATS_DIR: &str = "stats";
/// Seconds a `weaponstats` reply is accepted after a dump request (`cgs.dumpStatsTime`).
pub const STATS_DUMP_WINDOW_SECS: f64 = 2.0;

/// Latch state for `cg_autoAction` behaviours that fire once per intermission.
#[derive(Resource, Debug, Default)]
pub struct AutoActionState {
    screenshot: IntermissionAutoAction,
    stats_latched: bool,
    /// `cgs.dumpStatsTime`: a `ws` reply before this writes the stats file.
    stats_dump_until: Option<f64>,
}

/// Month names of the "Stats recorded" footer (`aMonths`).
const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

/// `stats/[YYYY-MM/]YYYY-MM-DD-HHMMSS-<map>.txt` relative to `<fs_game>/` (`CG_dumpStats`,
/// `CG_generateFilename` with `cg_autoFolders`).
#[must_use]
pub fn stats_dump_rel_path(map: &str, unix_secs: u64, auto_folders: bool) -> String {
    let name = etgold_net::autorecord_name(map, unix_secs, auto_folders);
    format!("{STATS_DIR}/{name}.txt")
}

/// The text `CG_dumpStats` writes for one `ws` reply: the map header, the colour-stripped
/// weapon stats (`CG_printFile` / `CG_cleanName`) and the "Stats recorded" timestamp (UTC).
#[must_use]
pub fn stats_dump_text(map: &str, lines: &[String], unix_secs: u64) -> String {
    let mut out = format!(">>> Map: {map}\n\n");
    for line in lines {
        out.push_str(&strip_colors(line));
        out.push('\n');
    }
    let stamp = etgold_net::autorecord_name("", unix_secs, false);
    // `YYYY-MM-DD-HHMMSS-`
    let field = |range: std::ops::Range<usize>| stamp.get(range).unwrap_or("00").to_owned();
    let month = field(5..7).parse::<usize>().unwrap_or(1).clamp(1, 12);
    out.push_str(&format!(
        "\nStats recorded: {}:{}:{} ({} {} {})\n\n\n",
        field(11..13),
        field(13..15),
        field(15..17),
        field(8..10),
        MONTHS[month - 1],
        field(0..4),
    ));
    out
}

/// Appends `text` to `game_dir/rel` (`FS_APPEND`), creating the folders.
pub fn append_stats_file(game_dir: &Path, rel: &str, text: &str) -> std::io::Result<PathBuf> {
    use std::io::Write;
    etgold_vfs::normalize_vfs_path(rel)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidInput, e.to_string()))?;
    let path = game_dir.join(rel);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)?;
    file.write_all(text.as_bytes())?;
    Ok(path)
}

fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Writes the stats file for a `ws` reply: `<fs_game>/stats/[YYYY-MM/]...-<map>.txt`.
fn dump_stats(
    cvars: &CvarRegistry,
    session: &ClientGameSession,
    args: &CmdArgs,
    console: &mut MessageWriter<ConsolePrintEvent>,
) {
    let state = &session.cgame.state;
    let ps = PlayerStats::parse_for(args, 1, state.game_profile.is_legacy());
    let player = state.players.get(&ps.client);
    let name = player.map_or_else(|| format!("#{}", ps.client), |p| p.name.clone());
    let rank = player.map_or("", |p| rank_title(p.team, p.rank));
    let map = &state.match_info.map_name;
    let now = unix_now();
    let folders = cvars.get_i32("cg_autoFolders").unwrap_or(0) != 0;
    let rel = stats_dump_rel_path(map, now, folders);
    let text = stats_dump_text(map, &ps.dump_lines(&name, rank), now);
    let line = match home_game_dir(cvars).map(|dir| append_stats_file(&dir, &rel, &text)) {
        Some(Ok(_)) => format!("^3>>> Stats recorded to: ^7{rel}"),
        Some(Err(err)) => format!("^3>>> Could not create logfile: {rel} ({err})"),
        None => format!("^3>>> Could not create logfile: {rel}"),
    };
    console.write(ConsolePrintEvent(line));
}

/// `cg_autoAction` end-of-round actions:
///
/// - `& 2`: one automatic screenshot shortly after intermission begins (`CG_autoScreenShot_f`).
/// - `& 4` (or the `statsdump` command): the next `ws` (`weaponstats`) reply within
///   [`STATS_DUMP_WINDOW_SECS`] is written to a stats file (`CG_dumpStats_f` / `CG_dumpStats`);
///   the request itself is sent by the stats UI.
#[allow(clippy::too_many_arguments)]
pub fn intermission_autoscreenshot_system(
    time: Res<Time<Real>>,
    session: Res<ClientGameSession>,
    cvars: Res<CvarStore>,
    mut state: ResMut<AutoActionState>,
    mut writer: MessageWriter<ScreenshotRequest>,
    mut local: MessageReader<LocalCommandEvent>,
    mut server: MessageReader<UiServerCommand>,
    mut console: MessageWriter<ConsolePrintEvent>,
) {
    let now = time.elapsed_secs_f64();
    let info = &session.cgame.state.match_info;
    let connected = session.is_connected();
    let intermission = connected && info.game_state == GameStateKind::Intermission;
    if let Some(request) = state
        .screenshot
        .update(intermission, now, &cvars.0, &info.map_name)
    {
        writer.write(request);
    }

    // Arm the dump exactly where the stats UI sends `weaponstats`.
    let mut arm = local.read().any(|ev| connected && ev.name() == "statsdump");
    if intermission && !state.stats_latched {
        state.stats_latched = true;
        arm |= cvars.0.get_i32("cg_autoAction").unwrap_or(0) & AA_STATSDUMP != 0;
    } else if !intermission {
        state.stats_latched = false;
    }
    if arm {
        state.stats_dump_until = Some(now + STATS_DUMP_WINDOW_SECS);
    }

    for UiServerCommand(text) in server.read() {
        if !state.stats_dump_until.is_some_and(|until| now <= until) {
            continue;
        }
        let args = CmdArgs::tokenize(text);
        if args.argv(0) == "ws" {
            state.stats_dump_until = None;
            dump_stats(&cvars.0, &session, &args, &mut console);
        }
    }
    if state.stats_dump_until.is_some_and(|until| now > until) {
        state.stats_dump_until = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stats_file_path_follows_generate_filename_and_auto_folders() {
        let at = 1_764_067_445; // 2025-11-25 10:44:05 UTC
        assert_eq!(
            stats_dump_rel_path("maps/radar.bsp", at, false),
            "stats/2025-11-25-104405-radar.txt"
        );
        assert_eq!(
            stats_dump_rel_path("radar", at, true),
            "stats/2025-11/2025-11-25-104405-radar.txt"
        );
    }

    #[test]
    fn stats_text_strips_colours_and_stamps_the_time() {
        let at = 1_764_067_445;
        let text = stats_dump_text(
            "radar",
            &["^7Overall stats for: ^3Player".to_owned(), String::new()],
            at,
        );
        assert_eq!(
            text,
            ">>> Map: radar\n\nOverall stats for: Player\n\n\
             \nStats recorded: 10:44:05 (25 Nov 2025)\n\n\n"
        );

        let dir = std::env::temp_dir().join(format!("etgold-statsdump-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let rel = stats_dump_rel_path("radar", at, true);
        let path = append_stats_file(&dir, &rel, &text).unwrap();
        append_stats_file(&dir, &rel, "more\n").unwrap();
        let written = std::fs::read_to_string(&path).unwrap();
        assert!(written.starts_with(">>> Map: radar"));
        assert!(written.ends_with("more\n"), "FS_APPEND");
        assert!(append_stats_file(&dir, "../escape.txt", "x").is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
