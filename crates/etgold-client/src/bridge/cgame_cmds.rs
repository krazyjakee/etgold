//! Cgame console command layer (#55, ET:Legacy `cgame/cg_consolecmds.c`).
//!
//! - Cgame-local commands (`kill`, `forcetapout`, `class`, `classmenu`, `teammenu`,
//!   `setspawnpt`, `setclosestspawnpt`, `listspawnpt`) are registered in the shared
//!   [`CommandRegistry`]; their handlers dispatch a [`LocalCommandEvent`] that
//!   [`handle_cgame_commands_system`] resolves against the live cgame state into the reliable
//!   command text the C cgame sends (`trap_SendClientCommand`).
//! - Server-side game command names (`gameCommand[]`: `callvote`, `ref`, `follownext`, `ignore`,
//!   ...) are registered for Tab completion and forwarded verbatim, as `trap_AddCommand` with a
//!   NULL function does in `Cmd_ExecuteString`.
//!
//! Like the C cgame, these commands only exist while connected: offline they print
//! `Unknown command`.

use std::collections::BTreeMap;
use std::sync::RwLock;

use bevy::prelude::*;
use etgold_cgame::{
    PlayerClass, SkillCategory, SpawnPointInfo, Team, WeaponId, primary_weapons_for, sidearm_for,
    weapon_def,
};
use etgold_cvar::CmdArgs;
use glam::Vec3;

use super::ClientGameSession;
use crate::cmd::{
    CmdContext, CommandRegistry, CompletionContext, ForwardToServerCommand, LocalCommandEvent,
};
use crate::ui::console::ConsolePrintEvent;
use crate::ui::state::ServerGame;
use crate::ui::{CvarStore, UiOverlays};

/// Cgame-local commands resolved by [`handle_cgame_commands_system`].
pub const CGAME_COMMANDS: &[(&str, &str)] = &[
    (
        "kill",
        "Kills yourself (respawn after the next reinforcement wave).",
    ),
    ("forcetapout", "Taps out to limbo immediately."),
    (
        "class",
        "Changes class for your current team: class <s|m|e|f|c> [weapon1] [weapon2]",
    ),
    ("classmenu", "Opens the class selection (limbo) menu."),
    ("teammenu", "Opens the team selection (limbo) menu."),
    (
        "setspawnpt",
        "Selects your spawn point: setspawnpt <id> (0 = auto)",
    ),
    (
        "setclosestspawnpt",
        "Selects the spawn point closest to you.",
    ),
    ("listspawnpt", "Lists the map's spawn points and their ids."),
];

/// `compat_report`: prints what the current (or, after a disconnect, the last) server sent that
/// ETGold has no mapping or handler for, plus prediction accuracy
/// ([`etgold_cgame::CompatLog`]). Unlike [`CGAME_COMMANDS`] it also works offline, so a report
/// can be taken after leaving a server.
pub const COMPAT_REPORT_COMMAND: (&str, &str) = (
    "compat_report",
    "Prints what the current / last server sent that ETGold could not map (for bug reports).",
);

/// Server commands consumed above the cgame (the stats windows, auto actions and music in
/// `ui::stats`, `bridge::auto_actions` and `audio::music`), which the cgame's compat log
/// therefore sees as having no handler. Add a head here when a layer above the cgame starts
/// parsing it.
pub const UI_SERVER_COMMANDS: &[&str] = &[
    "ws",
    "gstats",
    "wbstats",
    "astats",
    "astatsb",
    "sc",
    "mu_start",
    "mu_play",
    "mu_stop",
    "mu_fade",
    "snd_fade",
    "rockandroll",
    "bdbg",
];

