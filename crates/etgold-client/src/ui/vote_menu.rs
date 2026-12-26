//! Callvote menus: map / player / misc votes greyed out by the server's `voteFlags`
//! (`G_voteFlags`: one bit per `vote_allow_*` cvar that is `0`), on/off choices picked from
//! `CS_SERVERTOGGLES`, and the referee / rcon panel.
//!
//! After ET:Legacy `etmain/ui/ingame_vote*.menu`, `etmain/ui/menudef.h` (`CV_SVF_*`,
//! `CV_SVS_*`), `src/game/g_vote.c` and the `vote*` / `ref*` ui scripts of `src/ui/ui_main.c`.

use bevy_egui::egui;
pub use etgold_cgame::objectives::CS_SERVERTOGGLES;
use etgold_cvar::{InfoString, strip_colors};

use crate::i18n::{tr, tr_noop};
use crate::ui::theme::{egui_colors, et_button};

// `cg_ui_voteFlags` bits: set = vote disabled (`vote_allow_<name> 0`).
/// `vote_allow_config`.
pub const CV_SVF_CONFIG: u32 = 1;
/// `vote_allow_gametype`.
pub const CV_SVF_GAMETYPE: u32 = 2;
/// `vote_allow_kick`.
pub const CV_SVF_KICK: u32 = 4;
/// `vote_allow_map`.
pub const CV_SVF_MAP: u32 = 8;
/// `vote_allow_matchreset`.
pub const CV_SVF_MATCHRESET: u32 = 16;
/// `vote_allow_mutespecs`.
pub const CV_SVF_MUTESPECS: u32 = 32;
/// `vote_allow_nextmap`.
pub const CV_SVF_NEXTMAP: u32 = 64;
/// `vote_allow_referee`.
pub const CV_SVF_REFEREE: u32 = 128;
/// `vote_allow_shuffleteams`.
pub const CV_SVF_SHUFFLETEAMS: u32 = 256;
/// `vote_allow_shuffleteams_norestart`.
pub const CV_SVF_SHUFFLETEAMS_NORESTART: u32 = 512;
/// `vote_allow_swapteams`.
pub const CV_SVF_SWAPTEAMS: u32 = 1024;
/// `vote_allow_friendlyfire`.
pub const CV_SVF_FRIENDLYFIRE: u32 = 2048;
/// `vote_allow_timelimit`.
pub const CV_SVF_TIMELIMIT: u32 = 4096;
/// `vote_allow_warmupdamage`.
pub const CV_SVF_WARMUPDAMAGE: u32 = 8192;
/// `vote_allow_antilag`.
pub const CV_SVF_ANTILAG: u32 = 16384;
/// `vote_allow_balancedteams`.
pub const CV_SVF_BALANCEDTEAMS: u32 = 32768;
/// `vote_allow_muting`.
pub const CV_SVF_MUTING: u32 = 65536;
/// `vote_allow_surrender`.
pub const CV_SVF_SURRENDER: u32 = 131_072;
/// `vote_allow_restartcampaign`.
pub const CV_SVF_RESTARTCAMPAIGN: u32 = 262_144;
/// `vote_allow_nextcampaign`.
pub const CV_SVF_NEXTCAMPAIGN: u32 = 524_288;
/// `vote_allow_poll`.
pub const CV_SVF_POLL: u32 = 1_048_576;
/// `vote_allow_maprestart`.
pub const CV_SVF_MAPRESTART: u32 = 2_097_152;
/// `vote_allow_cointoss`.
pub const CV_SVF_COINTOSS: u32 = 4_194_304;

// `CS_SERVERTOGGLES` bits: current server settings.
/// Spectators muted.
pub const CV_SVS_MUTESPECS: u32 = 1;
/// Friendly fire on.
pub const CV_SVS_FRIENDLYFIRE: u32 = 2;
/// Match paused.
pub const CV_SVS_PAUSE: u32 = 16;
/// Teams locked.
pub const CV_SVS_LOCKTEAMS: u32 = 32;
/// Spectators locked.
pub const CV_SVS_LOCKSPECS: u32 = 64;
/// Antilag on.
pub const CV_SVS_ANTILAG: u32 = 128;
/// Balanced teams on.
pub const CV_SVS_BALANCEDTEAMS: u32 = 256;
/// Next map allowed.
pub const CV_SVS_NEXTMAP: u32 = 512;

