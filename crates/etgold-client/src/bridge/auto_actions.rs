//! End-of-round automatic actions driven by the live cgame state (`cg_autoAction`): the
//! intermission screenshot (`& 2`) and the stats file dump (`& 4`, also the `statsdump`
//! console command): the `ws` weapon stats, then the `scores` match summary (`sc`).

use std::path::{Path, PathBuf};

use bevy::prelude::*;
use etgold_cgame::{GameStateKind, rank_title};
use etgold_cvar::{CmdArgs, CvarRegistry, strip_colors};

use super::ClientGameSession;
use crate::cmd::{ForwardToServerCommand, LocalCommandEvent, home_game_dir};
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
/// Seconds an open stats file waits for the `sc` end marker before it is closed anyway (a
/// vanilla 2.60b server has no `scores` command and never answers).
pub const SCORES_DUMP_WINDOW_SECS: f64 = 5.0;

/// Latch state for `cg_autoAction` behaviours that fire once per intermission.
#[derive(Resource, Debug, Default)]
pub struct AutoActionState {
    screenshot: IntermissionAutoAction,
    stats_latched: bool,
    /// `cgs.dumpStatsTime`: a `ws` reply before this writes the stats file.
    stats_dump_until: Option<f64>,
    /// `cgs.dumpStatsFile`: the stats file waiting for the `sc` scores.
    stats_file: Option<OpenStatsFile>,
}

/// A stats file whose `ws` part is written and which waits for the `scores` reply
/// (`cgs.dumpStatsFile` / `cgs.dumpStatsFileName` / `cgs.scores`).
#[derive(Debug, Clone)]
struct OpenStatsFile {
    /// `stats/...txt` relative to `<fs_game>/`.
    rel: String,
    /// When the file is closed without the `sc` end marker.
    deadline: f64,
    /// Buffered `sc` lines (`cgs.scores`).
    scores: ScoresBuffer,
}

/// `CG_scores_cmd`: the text lines of a `scores` reply. `sc <count>` starts it, each
/// `sc "<text>"` adds a line, and the one with a further argument (`sc "<text>" 0`) ends it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ScoresBuffer {
    lines: Vec<String>,
}

/// Most buffered `sc` lines (`MAX_SCORES_CMDS`).
pub const MAX_SCORES_CMDS: usize = 64;