/// Server-side game commands registered for completion (`gameCommand[]`); executing one
/// forwards it to the server unchanged.
pub const SERVER_COMMANDS: &[&str] = &[
    "say",
    "say_team",
    "say_buddy",
    "say_teamnl",
    "vsay",
    "vsay_team",
    "vsay_buddy",
    "?",
    "commands",
    "help",
    "autorecord",
    "autoscreenshot",
    "bottomshots",
    "callvote",
    "currenttime",
    "dropobj",
    "fireteam",
    "follow",
    "follownext",
    "followprev",
    "give",
    "god",
    "ignore",
    "immaplist",
    "immaphistory",
    "impkd",
    "impt",
    "imready",
    "imvotetally",
    "imwa",
    "imws",
    "lock",
    "mapvote",
    "noclip",
    "nofatigue",
    "nostamina",
    "notarget",
    "notready",
    "obj",
    "pause",
    "players",
    "rconAuth",
    "ready",
    "readyteam",
    "ref",
    "rs",
    "sclogin",
    "sclogout",
    "scores",
    "setviewpos",
    "sgstats",
    "showstats",
    "specinvite",
    "specuninvite",
    "speclock",
    "specunlock",
    "statsall",
    "statsdump",
    "stoprecord",
    "stshots",
    "team",
    "timein",
    "timeout",
    "topshots",
    "unignore",
    "unlock",
    "unpause",
    "unready",
    "vote",
    "weaponstats",
    "where",
    "ws",
    "wstats",
];

/// Standard `callvote` types (`g_vote.c`), offered by completion.
pub const CALLVOTE_TYPES: &[&str] = &[
    "antilag",
    "balancedteams",
    "comp",
    "cointoss",
    "friendlyfire",
    "gametype",
    "kick",
    "map",
    "maprestart",
    "matchreset",
    "mutespecs",
    "muting",
    "nextmap",
    "poll",
    "pub",
    "referee",
    "restartcampaign",
    "shuffleteams",
    "shuffleteamsxp",
    "shuffleteamsxp_norestart",
    "startmatch",
    "surrender",
    "swapteams",
    "timelimit",
    "unreferee",
    "warmupdamage",
];

/// `(id, name)` of the current map's spawn points for completion hooks, which only see cvars.
static SPAWN_POINTS: RwLock<Vec<(u8, String)>> = RwLock::new(Vec::new());

/// Registers [`CGAME_COMMANDS`] and [`SERVER_COMMANDS`] (skipping names already defined).
pub fn register_cgame_commands(reg: &mut CommandRegistry) {
    for (name, desc) in CGAME_COMMANDS {
        if reg.contains(name) {
            continue;
        }
        let completion: Option<crate::cmd::CompletionHook> = match *name {
            "class" => Some(complete_class),
            "setspawnpt" => Some(complete_spawn_point),
            _ => None,
        };
        reg.add_with_completion(name, desc, cmd_cgame_local, completion);
    }
    for name in SERVER_COMMANDS {
        if reg.contains(name) {
            continue;
        }
        let completion: Option<crate::cmd::CompletionHook> = match *name {
            "team" => Some(complete_team),
            "callvote" => Some(complete_callvote),
            _ => None,
        };
        reg.add_with_completion(name, "Server game command.", cmd_server_game, completion);
    }
    if !reg.contains(COMPAT_REPORT_COMMAND.0) {
        let _ = reg.add_local(COMPAT_REPORT_COMMAND.0, COMPAT_REPORT_COMMAND.1);
    }
}

/// `Startup`: adds the cgame commands to the shared registry.
pub fn register_cgame_commands_system(registry: Option<ResMut<CommandRegistry>>) {
    if let Some(mut registry) = registry {
        register_cgame_commands(&mut registry);
    }
}

fn unknown(ctx: &mut CmdContext<'_>, args: &CmdArgs) {
    ctx.print(format!("Unknown command \"{}\"", args.argv(0)));
}

fn cmd_cgame_local(ctx: &mut CmdContext<'_>, args: &CmdArgs) {
    if ctx.connected {
        ctx.dispatched.push(args.clone());
    } else {
        unknown(ctx, args);
    }
}

fn cmd_server_game(ctx: &mut CmdContext<'_>, args: &CmdArgs) {
    if !ctx.connected {
        unknown(ctx, args);
        return;
    }
    let text = if args.argc() > 1 {
        args.raw().trim().to_owned()
    } else {
        args.argv(0).to_owned()
    };
    ctx.forwarded.push(text);
}

fn prefixed(candidates: impl IntoIterator<Item = String>, partial: &str) -> Vec<String> {
    let lower = partial.to_ascii_lowercase();
    candidates
        .into_iter()
        .filter(|c| c.to_ascii_lowercase().starts_with(&lower))
        .collect()
}