/// One fixed vote / referee button.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VoteOption {
    /// Button label.
    pub label: &'static str,
    /// `callvote` / `ref` arguments, e.g. `"antilag 1"`.
    pub args: &'static str,
    /// `CV_SVF_*` bit that disables it (`0` = always allowed).
    pub flag: u32,
    /// Shown only when the `CV_SVS_*` toggle has this state (`settingEnabled` /
    /// `settingDisabled`).
    pub when: Option<(u32, bool)>,
}

const fn opt(label: &'static str, args: &'static str, flag: u32) -> VoteOption {
    VoteOption {
        label,
        args,
        flag,
        when: None,
    }
}

const fn opt_when(
    label: &'static str,
    args: &'static str,
    flag: u32,
    toggle: u32,
    on: bool,
) -> VoteOption {
    VoteOption {
        label,
        args,
        flag,
        when: Some((toggle, on)),
    }
}

/// `ingame_vote_map.menu` buttons besides the map / campaign lists.
pub const MAP_VOTES: &[VoteOption] = &[
    opt(tr_noop("Next Map"), "nextmap", CV_SVF_NEXTMAP),
    opt(tr_noop("Restart Map"), "maprestart", CV_SVF_MAPRESTART),
    opt(
        tr_noop("Restart Campaign"),
        "restartcampaign",
        CV_SVF_RESTARTCAMPAIGN,
    ),
    opt(
        tr_noop("Next Campaign"),
        "nextcampaign",
        CV_SVF_NEXTCAMPAIGN,
    ),
];

/// `ingame_vote_misc.menu` buttons.
pub const MISC_VOTES: &[VoteOption] = &[
    opt(tr_noop("Start Match"), "startmatch", 0),
    opt(tr_noop("Reset Match"), "matchreset", CV_SVF_MATCHRESET),
    opt(
        tr_noop("Shuffle Teams"),
        "shuffleteams",
        CV_SVF_SHUFFLETEAMS,
    ),
    opt(
        tr_noop("Shuffle (No Restart)"),
        "shuffleteams_norestart",
        CV_SVF_SHUFFLETEAMS_NORESTART,
    ),
    opt(tr_noop("Swap Teams"), "swapteams", CV_SVF_SWAPTEAMS),
    opt_when(
        tr_noop("Anti-Lag On"),
        "antilag 1",
        CV_SVF_ANTILAG,
        CV_SVS_ANTILAG,
        false,
    ),
    opt_when(
        tr_noop("Anti-Lag Off"),
        "antilag 0",
        CV_SVF_ANTILAG,
        CV_SVS_ANTILAG,
        true,
    ),
    opt_when(
        tr_noop("Friendly Fire On"),
        "friendlyfire 1",
        CV_SVF_FRIENDLYFIRE,
        CV_SVS_FRIENDLYFIRE,
        false,
    ),
    opt_when(
        tr_noop("Friendly Fire Off"),
        "friendlyfire 0",
        CV_SVF_FRIENDLYFIRE,
        CV_SVS_FRIENDLYFIRE,
        true,
    ),
    opt_when(
        tr_noop("Balanced Teams On"),
        "balancedteams 1",
        CV_SVF_BALANCEDTEAMS,
        CV_SVS_BALANCEDTEAMS,
        false,
    ),
    opt_when(
        tr_noop("Balanced Teams Off"),
        "balancedteams 0",
        CV_SVF_BALANCEDTEAMS,
        CV_SVS_BALANCEDTEAMS,
        true,
    ),
    opt_when(
        tr_noop("Mute Specs"),
        "mutespecs 1",
        CV_SVF_MUTESPECS,
        CV_SVS_MUTESPECS,
        false,
    ),
    opt_when(
        tr_noop("Unmute Specs"),
        "mutespecs 0",
        CV_SVF_MUTESPECS,
        CV_SVS_MUTESPECS,
        true,
    ),
    opt(tr_noop("Coin Toss"), "cointoss", CV_SVF_COINTOSS),
    opt(tr_noop("Surrender"), "surrender", CV_SVF_SURRENDER),
    opt(
        tr_noop("Config: Public"),
        "config defaultpublic",
        CV_SVF_CONFIG,
    ),
    opt(tr_noop("Config: 1on1"), "config legacy1", CV_SVF_CONFIG),
    opt(tr_noop("Config: 3on3"), "config legacy3", CV_SVF_CONFIG),
    opt(tr_noop("Config: 5on5"), "config legacy5", CV_SVF_CONFIG),
    opt(tr_noop("Config: 6on6"), "config legacy6", CV_SVF_CONFIG),
];