impl ScoresBuffer {
    /// Feeds one `sc` command; returns the complete reply at its end marker.
    pub fn feed(&mut self, args: &CmdArgs) -> Option<Vec<String>> {
        let text = args.argv(1);
        if text.trim().parse::<i32>().is_ok() {
            // Start of a reply (or a repeated request before the end marker).
            self.lines.clear();
            return None;
        }
        if self.lines.len() < MAX_SCORES_CMDS {
            self.lines.push(text.to_owned());
        }
        (args.argc() > 2).then(|| std::mem::take(&mut self.lines))
    }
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

/// The text `CG_dumpStats` writes for one `ws` reply: the map header and the colour-stripped
/// weapon stats (`CG_printFile` / `CG_cleanName`).
#[must_use]
pub fn stats_dump_body(map: &str, lines: &[String]) -> String {
    let mut out = format!(">>> Map: {map}\n\n");
    for line in lines {
        out.push_str(&strip_colors(line));
        out.push('\n');
    }
    out
}

/// The colour-stripped `sc` lines `CG_scores_cmd` appends (each already ends in `\n`).
#[must_use]
pub fn scores_dump_text(lines: &[String]) -> String {
    lines.iter().map(|l| strip_colors(l)).collect()
}

/// [`stats_dump_body`] followed by [`stats_dump_footer`].
#[must_use]
pub fn stats_dump_text(map: &str, lines: &[String], unix_secs: u64) -> String {
    stats_dump_body(map, lines) + &stats_dump_footer(unix_secs)
}

/// The "Stats recorded" timestamp (UTC) closing a stats file.
#[must_use]
pub fn stats_dump_footer(unix_secs: u64) -> String {
    let stamp = etgold_net::autorecord_name("", unix_secs, false);
    // `YYYY-MM-DD-HHMMSS-`
    let field = |range: std::ops::Range<usize>| stamp.get(range).unwrap_or("00").to_owned();
    let month = field(5..7).parse::<usize>().unwrap_or(1).clamp(1, 12);
    format!(
        "\nStats recorded: {}:{}:{} ({} {} {})\n\n\n",
        field(11..13),
        field(13..15),
        field(15..17),
        field(8..10),
        MONTHS[month - 1],
        field(0..4),
    )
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

/// Appends `text` to the stats file `rel`, reporting failures on the console.
fn write_stats(
    cvars: &CvarRegistry,
    rel: &str,
    text: &str,
    console: &mut MessageWriter<ConsolePrintEvent>,
) -> bool {
    match home_game_dir(cvars).map(|dir| append_stats_file(&dir, rel, text)) {
        Some(Ok(_)) => true,
        Some(Err(err)) => {
            console.write(ConsolePrintEvent(format!(
                "^3>>> Could not create logfile: {rel} ({err})"
            )));
            false
        }
        None => {
            console.write(ConsolePrintEvent(format!(
                "^3>>> Could not create logfile: {rel}"
            )));
            false
        }
    }
}

/// `CG_dumpStats` for a `ws` reply: a new `<fs_game>/stats/[YYYY-MM/]...-<map>.txt` gets the
/// map header and weapon stats, and the `scores` summary is requested (`fDoScores`); a file
/// still waiting for its scores gets the stats appended.
fn dump_stats(
    cvars: &CvarRegistry,
    session: &ClientGameSession,
    args: &CmdArgs,
    open: &mut Option<OpenStatsFile>,
    now: f64,
    console: &mut MessageWriter<ConsolePrintEvent>,
    forward: &mut MessageWriter<ForwardToServerCommand>,
) {
    let state = &session.cgame.state;
    let ps = PlayerStats::parse_for(args, 1, state.game_profile.is_legacy());
    let player = state.players.get(&ps.client);
    let name = player.map_or_else(|| format!("#{}", ps.client), |p| p.name.clone());
    let rank = player.map_or("", |p| rank_title(p.team, p.rank));
    let map = &state.match_info.map_name;
    let text = stats_dump_body(map, &ps.dump_lines(&name, rank));
    let do_scores = open.is_none();
    let rel = open.as_ref().map_or_else(
        || {
            let folders = cvars.get_i32("cg_autoFolders").unwrap_or(0) != 0;
            stats_dump_rel_path(map, unix_now(), folders)
        },
        |f| f.rel.clone(),
    );
    if !write_stats(cvars, &rel, &text, console) {
        *open = None;
        return;
    }
    let file = open.get_or_insert_with(|| OpenStatsFile {
        rel,
        deadline: 0.0,
        scores: ScoresBuffer::default(),
    });
    file.deadline = now + SCORES_DUMP_WINDOW_SECS;
    if do_scores {
        forward.write(ForwardToServerCommand("scores".to_owned()));
    }
}

/// Closes the stats file: the buffered scores, then the "Stats recorded" footer.
fn close_stats_file(
    cvars: &CvarRegistry,
    file: OpenStatsFile,
    scores: &[String],
    console: &mut MessageWriter<ConsolePrintEvent>,
) {
    let text = scores_dump_text(scores) + &stats_dump_footer(unix_now());
    if write_stats(cvars, &file.rel, &text, console) {
        console.write(ConsolePrintEvent(format!(
            "^3>>> Stats recorded to: ^7{}",
            file.rel
        )));
    }
}

/// `cg_autoAction` end-of-round actions:
///
/// - `& 2`: one automatic screenshot shortly after intermission begins (`CG_autoScreenShot_f`).
/// - `& 4` (or the `statsdump` command): the next `ws` (`weaponstats`) reply within
///   [`STATS_DUMP_WINDOW_SECS`] is written to a stats file (`CG_dumpStats_f` / `CG_dumpStats`);
///   the request itself is sent by the stats UI. The file then asks for `scores` and appends
///   the `sc` reply and the footer (`CG_scores_cmd`), or just the footer after
///   [`SCORES_DUMP_WINDOW_SECS`] without one.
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
    mut forward: MessageWriter<ForwardToServerCommand>,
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
        let args = CmdArgs::tokenize(text);
        match args.argv(0) {
            "ws" if state.stats_dump_until.is_some_and(|until| now <= until) => {
                state.stats_dump_until = None;
                dump_stats(
                    &cvars.0,
                    &session,
                    &args,
                    &mut state.stats_file,
                    now,
                    &mut console,
                    &mut forward,
                );
            }
            "sc" => {
                let Some(file) = state.stats_file.as_mut() else {
                    continue;
                };
                if let Some(scores) = file.scores.feed(&args) {
                    for line in &scores {
                        console.write(ConsolePrintEvent(line.trim_end_matches('\n').to_owned()));
                    }
                    if let Some(file) = state.stats_file.take() {
                        close_stats_file(&cvars.0, file, &scores, &mut console);
                    }
                }
            }
            _ => {}
        }
    }
    if state.stats_dump_until.is_some_and(|until| now > until) {
        state.stats_dump_until = None;
    }
    if state.stats_file.as_ref().is_some_and(|f| now > f.deadline)
        && let Some(file) = state.stats_file.take()
    {
        close_stats_file(&cvars.0, file, &[], &mut console);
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
    fn scores_reply_buffers_sc_lines_until_the_end_marker() {
        let mut buf = ScoresBuffer::default();
        let sc = |line: &str| CmdArgs::tokenize(line);
        assert_eq!(buf.feed(&sc("sc 3")), None);
        assert_eq!(buf.feed(&sc("sc \"^7GUID      TEAM\n\"")), None);
        assert_eq!(buf.feed(&sc("sc \"^7------\n\"")), None);
        // A repeated request restarts the reply.
        assert_eq!(buf.feed(&sc("sc 3")), None);
        assert_eq!(buf.feed(&sc("sc \"^7GUID      TEAM\n\"")), None);
        let lines = buf
            .feed(&sc("sc \"^3\nNo scores to report.\n\n\" 0"))
            .unwrap();
        assert_eq!(
            lines,
            vec![
                "^7GUID      TEAM\n".to_owned(),
                "^3\nNo scores to report.\n\n".to_owned()
            ]
        );
        assert_eq!(
            scores_dump_text(&lines),
            "GUID      TEAM\n\nNo scores to report.\n\n"
        );
        assert_eq!(buf, ScoresBuffer::default(), "consumed");
        for _ in 0..MAX_SCORES_CMDS + 4 {
            buf.feed(&sc("sc \"x\n\""));
        }
        assert_eq!(
            buf.feed(&sc("sc \"end\n\" 0")).unwrap().len(),
            MAX_SCORES_CMDS
        );
    }

    #[test]
    fn stats_file_is_written_as_stats_then_scores_then_footer() {
        let at = 1_764_067_445;
        let body = stats_dump_body("radar", &["^7Weapon stats".to_owned()]);
        assert_eq!(body, ">>> Map: radar\n\nWeapon stats\n");
        let close = scores_dump_text(&["^7Totals\n".to_owned()]) + &stats_dump_footer(at);
        assert_eq!(
            body.clone() + &close,
            ">>> Map: radar\n\nWeapon stats\nTotals\n\
             \nStats recorded: 10:44:05 (25 Nov 2025)\n\n\n"
        );
        assert_eq!(
            stats_dump_text("radar", &["^7Weapon stats".to_owned()], at),
            body + &stats_dump_footer(at),
            "no scores reply: the footer follows the stats"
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
