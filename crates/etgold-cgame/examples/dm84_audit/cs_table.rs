//! Configstring name lookup table and engine/host server command allowlists for `dm84_audit`.

/// Server commands consumed below the cgame (`CL_GetServerCommand`, `etgold_net`), never
/// expected as cgame handlers.
pub(super) const ENGINE_COMMANDS: &[&str] = &["disconnect", "bcs0", "bcs1", "bcs2", "map_restart"];

/// Server commands handled above the cgame in `etgold-client` (UI, debriefing, music, fireteam
/// requests, stats panels). Kept in sync with `etgold-client/src/bridge/cgame_cmds.rs`.
pub(super) const HOST_COMMANDS: &[&str] = &[
    "ws",
    "wstats",
    "gstats",
    "sgstats",
    "wbstats",
    "bstats",
    "bstatsb",
    "astats",
    "astatsb",
    "sc",
    "mu_start",
    "mu_play",
    "mu_stop",
    "mu_fade",
    "snd_fade",
    "rockandroll",
    "imws",
    "imwa",
    "impkd",
    "impkd0",
    "impkd1",
    "impkd2",
    "impkd3",
    "impt",
    "immaplist",
    "immaphistory",
    "imvotetally",
    "aftc",
    "aftj",
    "aft",
    "mvallies",
    "mvaxis",
    "mvnone",
    "mvsdk",
    "mvdel",
    "mvnew",
    "mvswap",
];

