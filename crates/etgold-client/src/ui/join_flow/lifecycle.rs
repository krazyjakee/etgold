//! Join-flow lifecycle: loadout refresh, deploy blockers / rejections and the per-frame sync
//! system that opens, advances and closes the flow.

use super::*;

/// Ensures `limbo.selected_class` and `limbo.selected_weapon` are valid and not disabled by
/// `CS_TEAMRESTRICTIONS` for `limbo.selected_team` and `limbo.server_game`, preserving valid
/// selections wherever possible.
pub fn refresh_loadout_for_selection(limbo: &mut LimboViewModel, state: Option<&CGameState>) {
    if limbo.selected_team == Team::Spectator {
        return;
    }
    if let Some(s) = state {
        let avail = LimboAvailability::compute(s, limbo);
        if avail.classes[class_index(limbo.selected_class)].disabled
            && let Some(fallback_class) = PlayerClass::ALL
                .into_iter()
                .find(|&c| !avail.classes[class_index(c)].disabled)
        {
            limbo.selected_class = fallback_class;
            limbo.secondary_manually_set = false;
            limbo.selected_secondary = WeaponId::None;
        }
    }

    let weapons = limbo.primary_weapons();
    let current_ok = weapons.iter().any(|&w| w == limbo.selected_weapon)
        && !state
            .and_then(|s| weapon_limit(s, limbo, &limbo.selected_weapon))
            .is_some_and(|l| l.disabled);
    if !current_ok {
        let pick = weapons
            .iter()
            .copied()
            .find(|&w| {
                !state
                    .and_then(|s| weapon_limit(s, limbo, w))
                    .is_some_and(|l| l.disabled)
            })
            .or_else(|| weapons.first().copied());
        if let Some(weapon) = pick {
            limbo.selected_weapon = weapon.to_owned();
        }
    }
}

/// Returns a human-readable reason if the currently chosen team, class, or primary weapon is
/// currently blocked by server restrictions before clicking Deploy.
#[must_use]
pub fn deploy_blocker_reason(
    limbo: &LimboViewModel,
    team: Team,
    state: Option<&CGameState>,
    avail: &TeamJoinAvailability,
) -> Option<String> {
    if let Some(status) = avail.status(team)
        && status.blocked
    {
        return Some(
            status
                .reason
                .clone()
                .unwrap_or_else(|| format!("{} is currently unavailable.", team.label())),
        );
    }
    let s = state?;
    let limbo_avail = LimboAvailability::compute(s, limbo);
    let class_lim = limbo_avail.classes[class_index(limbo.selected_class)];
    if class_lim.disabled {
        return Some(match class_lim.max {
            Some(max) => format!(
                "{} limit reached ({}/{max}) on {}. Choose another class.",
                limbo.selected_class.label(),
                class_lim.count,
                team.label()
            ),
            None => format!(
                "{} is unavailable on {}. Choose another class.",
                limbo.selected_class.label(),
                team.label()
            ),
        });
    }
    if let Some(weap_lim) = weapon_limit(s, limbo, &limbo.selected_weapon)
        && weap_lim.disabled
    {
        return Some(match weap_lim.max {
            Some(max) => format!(
                "{} limit reached ({}/{max}) on {}. Choose another weapon.",
                limbo.selected_weapon,
                weap_lim.count,
                team.label()
            ),
            None => format!(
                "{} is unavailable on {}. Choose another weapon.",
                limbo.selected_weapon,
                team.label()
            ),
        });
    }
    None
}

/// Strips `[lon]`/`[lof]` localization markers, Quake `^x` color codes, and surrounding
/// whitespace, then returns `Some(clean_reason)` when `raw` matches a server team/class/weapon
/// deployment rejection message on ET 2.60b or ET:Legacy.
#[must_use]
pub fn classify_deploy_rejection(raw: &str) -> Option<String> {
    let no_loc = raw.replace("[lon]", "").replace("[lof]", "");
    let clean = strip_colors(&no_loc)
        .replace(['\r', '\n'], " ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if clean.is_empty() {
        return None;
    }
    let lower = clean.to_ascii_lowercase();

    // Never treat normal join confirmations as rejections.
    if lower.contains("joined the axis")
        || lower.contains("joined the allies")
        || lower.contains("joined the spectators")
        || lower.contains("you will spawn as")
    {
        return None;
    }

    const REJECTION_PATTERNS: &[&str] = &[
        "too many players",
        "team is full",
        "teams are full",
        "team is locked",
        "teams are locked",
        "unbalanced",
        "team balance",
        "force balance",
        "even teams",
        "not allowed to join",
        "cannot join",
        "can't join",
        "cannot switch",
        "can't switch",
        "class is full",
        "class is restricted",
        "weapon is restricted",
        "weapon disabled",
        "class disabled",
        "limit reached",
        "too many soldiers",
        "too many medics",
        "too many engineers",
        "too many field",
        "too many covert",
        "too many panzer",
        "too many bazooka",
        "too many mortar",
        "too many flamer",
        "too many mg",
        "too many rifle",
        "you must wait",
        "no more reinforcements",
        "restricted",
    ];

    let matched = REJECTION_PATTERNS.iter().any(|pat| lower.contains(pat))
        || (lower.contains("locked")
            && (lower.contains("axis") || lower.contains("allies") || lower.contains("team")));

    matched.then_some(clean)
}