fn complete_class(_: &CompletionContext<'_>, arg: usize, partial: &str) -> Vec<String> {
    if arg != 1 {
        return Vec::new();
    }
    prefixed(["s", "m", "e", "f", "c"].map(str::to_owned), partial)
}

fn complete_team(_: &CompletionContext<'_>, arg: usize, partial: &str) -> Vec<String> {
    if arg != 1 {
        return Vec::new();
    }
    prefixed(["r", "b", "s"].map(str::to_owned), partial)
}

fn complete_callvote(_: &CompletionContext<'_>, arg: usize, partial: &str) -> Vec<String> {
    if arg != 1 {
        return Vec::new();
    }
    prefixed(CALLVOTE_TYPES.iter().map(|s| (*s).to_owned()), partial)
}

fn complete_spawn_point(_: &CompletionContext<'_>, arg: usize, partial: &str) -> Vec<String> {
    if arg != 1 {
        return Vec::new();
    }
    spawn_point_completions(
        &SPAWN_POINTS.read().map(|g| g.clone()).unwrap_or_default(),
        partial,
    )
}

/// `setspawnpt` argument candidates: `0` (auto) plus every spawn id.
#[must_use]
pub fn spawn_point_completions(spawns: &[(u8, String)], partial: &str) -> Vec<String> {
    prefixed(
        std::iter::once("0".to_owned()).chain(spawns.iter().map(|(id, _)| id.to_string())),
        partial,
    )
}

/// Publishes the spawn list for [`complete_spawn_point`].
fn publish_spawn_points(list: &[(u8, String)]) {
    if let Ok(mut guard) = SPAWN_POINTS.write()
        && guard.as_slice() != list
    {
        guard.clear();
        guard.extend_from_slice(list);
    }
}

/// `CG_Class_f` class argument (`s|m|e|f|c` or `0..4`).
#[must_use]
pub fn parse_class(arg: &str) -> Option<PlayerClass> {
    Some(match arg.to_ascii_lowercase().as_str() {
        "s" | "0" => PlayerClass::Soldier,
        "m" | "1" => PlayerClass::Medic,
        "e" | "2" => PlayerClass::Engineer,
        "f" | "3" => PlayerClass::FieldOps,
        "c" | "4" => PlayerClass::CovertOps,
        _ => return None,
    })
}

/// `MAX_WEAPS_PER_CLASS`: highest 1-based `class` weapon index.
const MAX_WEAPS_PER_CLASS: i64 = 8;

/// `classSecondaryWeapons` (`bg_classes.c`) for an Axis / Allies class, with the skill and level
/// each needs: the pistol, akimbo pistols (Light Weapons 4) and, for soldiers, the team's SMG
/// (`SK_SOLDIER_SMG`, Heavy Weapons 4).
#[must_use]
pub fn secondary_weapons_for(team: Team, class: PlayerClass) -> Vec<(WeaponId, SkillCategory, u8)> {
    let mut out = vec![
        (
            sidearm_for(team, class, false),
            SkillCategory::LightWeapons,
            0,
        ),
        (
            sidearm_for(team, class, true),
            SkillCategory::LightWeapons,
            4,
        ),
    ];
    if class == PlayerClass::Soldier {
        let smg = if team == Team::Axis {
            WeaponId::Mp40
        } else {
            WeaponId::Thompson
        };
        out.push((smg, SkillCategory::HeavyWeapons, 4));
    }
    out
}

/// `BG_GetBestSecondaryWeapon`: the last secondary the skills allow that differs from the
/// primary, else the first.
#[must_use]
pub fn best_secondary(
    secondaries: &[(WeaponId, SkillCategory, u8)],
    weapon1: WeaponId,
    skills: &[u8],
) -> WeaponId {
    secondaries
        .iter()
        .rev()
        .find(|(weapon, skill, level)| {
            *weapon != weapon1 && skills.get(*skill as usize).copied().unwrap_or(0) >= *level
        })
        .or_else(|| secondaries.first())
        .map_or(WeaponId::None, |(weapon, ..)| *weapon)
}

/// Whether `skills` (indexed by [`SkillCategory`]) unlock a `secondary_weapons_for` entry.
#[must_use]
pub fn secondary_unlocked(entry: &(WeaponId, SkillCategory, u8), skills: &[u8]) -> bool {
    skills.get(entry.1 as usize).copied().unwrap_or(0) >= entry.2
}