/// `(first index, count, name)` of every named configstring slot.
pub(super) fn cs_table() -> Vec<(u16, u16, &'static str)> {
    use etgold_cgame::objectives::*;
    let mut t = vec![
        (CS_SERVERINFO, 1, "CS_SERVERINFO"),
        (CS_SYSTEMINFO, 1, "CS_SYSTEMINFO"),
        (CS_MUSIC, 1, "CS_MUSIC"),
        (CS_MESSAGE, 1, "CS_MESSAGE"),
        (CS_MOTD, 1, "CS_MOTD"),
        (CS_WARMUP, 1, "CS_WARMUP"),
        (CS_VOTE_TIME, 1, "CS_VOTE_TIME"),
        (CS_VOTE_STRING, 1, "CS_VOTE_STRING"),
        (CS_VOTE_YES, 1, "CS_VOTE_YES"),
        (CS_VOTE_NO, 1, "CS_VOTE_NO"),
        (CS_GAME_VERSION, 1, "CS_GAME_VERSION"),
        (CS_LEVEL_START_TIME, 1, "CS_LEVEL_START_TIME"),
        (CS_INTERMISSION, 1, "CS_INTERMISSION"),
        (CS_MULTI_INFO, 1, "CS_MULTI_INFO"),
        (CS_MULTI_MAPWINNER, 1, "CS_MULTI_MAPWINNER"),
        (CS_MULTI_OBJECTIVE, 1, "CS_MULTI_OBJECTIVE"),
        (CS_SCREENFADE, 1, "CS_SCREENFADE"),
        (CS_FOGVARS, 1, "CS_FOGVARS"),
        (CS_SKYBOXORG, 1, "CS_SKYBOXORG"),
        (CS_TARGETEFFECT, 1, "CS_TARGETEFFECT"),
        (CS_WOLFINFO, 1, "CS_WOLFINFO"),
        (CS_FIRSTBLOOD, 1, "CS_FIRSTBLOOD"),
        (CS_ROUNDSCORES1, 1, "CS_ROUNDSCORES1"),
        (CS_ROUNDSCORES2, 1, "CS_ROUNDSCORES2"),
        (CS_MAIN_AXIS_OBJECTIVE, 1, "CS_MAIN_AXIS_OBJECTIVE"),
        (CS_MAIN_ALLIES_OBJECTIVE, 1, "CS_MAIN_ALLIES_OBJECTIVE"),
        (CS_MUSIC_QUEUE, 1, "CS_MUSIC_QUEUE"),
        (CS_SCRIPT_MOVER_NAMES, 1, "CS_SCRIPT_MOVER_NAMES"),
        (CS_CONSTRUCTION_NAMES, 1, "CS_CONSTRUCTION_NAMES"),
        (CS_VERSIONINFO, 1, "CS_VERSIONINFO"),
        (CS_REINFSEEDS, 1, "CS_REINFSEEDS"),
        (CS_SERVERTOGGLES, 1, "CS_SERVERTOGGLES"),
        (CS_GLOBALFOGVARS, 1, "CS_GLOBALFOGVARS"),
        (CS_AXIS_MAPS_XP, 1, "CS_AXIS_MAPS_XP"),
        (CS_ALLIED_MAPS_XP, 1, "CS_ALLIED_MAPS_XP"),
        (CS_INTERMISSION_START_TIME, 1, "CS_INTERMISSION_START_TIME"),
        (CS_ENDGAME_STATS, 1, "CS_ENDGAME_STATS"),
        (CS_CHARGETIMES, 1, "CS_CHARGETIMES"),
        (CS_FILTERCAMS, 1, "CS_FILTERCAMS"),
        (CS_MODINFO, 1, "CS_MODINFO"),
        (CS_SVCVAR, 1, "CS_SVCVAR"),
        (CS_CONFIGNAME, 1, "CS_CONFIGNAME"),
        (CS_TEAMRESTRICTIONS, 1, "CS_TEAMRESTRICTIONS"),
        (CS_UPGRADERANGE, 1, "CS_UPGRADERANGE"),
        (CS_ETPRO_FORCECVAR, 1, "CS_ETPRO_FORCECVAR"),
        (CS_ETPRO_CLASSLIMITS, 1, "CS_ETPRO_CLASSLIMITS"),
        (CS_MODELS, MAX_MODELS, "CS_MODELS"),
        (CS_SOUNDS, MAX_SOUNDS, "CS_SOUNDS"),
        (CS_SHADERS, MAX_CS_SHADERS, "CS_SHADERS"),
        (CS_SHADERSTATE, 1, "CS_SHADERSTATE"),
        (CS_SKINS, MAX_CS_SKINS, "CS_SKINS"),
        (CS_CHARACTERS, MAX_CHARACTERS, "CS_CHARACTERS"),
        (CS_PLAYERS, MAX_CLIENTS, "CS_PLAYERS"),
        (
            CS_MULTI_SPAWNTARGETS,
            MAX_MULTI_SPAWNTARGETS,
            "CS_MULTI_SPAWNTARGETS",
        ),
        (CS_OID_TRIGGERS, MAX_OID_TRIGGERS, "CS_OID_TRIGGERS"),
        (CS_OID_DATA, MAX_OID_TRIGGERS, "CS_OID_DATA"),
        (CS_DLIGHTS, MAX_DLIGHT_CONFIGSTRINGS, "CS_DLIGHTS"),
        (CS_SPLINES, MAX_SPLINE_CONFIGSTRINGS, "CS_SPLINES"),
        (CS_TAGCONNECTS, MAX_TAGCONNECTS, "CS_TAGCONNECTS"),
        (CS_FIRETEAMS, MAX_FIRETEAMS, "CS_FIRETEAMS"),
        (CS_CUSTMOTD, MAX_MOTDLINES, "CS_CUSTMOTD"),
        (CS_STRINGS, MAX_CSSTRINGS, "CS_STRINGS"),
        (CS_CUSTOM_START, MAX_CUSTOM_CS, "CS_CUSTOM"),
        (CS_PLAYERS_EXT, MAX_CLIENTS, "CS_PLAYERS_EXT"),
    ];
    t.sort_by_key(|e| e.0);
    t
}

pub(super) fn cs_name(table: &[(u16, u16, &'static str)], index: u16) -> Option<&'static str> {
    table
        .iter()
        .find(|(start, count, _)| index >= *start && index < start + count)
        .map(|(_, _, n)| *n)
}