/// `ingame_vote_misc_refrcon.menu` referee-only buttons (`ref <args>`).
pub const REFEREE_ACTIONS: &[VoteOption] = &[
    opt(tr_noop("Start Match"), "startmatch", 0),
    opt(tr_noop("Reset Match"), "matchreset", 0),
    opt(tr_noop("Restart Map"), "maprestart", 0),
    opt(tr_noop("Next Map"), "nextmap", 0),
    opt(tr_noop("Shuffle Teams"), "shuffleteams", 0),
    opt(tr_noop("Swap Teams"), "swapteams", 0),
    opt_when(tr_noop("Lock Teams"), "lock", 0, CV_SVS_LOCKTEAMS, false),
    opt_when(tr_noop("Unlock Teams"), "unlock", 0, CV_SVS_LOCKTEAMS, true),
    opt_when(
        tr_noop("Lock Specs"),
        "speclock",
        0,
        CV_SVS_LOCKSPECS,
        false,
    ),
    opt_when(
        tr_noop("Unlock Specs"),
        "specunlock",
        0,
        CV_SVS_LOCKSPECS,
        true,
    ),
    opt_when(tr_noop("Pause"), "pause", 0, CV_SVS_PAUSE, false),
    opt_when(tr_noop("Unpause"), "unpause", 0, CV_SVS_PAUSE, true),
    opt(tr_noop("Coin Toss"), "cointoss", 0),
];

/// Per-player vote buttons (`ingame_vote_players.menu`): `(label, vote, flag)`.
pub const PLAYER_VOTES: &[(&str, &str, u32)] = &[
    (tr_noop("Kick"), "kick", CV_SVF_KICK),
    (tr_noop("Mute"), "mute", CV_SVF_MUTING),
    (tr_noop("Un-Mute"), "unmute", CV_SVF_MUTING),
    (tr_noop("Make Referee"), "referee", CV_SVF_REFEREE),
    (tr_noop("Remove Referee"), "unreferee", CV_SVF_REFEREE),
];

/// Per-player referee buttons: `(label, ref command)`.
pub const PLAYER_REF_ACTIONS: &[(&str, &str)] = &[
    (tr_noop("Kick"), "kick"),
    (tr_noop("Mute"), "mute"),
    (tr_noop("Un-Mute"), "unmute"),
    (tr_noop("Put Axis"), "putaxis"),
    (tr_noop("Put Allies"), "putallies"),
    (tr_noop("Put Spectator"), "remove"),
];

/// Disabled-vote bitmask from `CS_SERVERINFO` `voteFlags`.
#[must_use]
pub fn vote_flags(serverinfo: &InfoString) -> u32 {
    serverinfo
        .get("voteFlags")
        .and_then(|v| v.trim().parse::<i64>().ok())
        .and_then(|v| u32::try_from(v).ok())
        .unwrap_or(0)
}

/// `CS_SERVERTOGGLES` bitmask.
#[must_use]
pub fn server_toggles(configstring: &str) -> u32 {
    configstring.trim().parse::<u32>().unwrap_or(0)
}

/// Whether a vote guarded by `flag` is allowed under `disabled` (`voteFlags`).
#[must_use]
pub const fn vote_allowed(disabled: u32, flag: u32) -> bool {
    disabled & flag == 0
}

/// Whether referee UI sections (`REFEREE` login/actions/player controls) should be shown.
/// ETGold Native servers do not implement the Classic `ref` protocol (only RCON).
#[must_use]
pub const fn show_referee_ui(is_native: bool) -> bool {
    !is_native
}

/// Whether a [`PLAYER_VOTES`] entry guarded by `flag` should be shown. Hides Classic-only
/// referee votes (`CV_SVF_REFEREE`) on ETGold Native servers.
#[must_use]
pub const fn show_player_vote(flag: u32, is_native: bool) -> bool {
    !(is_native && flag == CV_SVF_REFEREE)
}