/// `game`'s variant of a vanilla class primary weapon (`bg_classes.c`): ET:Legacy's `legacy`
/// and No Quarter (`nq`) tables give the Allies the Browning and Bazooka and the Axis the
/// Granatwerfer and MP 34, where vanilla `etmain` uses the MG42, Panzerfaust, Mortar and Sten
/// for both teams.
#[must_use]
pub const fn game_primary_weapon(game: ServerGame, team: Team, weapon: WeaponId) -> WeaponId {
    use WeaponId as W;
    match (game, team, weapon) {
        (ServerGame::Legacy | ServerGame::NoQuarter, Team::Allies, W::MobileMg42) => {
            W::MobileBrowning
        }
        (ServerGame::Legacy | ServerGame::NoQuarter, Team::Allies, W::Panzerfaust) => W::Bazooka,
        (ServerGame::Legacy | ServerGame::NoQuarter, Team::Axis, W::Mortar) => W::Mortar2,
        (ServerGame::Legacy | ServerGame::NoQuarter, Team::Axis, W::Sten) => W::Mp34,
        (
            ServerGame::Etmain
            | ServerGame::Etpro
            | ServerGame::Jaymod
            | ServerGame::Silent
            | ServerGame::Nitmod
            | ServerGame::Etjump,
            _,
            W::MobileBrowning,
        ) => W::MobileMg42,
        (
            ServerGame::Etmain
            | ServerGame::Etpro
            | ServerGame::Jaymod
            | ServerGame::Silent
            | ServerGame::Nitmod
            | ServerGame::Etjump,
            _,
            W::Bazooka,
        ) => W::Panzerfaust,
        (
            ServerGame::Etmain
            | ServerGame::Etpro
            | ServerGame::Jaymod
            | ServerGame::Silent
            | ServerGame::Nitmod
            | ServerGame::Etjump,
            _,
            W::Mortar2,
        ) => W::Mortar,
        (
            ServerGame::Etmain
            | ServerGame::Etpro
            | ServerGame::Jaymod
            | ServerGame::Silent
            | ServerGame::Nitmod
            | ServerGame::Etjump,
            _,
            W::Mp34,
        ) => W::Sten,
        _ => weapon,
    }
}

/// `classPrimaryWeapons` for `team` / `class` on `game`.
#[must_use]
pub fn class_primary_weapons(game: ServerGame, team: Team, class: PlayerClass) -> Vec<WeaponId> {
    primary_weapons_for(team, class)
        .iter()
        .map(|&w| game_primary_weapon(game, team, w))
        .collect()
}

/// `CG_Class_f`: builds `team <r|b> <class> <weapon1> <weapon2>` for the player's current team.
///
/// `weapon1` is a 1-based index into the class's primary weapons on the server's `game`
/// (default the first); `weapon2` a 1-based index into its secondary weapons, falling back to
/// the best one the player's `skills` (indexed by [`SkillCategory`]) allow when missing,
/// invalid, or the primary.
pub fn class_command(
    args: &CmdArgs,
    team: Team,
    skills: &[u8],
    game: ServerGame,
) -> Result<String, String> {
    if args.argc() < 2 {
        return Err("Usage: class <s|m|e|f|c> <weapon1> <weapon2>".to_owned());
    }
    let team_letter = match team {
        Team::Axis => "r",
        Team::Allies => "b",
        Team::Spectator | Team::Free => return Err("class: must be in a team.".to_owned()),
    };
    let class = parse_class(args.argv(1)).ok_or_else(|| "Invalid class format.".to_owned())?;
    let primaries = class_primary_weapons(game, team, class);
    let index = args.argv(2).trim().parse::<i64>().unwrap_or(0);
    let weapon1 = if args.argc() > 2 && index > 0 {
        *usize::try_from(index - 1)
            .ok()
            .and_then(|i| primaries.get(i))
            .ok_or_else(|| "Invalid command format for weapon.".to_owned())?
    } else {
        *primaries
            .first()
            .ok_or_else(|| "class: class is not available.".to_owned())?
    };
    let secondaries = secondary_weapons_for(team, class);
    // An absent `argv(3)` parses as 0, like `Q_atoi`.
    let index2 = args.argv(3).trim().parse::<i64>().unwrap_or(0);
    let chosen = if (1..=MAX_WEAPS_PER_CLASS).contains(&index2) {
        usize::try_from(index2 - 1)
            .ok()
            .and_then(|i| secondaries.get(i))
            .map(|(weapon, ..)| *weapon)
            .filter(|weapon| *weapon != weapon1)
    } else {
        None
    };
    let weapon2 = chosen.unwrap_or_else(|| best_secondary(&secondaries, weapon1, skills));
    // `Cmd_Team_f` latches the numbers as given: send them in the server's `weapon_t`.
    Ok(format!(
        "team {team_letter} {} {} {}",
        class as u8,
        game.weapon_to_wire(weapon1.as_i32()),
        game.weapon_to_wire(weapon2.as_i32())
    ))
}