pub(super) fn live_server_toggles_and_balance(session: &ClientGameSession) -> (u32, bool) {
    let Some(gs) = session.net.as_ref().and_then(NetClient::gamestate) else {
        return (0, false);
    };
    let toggles = session
        .cgame
        .state
        .wire_configstring_index(CS_SERVERTOGGLES)
        .and_then(|index| gs.configstrings.get(&index))
        .map_or(0, |cs| server_toggles(cs));
    let balance = gs
        .server_info()
        .get("g_teamForceBalance")
        .is_some_and(|v| v.trim() != "0" && !v.trim().is_empty());
    (toggles, balance)
}

pub(super) fn local_reinforce_seconds(state: &CGameState, cg_time_ms: i32, team: CgTeam) -> u32 {
    let mi = &state.match_info;
    let (interval, offset) = match team {
        CgTeam::Axis => (mi.axis_reinforce_interval_ms, mi.axis_reinforce_offset_ms),
        CgTeam::Allies => (
            mi.allies_reinforce_interval_ms,
            mi.allies_reinforce_offset_ms,
        ),
        _ => return 0,
    };
    reinforce_seconds(cg_time_ms, mi.level_start_time_ms, interval, offset, 0)
        .max(0)
        .cast_unsigned()
}

/// `Update` (before `sync_gameplay_input_capture_system`): tracks fresh live connections,
/// ingests server rejection commands, resolves pending deployments, and keeps
/// `UiOverlays::show_join_flow` synchronized with [`JoinFlowState::open`].
#[allow(clippy::too_many_arguments)]
pub fn sync_join_flow_lifecycle_system(
    time: Res<Time<Real>>,
    screen: Res<State<UiScreen>>,
    mut overlays: ResMut<UiOverlays>,
    mut limbo: ResMut<LimboViewModel>,
    mut join_flow: ResMut<JoinFlowState>,
    session: Option<Res<ClientGameSession>>,
    frame: Option<Res<LiveFrame>>,
    demo: Option<Res<DemoPlayback>>,
    debriefing: Option<Res<DebriefingState>>,
    mut server_cmds: MessageReader<UiServerCommand>,
) {
    let demo_active = demo.as_deref().is_some_and(DemoPlayback::active);
    let connection = session.as_deref().and_then(live_connection_id);
    let cgame_state = session.as_deref().map(|s| &s.cgame.state);
    let snap_ps = session
        .as_deref()
        .and_then(|s| s.cgame.interpolator.snap())
        .map(|s| &s.player_state);
    let match_ready = frame.as_deref().is_some_and(|f| f.active) && snap_ps.is_some();

    let (local_team, local_class, shoutcaster, intermission, local_reinforce_secs) =
        if let Some(state) = cgame_state {
            let local = state.local_player();
            let cg_team_cur = local.map_or(CgTeam::Spectator, |p| p.team);
            let cg_time_ms = frame
                .as_deref()
                .map_or(state.server_time_ms, |f| f.cg_time_ms);
            (
                local.map(|p| ui_team(p.team)),
                local.map(|p| ui_class(p.latched_class)),
                state.cast.is_shoutcaster(state.local_client_num),
                state.match_info.game_state == GameStateKind::Intermission
                    || debriefing.as_deref().is_some_and(|d| d.show),
                local_reinforce_seconds(state, cg_time_ms, cg_team_cur),
            )
        } else {
            (
                None,
                None,
                false,
                debriefing.as_deref().is_some_and(|d| d.show),
                0,
            )
        };

    let local_alive = snap_ps.is_some_and(|ps| {
        let health = ps.stats.get(STAT_HEALTH).copied().map_or(0, i32::from);
        let in_limbo = PmFlags::from_bits_truncate(ps.pm_flags as u32).contains(PmFlags::LIMBO);
        health > 0 && !in_limbo
    });

    for UiServerCommand(cmd) in server_cmds.read() {
        join_flow.on_server_command(cmd);
    }

    let server_id = session
        .as_deref()
        .and_then(|s| s.net.as_ref())
        .map_or(0, NetClient::server_id);
    let snapshot = JoinFlowSnapshot {
        screen: *screen.get(),
        connection,
        server_id,
        demo_active,
        match_ready,
        intermission,
        local_team,
        local_class,
        shoutcaster,
        local_alive,
        local_reinforce_secs,
        limbo_open: overlays.show_limbo,
        now_secs: time.elapsed_secs_f64(),
    };
    join_flow.sync_lifecycle(&snapshot, &mut limbo, cgame_state);

    if overlays.show_join_flow != join_flow.open {
        overlays.show_join_flow = join_flow.open;
    }
}