/// Whether a [`MISC_VOTES`] entry is allowed under `disabled` (`voteFlags`) and server mode.
/// On ETGold Native servers, flagless Classic-only votes (such as `startmatch`) are disabled.
#[must_use]
pub const fn misc_vote_allowed(option: &VoteOption, disabled: u32, is_native: bool) -> bool {
    if is_native && option.flag == 0 {
        return false;
    }
    option.allowed(disabled)
}

/// Whether `Vote Campaign` (`callvote campaign`) is allowed. ETGold Native servers do not
/// support Classic campaign votes.
#[must_use]
pub const fn campaign_vote_allowed(disabled: u32, has_campaign: bool, is_native: bool) -> bool {
    !is_native && has_campaign && vote_allowed(disabled, CV_SVF_MAP)
}

impl VoteOption {
    /// Whether this button is shown for the current `CS_SERVERTOGGLES`.
    #[must_use]
    pub const fn visible(&self, toggles: u32) -> bool {
        match self.when {
            None => true,
            Some((bit, on)) => (toggles & bit != 0) == on,
        }
    }

    /// Whether the server allows it.
    #[must_use]
    pub const fn allowed(&self, disabled: u32) -> bool {
        vote_allowed(disabled, self.flag)
    }
}

fn quote_if_needed(arg: &str) -> String {
    let arg: String = arg
        .chars()
        .filter(|c| !matches!(c, '"' | '\r' | '\n' | '\0'))
        .collect();
    if arg.is_empty() || arg.chars().any(|c| c.is_whitespace() || c == ';') {
        format!("\"{arg}\"")
    } else {
        arg
    }
}

/// `callvote <vote> [arg]`, e.g. `callvote map goldrush`.
#[must_use]
pub fn callvote_command(vote: &str, arg: Option<&str>) -> String {
    match arg {
        Some(arg) => format!("callvote {vote} {}", quote_if_needed(arg)),
        None => format!("callvote {vote}"),
    }
}

/// `ref <command> [args...]`.
#[must_use]
pub fn ref_command(command: &str, args: &[&str]) -> String {
    let mut out = format!("ref {command}");
    for a in args {
        out.push(' ');
        out.push_str(&quote_if_needed(a));
    }
    out
}

/// Map names (`maps/<name>.bsp` and `maps/<name>.egw`) from VFS paths, sorted and deduplicated.
#[must_use]
pub fn map_names_from_paths<S: AsRef<str>>(paths: &[S]) -> Vec<String> {
    let mut maps: Vec<String> = paths
        .iter()
        .filter_map(|p| {
            let p = p.as_ref().replace('\\', "/");
            let file = p.rsplit('/').next()?.to_owned();
            let lower = file.to_ascii_lowercase();
            lower
                .strip_suffix(".bsp")
                .or_else(|| lower.strip_suffix(".egw"))
                .filter(|n| !n.is_empty())
                .map(str::to_owned)
        })
        .collect();
    maps.sort();
    maps.dedup();
    maps
}

/// Validates and normalizes a user-typed map name for `callvote map <name>`, rejecting empty
/// strings, whitespace, path separators, and non-identifier characters.
#[must_use]
pub fn sanitize_vote_map_name(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 64 {
        return None;
    }
    if !trimmed
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return None;
    }
    Some(trimmed.to_ascii_lowercase())
}

/// `shortname` values of a `.campaign` script.
#[must_use]
pub fn parse_campaign_shortnames(text: &str) -> Vec<String> {
    let tokens = etgold_cvar::CmdArgs::tokenize(&text.replace(['{', '}', '\n', '\r'], " "));
    let tokens = tokens.tokens();
    tokens
        .windows(2)
        .filter(|w| w[0].eq_ignore_ascii_case("shortname"))
        .map(|w| w[1].clone())
        .collect()
}

/// Narrowest a vote button may get when tiling a wrapping row.
const VOTE_BUTTON_MIN_WIDTH: f32 = 160.0;
/// Fixed width of a vote button placed inline (e.g. after a label and text field).
const VOTE_BUTTON_INLINE_WIDTH: f32 = 170.0;
const VOTE_BUTTON_HEIGHT: f32 = 24.0;