/// `You will spawn as an Axis Medic with a MP40.` (`CG_Class_f` centerprint).
#[must_use]
pub fn class_spawn_message(team: Team, class: PlayerClass, weapon1: i32) -> String {
    let weapon = WeaponId::from_i32(weapon1).map_or("", |w| weapon_def(w).name);
    format!(
        "You will spawn as an {} {} with a {weapon}.",
        team.display_name(),
        class.display_name()
    )
}

/// `CG_SetSpawnPoint_f`: `setspawnpt <args>`.
pub fn setspawnpt_command(args: &CmdArgs) -> Result<String, String> {
    if args.argc() < 2 {
        return Err("^1setspawnpt needs at least 1 argument".to_owned());
    }
    Ok(format!("setspawnpt {}", args.args()))
}

/// `CG_ListSpawnPoints_f` output.
#[must_use]
pub fn list_spawn_points(spawns: &BTreeMap<u8, SpawnPointInfo>) -> String {
    let mut out = String::from("^2Spawn Points\n");
    out.push_str(&format!("^7[^2{:2}^7]   ^o{:<26}\n", 0, "Auto Pick"));
    for s in spawns.values() {
        let side = match s.team {
            Team::Axis => "X",
            Team::Allies => "A",
            Team::Spectator | Team::Free => continue,
        };
        if s.active {
            let color = if s.team == Team::Axis { "^1" } else { "^$" };
            out.push_str(&format!(
                "^7[^2{:2}^7] {color}{side} ^o{:<26}\n",
                s.index, s.name
            ));
        } else {
            out.push_str(&format!("^9[{:2}] {side} {:<26}\n", s.index, s.name));
        }
    }
    out
}

/// `CG_SetClosestSpawn_f` (major spawns only): the nearest active spawn usable by `team`.
#[must_use]
pub fn closest_spawn_point(
    spawns: &BTreeMap<u8, SpawnPointInfo>,
    team: Team,
    origin: Vec3,
) -> Option<u8> {
    spawns
        .values()
        .filter(|s| s.active && (s.team == team || s.team == Team::Free))
        .filter_map(|s| Some((s.index, s.origin?.distance_squared(origin))))
        .min_by(|a, b| a.1.total_cmp(&b.1))
        .map(|(id, _)| id)
}

/// `Update`: keeps console Tab-completion spawn points synchronized with `ClientGameSession`
/// without holding mutable UI or message resources on steady frames.
pub fn sync_cgame_spawn_points_system(
    session: Res<ClientGameSession>,
    mut cached_spawns: Local<Vec<(u8, String)>>,
    mut last_spawn_rev: Local<Option<(i32, i32, usize)>>,
) {
    if !session.is_changed() {
        return;
    }
    let net_rev = super::viewmodels::server_packet_revision(&session);
    if net_rev.is_none() || *last_spawn_rev != net_rev {
        *last_spawn_rev = net_rev;
        let spawns = &session.cgame.state.spawn_points;
        let changed = spawns.len() != cached_spawns.len()
            || spawns
                .values()
                .zip(cached_spawns.iter())
                .any(|(s, (id, name))| s.index != *id || s.name != *name);
        if changed {
            cached_spawns.clear();
            cached_spawns.extend(spawns.values().map(|s| (s.index, s.name.clone())));
            publish_spawn_points(&cached_spawns);
        }
    }
}