/// Button width that tiles a wrapping row of `row_width` into equal columns, each at least
/// [`VOTE_BUTTON_MIN_WIDTH`] wide, separated by `gap`.
#[must_use]
pub fn grid_button_width(row_width: f32, gap: f32) -> f32 {
    let row_width = row_width.max(VOTE_BUTTON_MIN_WIDTH);
    let cols = ((row_width + gap) / (VOTE_BUTTON_MIN_WIDTH + gap))
        .floor()
        .max(1.0);
    ((row_width - gap * (cols - 1.0)) / cols).floor()
}

/// Draws a vote button using ET:Legacy sharp-bordered chrome, greyed out (with a reason) when
/// the server disallows it.
///
/// Inside a wrapping row (`horizontal_wrapped`) the buttons are sized to tile the row evenly,
/// so long lists wrap onto a grid instead of widening the window.
pub fn vote_button(ui: &mut egui::Ui, label: &str, allowed: bool) -> bool {
    let width = if ui.layout().main_wrap() {
        grid_button_width(ui.max_rect().width(), ui.spacing().item_spacing.x)
    } else {
        VOTE_BUTTON_INLINE_WIDTH
    };
    let size = egui::vec2(width, VOTE_BUTTON_HEIGHT);
    // `add_enabled` (not `add_enabled_ui`): a child scope is never wrapped by egui, which made
    // `horizontal_wrapped` rows of vote buttons run off the side and stretch the window.
    let translated = tr(label);
    let resp = ui.add_enabled(allowed, |ui: &mut egui::Ui| {
        et_button(ui, &translated, size)
    });
    if allowed {
        resp.clicked()
    } else {
        let _ = resp.on_disabled_hover_text(tr("Disabled by the server (vote_allow_* is 0)."));
        false
    }
}

/// Section heading in the vote / referee pages.
pub fn heading(ui: &mut egui::Ui, text: &str) {
    ui.label(
        egui::RichText::new(text)
            .strong()
            .color(egui_colors::ACCENT_GOLD),
    );
}

/// Kick votes accept a client slot, which stays unambiguous across name colors and duplicates.
/// Other Classic player votes use the cleaned display name.
#[must_use]
pub(super) fn player_vote_command(vote: &str, slot: i32, name: &str) -> String {
    let target = if vote == "kick" {
        slot.to_string()
    } else {
        clean_player_name(name)
    };
    callvote_command(vote, Some(&target))
}

/// Clean player name for sorting and name-based commands (`uiInfo.playerNames`).
#[must_use]
pub fn clean_player_name(name: &str) -> String {
    strip_colors(name).trim().to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grid_button_width_tiles_row_evenly() {
        // 550pt row, 8pt gaps: three columns of 178pt fill the row without overflowing.
        let w = grid_button_width(550.0, 8.0);
        assert!((w - 178.0).abs() < f32::EPSILON);
        assert!(3.0 * w + 2.0 * 8.0 <= 550.0);
        // Narrow rows fall back to a single full-width column.
        assert!((grid_button_width(100.0, 8.0) - VOTE_BUTTON_MIN_WIDTH).abs() < f32::EPSILON);
    }

    #[test]
    fn vote_flags_disable_matching_votes() {
        let info = InfoString::parse(&format!(
            r"\mapname\oasis\voteFlags\{}",
            CV_SVF_MAP | CV_SVF_KICK
        ));
        let disabled = vote_flags(&info);
        assert!(!vote_allowed(disabled, CV_SVF_MAP));
        assert!(!vote_allowed(disabled, CV_SVF_KICK));
        assert!(vote_allowed(disabled, CV_SVF_NEXTMAP));
        assert!(
            vote_allowed(disabled, 0),
            "flagless votes are always allowed"
        );
        assert_eq!(vote_flags(&InfoString::parse(r"\mapname\oasis")), 0);

        let enabled: Vec<&str> = MISC_VOTES
            .iter()
            .filter(|o| o.allowed(CV_SVF_CONFIG | CV_SVF_SWAPTEAMS))
            .map(|o| o.args)
            .collect();
        assert!(!enabled.contains(&"swapteams"));
        assert!(!enabled.iter().any(|a| a.starts_with("config")));
        assert!(enabled.contains(&"shuffleteams"));
    }

    #[test]
    fn server_toggles_pick_the_on_or_off_button() {
        let ff_on = server_toggles(&CV_SVS_FRIENDLYFIRE.to_string());
        let labels: Vec<&str> = MISC_VOTES
            .iter()
            .filter(|o| o.visible(ff_on))
            .map(|o| o.label)
            .collect();
        assert!(labels.contains(&"Friendly Fire Off"));
        assert!(!labels.contains(&"Friendly Fire On"));
        assert!(labels.contains(&"Anti-Lag On"));
        assert!(!labels.contains(&"Anti-Lag Off"));
    }

    #[test]
    fn callvote_and_ref_command_strings() {
        assert_eq!(
            callvote_command("map", Some("goldrush")),
            "callvote map goldrush"
        );
        assert_eq!(callvote_command("nextmap", None), "callvote nextmap");
        assert_eq!(
            player_vote_command("kick", 95, "^1Bad ^7Guy"),
            "callvote kick 95"
        );
        assert_eq!(player_vote_command("kick", 0, "12"), "callvote kick 0");
        assert_eq!(
            player_vote_command("mute", 3, "^1Bad ^7Guy"),
            "callvote mute \"Bad Guy\""
        );
        assert_eq!(
            callvote_command("poll", Some("a;b")),
            "callvote poll \"a;b\""
        );
        assert_eq!(
            ref_command("warn", &["Bad Guy", "spam"]),
            "ref warn \"Bad Guy\" spam"
        );
        assert_eq!(ref_command("putaxis", &["Bob"]), "ref putaxis Bob");
    }

    #[test]
    fn map_and_campaign_lists() {
        assert_eq!(
            map_names_from_paths(&[
                "maps/oasis.bsp",
                "maps/Goldrush.bsp",
                "maps/ironvalley.egw",
                "maps/oasis.bsp"
            ]),
            vec![
                "goldrush".to_owned(),
                "ironvalley".to_owned(),
                "oasis".to_owned()
            ]
        );
        let script = "{\n name \"North Africa\"\n shortname \"cmpgn_northafrica\"\n maps \"oasis;battery\"\n}\n";
        assert_eq!(
            parse_campaign_shortnames(script),
            vec!["cmpgn_northafrica".to_owned()]
        );
        assert_eq!(
            sanitize_vote_map_name(" IronValley "),
            Some("ironvalley".to_owned())
        );
        assert_eq!(sanitize_vote_map_name("../secret"), None);
        assert_eq!(sanitize_vote_map_name("foo bar"), None);
        assert_eq!(sanitize_vote_map_name(""), None);
    }

    #[test]
    fn native_server_gating_hides_referee_and_disables_unsupported_votes() {
        assert!(show_referee_ui(false));
        assert!(!show_referee_ui(true));

        let classic_player_votes: Vec<&str> = PLAYER_VOTES
            .iter()
            .filter(|(_, _, flag)| show_player_vote(*flag, false))
            .map(|(label, _, _)| *label)
            .collect();
        assert!(classic_player_votes.contains(&"Make Referee"));
        assert!(classic_player_votes.contains(&"Remove Referee"));

        let native_player_votes: Vec<&str> = PLAYER_VOTES
            .iter()
            .filter(|(_, _, flag)| show_player_vote(*flag, true))
            .map(|(label, _, _)| *label)
            .collect();
        assert!(native_player_votes.contains(&"Kick"));
        assert!(!native_player_votes.contains(&"Make Referee"));
        assert!(!native_player_votes.contains(&"Remove Referee"));

        // Match the Native server's default `voteFlags` (only kick, map, nextmap, maprestart on).
        let native_supported = CV_SVF_KICK | CV_SVF_MAP | CV_SVF_NEXTMAP | CV_SVF_MAPRESTART;
        let native_disabled = ((1u32 << 23) - 1) & !native_supported;
        assert!(
            MISC_VOTES
                .iter()
                .all(|o| !misc_vote_allowed(o, native_disabled, true)),
            "every misc vote (including flagless startmatch) must be disabled on Native"
        );
        assert!(
            misc_vote_allowed(&MISC_VOTES[0], 0, false),
            "startmatch stays allowed on Classic"
        );
        assert!(campaign_vote_allowed(native_disabled, true, false));
        assert!(!campaign_vote_allowed(native_disabled, true, true));
    }
}