/// `Update` (after the command buffer): resolves cgame-local commands into server commands.
#[allow(clippy::too_many_arguments)]
pub fn handle_cgame_commands_system(
    mut reader: MessageReader<LocalCommandEvent>,
    session: Res<ClientGameSession>,
    mut forward: MessageWriter<ForwardToServerCommand>,
    mut console: MessageWriter<ConsolePrintEvent>,
    mut overlays: ResMut<UiOverlays>,
    cvars: Option<Res<CvarStore>>,
) {
    let state = &session.cgame.state;
    let local = state.local_player();
    let team = local.map_or(Team::Spectator, |p| p.team);
    let snap = session.cgame.interpolator.snap();
    let mut send = |text: String| {
        forward.write(ForwardToServerCommand(text));
    };
    let mut print = |text: String| {
        console.write(ConsolePrintEvent(text.trim_end().to_owned()));
    };

    for ev in reader.read() {
        let args = &ev.0;
        match ev.name().as_str() {
            "kill" => {
                // `PMF_FOLLOW`: spectators following someone cannot /kill.
                let following = snap.is_some_and(|s| s.player_state.pm_flags & 4096 != 0);
                if !following {
                    send("kill".to_owned());
                }
            }
            "forcetapout" => send("forcetapout".to_owned()),
            "class" => {
                let skills: &[u8] = local.map_or(&[], |p| p.skill_levels.as_slice());
                let game = super::server_game(&session, cvars.as_deref().map(|c| &c.0));
                match class_command(args, team, skills, game) {
                    Ok(cmd) => {
                        let parts = CmdArgs::tokenize(&cmd);
                        if let (Some(class), Ok(w1)) =
                            (parse_class(parts.argv(2)), parts.argv(3).parse::<i32>())
                        {
                            print(class_spawn_message(team, class, game.weapon_from_wire(w1)));
                        }
                        send(cmd);
                    }
                    Err(err) => print(err),
                }
            }
            "classmenu" => {
                if team != Team::Spectator {
                    overlays.show_limbo = true;
                }
            }
            "teammenu" => overlays.show_limbo = true,
            "setspawnpt" => match setspawnpt_command(args) {
                Ok(cmd) => send(cmd),
                Err(err) => print(err),
            },
            "setclosestspawnpt" => {
                if !matches!(team, Team::Axis | Team::Allies) {
                    print("You are not on a team.".to_owned());
                    continue;
                }
                let origin = snap.map(|s| s.player_state.origin);
                match origin.and_then(|o| closest_spawn_point(&state.spawn_points, team, o)) {
                    Some(id) => {
                        let name = state
                            .spawn_points
                            .values()
                            .find(|s| s.index == id)
                            .map_or("", |s| s.name.as_str());
                        print(format!("^7Spawning at ^3{name} ({id})"));
                        send(format!("setspawnpt {id}"));
                    }
                    None => print("No spawn point nearby.".to_owned()),
                }
            }
            "listspawnpt" => print(list_spawn_points(&state.spawn_points)),
            "compat_report" => {
                for line in session.cgame.compat_report(UI_SERVER_COMMANDS).lines() {
                    tracing::info!("compat: {line}");
                    print(line.to_owned());
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use etgold_cgame::SK_NUM_SKILLS;
    use etgold_cvar::CvarRegistry;

    use super::*;
    use crate::cmd::{CommandBuffer, execute_string};
    use crate::input::{KButtons, KeyBindTable};
    use crate::ui::ConsoleState;

    /// [`super::class_command`] on a vanilla `etmain` server.
    fn class_command(args: &CmdArgs, team: Team, skills: &[u8]) -> Result<String, String> {
        super::class_command(args, team, skills, ServerGame::Etmain)
    }

    fn spawn(index: u8, name: &str, team: Team, active: bool, origin: Vec3) -> SpawnPointInfo {
        SpawnPointInfo {
            index,
            name: name.to_owned(),
            team,
            active,
            origin: Some(origin),
        }
    }

    fn spawns() -> BTreeMap<u8, SpawnPointInfo> {
        [
            spawn(1, "Axis Depot", Team::Axis, true, Vec3::new(0.0, 0.0, 0.0)),
            spawn(
                2,
                "Allied Camp",
                Team::Allies,
                true,
                Vec3::new(100.0, 0.0, 0.0),
            ),
            spawn(
                3,
                "Forward Bunker",
                Team::Axis,
                false,
                Vec3::new(90.0, 0.0, 0.0),
            ),
            spawn(4, "Old City", Team::Axis, true, Vec3::new(500.0, 0.0, 0.0)),
        ]
        .into_iter()
        .map(|s| (s.index - 1, s))
        .collect()
    }

    /// Runs `lines` through the real command buffer resolution with the cgame commands added.
    fn run(lines: &[&str], connected: bool) -> (Vec<String>, Vec<String>, ConsoleState) {
        let mut registry = CommandRegistry::with_builtins();
        register_cgame_commands(&mut registry);
        let mut buffer = CommandBuffer::new();
        let mut cvars = CvarRegistry::new();
        let mut binds = KeyBindTable::empty();
        let mut buttons = KButtons::default();
        let mut console = ConsoleState::default();
        console.scrollback.clear();
        let mut ctx = CmdContext {
            buffer: &mut buffer,
            registry: &registry,
            cvars: &mut cvars,
            binds: &mut binds,
            buttons: &mut buttons,
            console: &mut console,
            vfs: None,
            connected,
            dispatched: Vec::new(),
            forwarded: Vec::new(),
        };
        for line in lines {
            execute_string(&mut ctx, line);
        }
        let dispatched = ctx
            .dispatched
            .iter()
            .map(|a| a.raw().trim().to_owned())
            .collect();
        let forwarded = ctx.forwarded.clone();
        (dispatched, forwarded, console)
    }

    #[test]
    fn console_game_commands_reach_the_server_when_connected() {
        let (dispatched, forwarded, _) = run(
            &["kill", "team r 1 23", "callvote map oasis", "follownext"],
            true,
        );
        assert_eq!(dispatched, vec!["kill".to_owned()]);
        assert_eq!(
            forwarded,
            vec![
                "team r 1 23".to_owned(),
                "callvote map oasis".to_owned(),
                "follownext".to_owned()
            ]
        );
        let (dispatched, forwarded, console) = run(&["kill", "follownext"], false);
        assert!(dispatched.is_empty() && forwarded.is_empty());
        assert!(
            console
                .scrollback
                .iter()
                .any(|l| l.contains("Unknown command"))
        );
    }

    #[test]
    fn class_builds_the_team_command_for_the_current_team() {
        let args = CmdArgs::tokenize("class m");
        let none = [0; SK_NUM_SKILLS];
        let mut light4 = none;
        light4[SkillCategory::LightWeapons as usize] = 4;
        // Axis Medic: MP40 (3) + Luger (2); Allies Medic with light weapons 4: Thompson (8) +
        // akimbo Colts (vanilla `etmain` WP_AKIMBO_COLT = 37; ET:Legacy 35).
        assert_eq!(
            class_command(&args, Team::Axis, &none).unwrap(),
            "team r 1 3 2"
        );
        assert_eq!(
            class_command(&args, Team::Allies, &light4).unwrap(),
            "team b 1 8 37"
        );
        let eng = CmdArgs::tokenize("class e 2");
        assert_eq!(
            class_command(&eng, Team::Axis, &none).unwrap(),
            "team r 2 23 2"
        );
        assert!(class_command(&CmdArgs::tokenize("class e 9"), Team::Axis, &none).is_err());
        assert!(class_command(&CmdArgs::tokenize("class x"), Team::Axis, &none).is_err());
        assert_eq!(
            class_command(&args, Team::Spectator, &none).unwrap_err(),
            "class: must be in a team."
        );
        assert!(class_command(&CmdArgs::tokenize("class"), Team::Axis, &none).is_err());
    }

    #[test]
    fn class_honours_the_optional_secondary_weapon() {
        let none = [0; SK_NUM_SKILLS];
        let mut heavy4 = none;
        heavy4[SkillCategory::HeavyWeapons as usize] = 4;
        let class = |line: &str, skills: &[u8]| {
            class_command(&CmdArgs::tokenize(line), Team::Axis, skills).unwrap()
        };
        let wire = |w: WeaponId| ServerGame::Etmain.weapon_to_wire(w.as_i32());
        let akimbo = wire(WeaponId::AkimboLuger);
        assert_eq!(akimbo, 38);
        // `weapon2` picks from `classSecondaryWeapons` (the server checks the skill).
        assert_eq!(class("class m 1 2", &none), format!("team r 1 3 {akimbo}"));
        assert_eq!(class("class m 1 1", &none), "team r 1 3 2");
        // Out of range: the best secondary the skills allow.
        assert_eq!(class("class m 1 9", &none), "team r 1 3 2");
        // Heavy Weapons 4 soldiers carry an SMG secondary, never the primary twice.
        let mg42 = wire(WeaponId::MobileMg42);
        assert_eq!(mg42, 31);
        assert_eq!(class("class s 2", &heavy4), format!("team r 0 {mg42} 3"));
        assert_eq!(class("class s 2 3", &none), format!("team r 0 {mg42} 3"));
        assert_eq!(class("class s 1 3", &heavy4), "team r 0 3 2");
        assert_eq!(class("class s 1", &heavy4), "team r 0 3 2");
    }

    #[test]
    fn class_uses_the_legacy_mods_primary_weapons() {
        let none = [0; SK_NUM_SKILLS];
        let legacy = |line: &str, team| {
            super::class_command(&CmdArgs::tokenize(line), team, &none, ServerGame::Legacy).unwrap()
        };
        // `bg_classes.c` (`legacy`): Allied soldier MG / panzer slots are WP_MOBILE_BROWNING (49)
        // and WP_BAZOOKA (53); Axis mortar WP_MORTAR2 (51); Axis covert SMG WP_MP34 (54).
        assert_eq!(legacy("class s 2", Team::Allies), "team b 0 49 7");
        assert_eq!(legacy("class s 4", Team::Allies), "team b 0 53 7");
        assert_eq!(legacy("class s 5", Team::Axis), "team r 0 51 2");
        assert_eq!(legacy("class s 2", Team::Axis), "team r 0 30 2");
        assert_eq!(legacy("class c", Team::Axis), "team r 4 54 14");
        assert_eq!(legacy("class c", Team::Allies), "team b 4 10 39");
        // Vanilla keeps the shared weapons.
        let vanilla = class_command(&CmdArgs::tokenize("class s 4"), Team::Allies, &none);
        assert_eq!(vanilla.unwrap(), "team b 0 5 7");
        assert_eq!(
            class_spawn_message(Team::Axis, PlayerClass::CovertOps, 54),
            "You will spawn as an Axis Covert Ops with a MP 34."
        );

        let ids = |game| class_primary_weapons(game, Team::Allies, PlayerClass::Soldier);
        assert!(ids(ServerGame::Legacy).contains(&WeaponId::Bazooka));
        assert!(ids(ServerGame::Etmain).contains(&WeaponId::Panzerfaust));
        assert_eq!(
            game_primary_weapon(ServerGame::Etmain, Team::Allies, WeaponId::Bazooka),
            WeaponId::Panzerfaust
        );
    }

    #[test]
    fn spawn_point_listing_completion_and_closest() {
        let s = spawns();
        let text = list_spawn_points(&s);
        assert!(text.contains("Auto Pick"));
        assert!(text.contains("Axis Depot") && text.contains("Allied Camp"));
        assert!(text.contains("^9[ 3] X Forward Bunker"));

        let list: Vec<(u8, String)> = s.values().map(|p| (p.index, p.name.clone())).collect();
        assert_eq!(
            spawn_point_completions(&list, ""),
            vec!["0", "1", "2", "3", "4"]
        );
        assert_eq!(spawn_point_completions(&list, "3"), vec!["3"]);

        // The inactive bunker and the Allied camp are skipped for Axis.
        assert_eq!(
            closest_spawn_point(&s, Team::Axis, Vec3::new(95.0, 0.0, 0.0)),
            Some(1)
        );
        assert_eq!(
            closest_spawn_point(&s, Team::Allies, Vec3::new(400.0, 0.0, 0.0)),
            Some(2)
        );
        assert_eq!(
            setspawnpt_command(&CmdArgs::tokenize("setspawnpt 2")).unwrap(),
            "setspawnpt 2"
        );
        assert!(setspawnpt_command(&CmdArgs::tokenize("setspawnpt")).is_err());
    }
}
