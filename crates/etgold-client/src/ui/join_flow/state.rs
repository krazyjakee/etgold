//! Guided join-flow state machine, team availability, and server lifecycle sync.

use std::net::SocketAddr;

use bevy::prelude::*;
use etgold_cgame::{CGameState, GameStateKind, Team as CgTeam, WeaponId};
use etgold_cvar::{CmdArgs, strip_colors};
use etgold_net::{ConnectionState, NetClient};
use etgold_physics::{PmFlags, STAT_HEALTH};

use crate::audio::announcer::reinforce_seconds;
use crate::bridge::ClientGameSession;
use crate::bridge::net_loop::LiveFrame;
use crate::bridge::viewmodels::{ui_class, ui_team};
use crate::demo_play::DemoPlayback;
use crate::ui::debriefing::DebriefingState;
use crate::ui::limbo::{LimboAvailability, class_index, sync_limbo_from_server, weapon_limit};
use crate::ui::state::{LimboViewModel, PlayerClass, Team, UiOverlays, UiScreen};
use crate::ui::stats::UiServerCommand;
use crate::ui::vote_menu::{
    CS_SERVERTOGGLES, CV_SVS_BALANCEDTEAMS, CV_SVS_LOCKTEAMS, server_toggles,
};

use super::{DEFAULT_DEPLOY_REJECT_REASON, DEPLOY_SUBMIT_TIMEOUT_SECS};

/// within the same connection, changed on disconnect or a fresh `connect`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct LiveConnectionId {
    /// Remote server UDP address, if resolved.
    pub server_addr: Option<SocketAddr>,
    /// Local ephemeral UDP socket address bound for this client.
    pub local_addr: SocketAddr,
    /// Server handshake challenge token for this connection.
    pub challenge: i32,
}

/// Extracts the active [`LiveConnectionId`] when connected (`ConnectionState::Connected` or
/// higher), or `None` when offline, disconnecting, or playing a demo.
#[must_use]
pub fn live_connection_id(session: &ClientGameSession) -> Option<LiveConnectionId> {
    let net = session.net.as_ref()?;
    if net.state() < ConnectionState::Connected {
        return None;
    }
    Some(LiveConnectionId {
        server_addr: net.server_addr(),
        local_addr: net.local_addr(),
        challenge: net.challenge(),
    })
}

/// Active step in the 4-step guided match join flow.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum JoinStep {
    /// Step 1: Choose Allies, Axis, or Spectator.
    #[default]
    Team,
    /// Step 2: Choose one of the five playable W:ET classes.
    Class,
    /// Step 3: Choose primary and supported secondary weapons.
    Weapon,
    /// Step 4: Review selection and Deploy.
    Deploy,
}

impl JoinStep {
    /// All four steps in canonical order.
    pub const ALL: [Self; 4] = [Self::Team, Self::Class, Self::Weapon, Self::Deploy];

    /// 1-based step index (`1..=4`).
    #[must_use]
    pub const fn number(self) -> usize {
        match self {
            Self::Team => 1,
            Self::Class => 2,
            Self::Weapon => 3,
            Self::Deploy => 4,
        }
    }

    /// Short uppercase step title shown in the progress strip.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Team => "TEAM",
            Self::Class => "CLASS",
            Self::Weapon => "WEAPON",
            Self::Deploy => "DEPLOY",
        }
    }

    /// Previous step for Back navigation.
    #[must_use]
    pub const fn prev(self) -> Option<Self> {
        match self {
            Self::Team => None,
            Self::Class => Some(Self::Team),
            Self::Weapon => Some(Self::Class),
            Self::Deploy => Some(Self::Weapon),
        }
    }

    /// Next step for forward navigation.
    #[must_use]
    pub const fn next(self) -> Option<Self> {
        match self {
            Self::Team => Some(Self::Class),
            Self::Class => Some(Self::Weapon),
            Self::Weapon => Some(Self::Deploy),
            Self::Deploy => None,
        }
    }
}

/// Deployment lifecycle feedback shown on Step 4.
#[derive(Debug, Clone, PartialEq, Default)]
pub enum DeployStatus {
    /// Ready for the player to click Deploy.
    #[default]
    Ready,
    /// Deployment command was sent; awaiting server confirmation.
    Submitting {
        /// Requested team (`Axis` or `Allies`).
        requested_team: Team,
        /// Requested class.
        requested_class: PlayerClass,
        /// Monotonic client time (seconds) when the deploy command was emitted.
        submitted_at_secs: f64,
    },
    /// Server accepted the choice and queued the player for the next reinforcement wave.
    WaitingToSpawn {
        /// Accepted team (`Axis` or `Allies`).
        team: Team,
        /// Accepted class.
        class: PlayerClass,
        /// Seconds remaining until the next reinforcement wave (`0` if imminent / warmup).
        reinforce_secs: u32,
    },
    /// Server rejected the choice (e.g. team full/locked/balanced or restricted loadout).
    Rejected {
        /// Human-readable server reason or recovery guidance.
        reason: String,
    },
}

/// Availability and restriction details for a single playable team on Step 1.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TeamChoiceStatus {
    /// Current players on this team (local player included if already on it).
    pub count: usize,
    /// Per-team player cap from `CS_TEAMRESTRICTIONS` (`m`), when set (`> 0`).
    pub max_players: Option<usize>,
    /// Whether joining this team is currently blocked by server restrictions.
    pub blocked: bool,
    /// Human-readable explanation when `blocked` is true.
    pub reason: Option<String>,
}

/// Computed team counts and server restrictions for Step 1.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TeamJoinAvailability {
    /// Allied team status.
    pub allies: TeamChoiceStatus,
    /// Axis team status.
    pub axis: TeamChoiceStatus,
    /// Current spectator count.
    pub spectator_count: usize,
    /// Whether team balance (`CV_SVS_BALANCEDTEAMS` / `g_teamForceBalance`) is active.
    pub balanced_teams: bool,
    /// Whether server team lock (`CV_SVS_LOCKTEAMS`) is active.
    pub teams_locked: bool,
}

impl TeamJoinAvailability {
    /// Computes live team counts and server-enforced team restrictions from `state`,
    /// `CS_SERVERTOGGLES`, and `g_teamForceBalance`.
    #[must_use]
    pub fn compute(state: &CGameState, server_toggles_bits: u32, force_balance: bool) -> Self {
        let local = state.local_client_num;
        let local_team = state.local_player().map(|p| p.team);
        let mut axis_total = 0usize;
        let mut allies_total = 0usize;
        let mut spectator_count = 0usize;
        let mut axis_others = 0usize;
        let mut allies_others = 0usize;

        for p in state.players.values() {
            match p.team {
                CgTeam::Axis => {
                    axis_total += 1;
                    if p.client_num != local {
                        axis_others += 1;
                    }
                }
                CgTeam::Allies => {
                    allies_total += 1;
                    if p.client_num != local {
                        allies_others += 1;
                    }
                }
                CgTeam::Spectator | CgTeam::Free => spectator_count += 1,
            }
        }

        let max_players = usize::try_from(state.team_restrictions.max_players)
            .ok()
            .filter(|&m| m > 0);
        let balanced_teams = (server_toggles_bits & CV_SVS_BALANCEDTEAMS) != 0 || force_balance;
        let teams_locked = (server_toggles_bits & CV_SVS_LOCKTEAMS) != 0;

        let build_status = |team: CgTeam, total: usize, others: usize, opp_others: usize| {
            let already_on = local_team == Some(team);
            let opp_label = if team == CgTeam::Allies {
                "Axis"
            } else {
                "Allies"
            };
            let (blocked, reason) = if let Some(cap) = max_players
                && others >= cap
                && !already_on
            {
                (true, Some(format!("Team is full ({total}/{cap} players).")))
            } else if balanced_teams && others > opp_others && !already_on {
                (
                    true,
                    Some(format!(
                        "Team balance active ({others} vs {opp_others}) — join {opp_label}."
                    )),
                )
            } else {
                (false, None)
            };
            TeamChoiceStatus {
                count: total,
                max_players,
                blocked,
                reason,
            }
        };

        Self {
            allies: build_status(CgTeam::Allies, allies_total, allies_others, axis_others),
            axis: build_status(CgTeam::Axis, axis_total, axis_others, allies_others),
            spectator_count,
            balanced_teams,
            teams_locked,
        }
    }

    /// Returns restriction details for a playable team (`Allies` or `Axis`).
    #[must_use]
    pub fn status(&self, team: Team) -> Option<&TeamChoiceStatus> {
        match team {
            Team::Allies => Some(&self.allies),
            Team::Axis => Some(&self.axis),
            Team::Spectator => None,
        }
    }

    /// Returns `true` if `team` is blocked by server restrictions.
    #[must_use]
    pub fn is_blocked(&self, team: Team) -> bool {
        self.status(team).is_some_and(|s| s.blocked)
    }
}

/// Per-frame snapshot of match state consumed by [`JoinFlowState::sync_lifecycle`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct JoinFlowSnapshot {
    /// Current top-level client screen.
    pub screen: UiScreen,
    /// Active live server connection ID (`None` when disconnected, offline, or in a demo).
    pub connection: Option<LiveConnectionId>,
    /// Whether demo playback is active.
    pub demo_active: bool,
    /// Whether a live cgame frame with a valid snapshot is active.
    pub match_ready: bool,
    /// Whether the match is in intermission or debriefing.
    pub intermission: bool,
    /// Local player's server-assigned team (`None` if not yet present in `CS_PLAYERS`).
    pub local_team: Option<Team>,
    /// Local player's server-assigned latched class.
    pub local_class: Option<PlayerClass>,
    /// Whether the local player is a shoutcaster.
    pub shoutcaster: bool,
    /// Whether the local player is currently spawned and alive (`health > 0 && !PMF_LIMBO`).
    pub local_alive: bool,
    /// Seconds until the local player's team reinforcement wave.
    pub local_reinforce_secs: u32,
    /// Whether the classic Limbo menu (`L`) is currently open.
    pub limbo_open: bool,
    /// Monotonic client time in seconds.
    pub now_secs: f64,
}

/// Resource driving the guided 4-step match join flow (#377).
#[derive(Resource, Debug, Clone, Default)]
pub struct JoinFlowState {
    /// Whether the guided join flow modal is currently open.
    pub open: bool,
    /// Current step (`Team` -> `Class` -> `Weapon` -> `Deploy`).
    pub step: JoinStep,
    /// Playable team selected inside the flow (`Some(Allies)` / `Some(Axis)`), if picked.
    pub chosen_team: Option<Team>,
    /// Connection for which initial auto-open has already been handled.
    pub handled_connection: Option<LiveConnectionId>,
    /// Deployment submission / spawn-wave / rejection status for Step 4.
    pub deploy_status: DeployStatus,
    /// Latest server rejection message observed while the flow is open.
    pub last_rejection: Option<String>,
}

impl JoinFlowState {
    /// Closes the guided join flow while preserving [`Self::handled_connection`] so it does not
    /// re-open automatically during normal respawns or map transitions.
    pub fn close(&mut self) {
        self.open = false;
        self.deploy_status = DeployStatus::Ready;
    }

    /// Resets connection-scoped state on disconnect, offline play, or demo playback.
    pub fn reset_connection(&mut self) {
        self.open = false;
        self.step = JoinStep::Team;
        self.chosen_team = None;
        self.handled_connection = None;
        self.deploy_status = DeployStatus::Ready;
        self.last_rejection = None;
    }

    /// Reopens the guided flow at Step 1 from the spectator Deploy action.
    pub fn reopen_for_deploy(&mut self) {
        self.open = true;
        self.step = JoinStep::Team;
        self.deploy_status = DeployStatus::Ready;
        self.last_rejection = None;
    }

    /// Advances lifecycle transitions from the live match snapshot.
    pub fn sync_lifecycle(
        &mut self,
        snap: &JoinFlowSnapshot,
        limbo: &mut LimboViewModel,
        cgame_state: Option<&CGameState>,
    ) {
        if snap.demo_active || snap.connection.is_none() {
            self.reset_connection();
            return;
        }
        let Some(conn_id) = snap.connection else {
            return;
        };

        if snap.screen != UiScreen::InGame || snap.intermission {
            // Keep `handled_connection` intact so map transitions within the same connection
            // never re-trigger initial auto-open.
            self.close();
            return;
        }

        if snap.limbo_open {
            // Classic Limbo Menu (`L`) always takes precedence without fighting.
            self.close();
            return;
        }

        // Auto-open once per fresh live connection as soon as the match is ready and the player
        // is unassigned/spectating.
        if self.handled_connection != Some(conn_id)
            && snap.match_ready
            && let Some(local_team) = snap.local_team
        {
            self.handled_connection = Some(conn_id);
            if local_team == Team::Spectator && !snap.shoutcaster {
                if let Some(state) = cgame_state {
                    sync_limbo_from_server(limbo, state);
                }
                self.open = true;
                self.step = JoinStep::Team;
                self.chosen_team = None;
                self.deploy_status = DeployStatus::Ready;
                self.last_rejection = None;
            }
        }

        if !self.open {
            return;
        }

        match self.deploy_status.clone() {
            DeployStatus::Submitting {
                requested_team,
                requested_class,
                submitted_at_secs,
            } => {
                if snap.local_team == Some(requested_team) {
                    if snap.local_alive {
                        self.close();
                    } else {
                        self.deploy_status = DeployStatus::WaitingToSpawn {
                            team: requested_team,
                            class: snap.local_class.unwrap_or(requested_class),
                            reinforce_secs: snap.local_reinforce_secs,
                        };
                    }
                } else if snap.now_secs - submitted_at_secs >= DEPLOY_SUBMIT_TIMEOUT_SECS {
                    let reason = match &self.last_rejection {
                        Some(reason) => reason.clone(),
                        None => DEFAULT_DEPLOY_REJECT_REASON.to_owned(),
                    };
                    self.deploy_status = DeployStatus::Rejected { reason };
                }
            }
            DeployStatus::WaitingToSpawn { team, class, .. } => {
                if snap.local_team == Some(team) && snap.local_alive {
                    self.close();
                } else if snap.local_team != Some(team) {
                    self.deploy_status = DeployStatus::Ready;
                } else {
                    self.deploy_status = DeployStatus::WaitingToSpawn {
                        team,
                        class: snap.local_class.unwrap_or(class),
                        reinforce_secs: snap.local_reinforce_secs,
                    };
                }
            }
            DeployStatus::Ready | DeployStatus::Rejected { .. } => {}
        }
    }

    /// Inspects an incoming reliable server command (`cp`, `cpm`, `print`) for team/class/weapon
    /// rejection notices while the flow is open.
    pub fn on_server_command(&mut self, raw_command: &str) {
        if !self.open {
            return;
        }
        let args = CmdArgs::tokenize(raw_command);
        if !matches!(args.argv(0), "cp" | "cpm" | "print") {
            return;
        }
        let Some(reason) = classify_deploy_rejection(args.argv(1)) else {
            return;
        };
        self.last_rejection = Some(reason.clone());
        if matches!(self.deploy_status, DeployStatus::Submitting { .. }) {
            self.deploy_status = DeployStatus::Rejected { reason };
        }
    }

    /// Step 1 action: selects `Allies` or `Axis` (when not blocked), refreshes available class
    /// and weapon loadout cleanly, and advances to Step 2.
    pub fn select_team_and_advance(
        &mut self,
        team: Team,
        limbo: &mut LimboViewModel,
        state: Option<&CGameState>,
        avail: &TeamJoinAvailability,
    ) -> bool {
        if !matches!(team, Team::Allies | Team::Axis) || avail.is_blocked(team) {
            return false;
        }
        let team_changed = limbo.selected_team != team;
        limbo.selected_team = team;
        if team_changed {
            limbo.secondary_manually_set = false;
            limbo.selected_secondary = WeaponId::None;
        }
        refresh_loadout_for_selection(limbo, state);
        self.chosen_team = Some(team);
        self.step = JoinStep::Class;
        self.deploy_status = DeployStatus::Ready;
        self.last_rejection = None;
        true
    }

    /// Step 1 action: chooses Spectator and closes the flow immediately.
    /// Returns `true` if the player was previously on a playable team and needs `team s 0 0 0`
    /// sent via `LimboActionEvent::ConfirmAndClose`.
    pub fn choose_spectator(
        &mut self,
        limbo: &mut LimboViewModel,
        current_server_team: Option<Team>,
    ) -> bool {
        limbo.selected_team = Team::Spectator;
        self.chosen_team = None;
        self.close();
        matches!(current_server_team, Some(Team::Axis | Team::Allies))
    }

    /// Step 2 action: selects `class` if allowed on the chosen team, refreshing available weapons.
    pub fn select_class(
        &mut self,
        class: PlayerClass,
        limbo: &mut LimboViewModel,
        state: Option<&CGameState>,
    ) -> bool {
        if let Some(s) = state {
            let avail = LimboAvailability::compute(s, limbo);
            let limit = avail.classes[class_index(class)];
            if limit.disabled && limbo.selected_class != class {
                return false;
            }
        }
        if limbo.selected_class != class {
            limbo.selected_class = class;
            limbo.secondary_manually_set = false;
            limbo.selected_secondary = WeaponId::None;
        }
        refresh_loadout_for_selection(limbo, state);
        self.deploy_status = DeployStatus::Ready;
        true
    }

    /// Step 3 action: selects primary `weapon` if valid and allowed for the current team/class.
    pub fn select_weapon(
        &mut self,
        weapon: &str,
        limbo: &mut LimboViewModel,
        state: Option<&CGameState>,
    ) -> bool {
        if !limbo.primary_weapons().contains(&weapon) {
            return false;
        }
        if let Some(s) = state
            && let Some(limit) = weapon_limit(s, limbo, weapon)
            && limit.disabled
            && limbo.selected_weapon != weapon
        {
            return false;
        }
        limbo.selected_weapon = weapon.to_owned();
        self.deploy_status = DeployStatus::Ready;
        true
    }

    /// Step 3 action: selects an unlocked secondary weapon.
    pub fn select_secondary(&mut self, weapon: WeaponId, limbo: &mut LimboViewModel) {
        limbo.selected_secondary = weapon;
        limbo.secondary_manually_set = true;
        self.deploy_status = DeployStatus::Ready;
    }

    /// Navigates back one step while preserving all valid team/class/weapon choices.
    pub fn go_back(&mut self) {
        if let Some(prev) = self.step.prev() {
            self.step = prev;
            if matches!(
                self.deploy_status,
                DeployStatus::Submitting { .. } | DeployStatus::WaitingToSpawn { .. }
            ) {
                self.deploy_status = DeployStatus::Ready;
            }
        }
    }

    /// Jumps directly to an earlier step (or current step) via the breadcrumb bar.
    pub fn go_to_step(&mut self, target: JoinStep) {
        if target.number() <= self.step.number() {
            self.step = target;
            if matches!(
                self.deploy_status,
                DeployStatus::Submitting { .. } | DeployStatus::WaitingToSpawn { .. }
            ) {
                self.deploy_status = DeployStatus::Ready;
            }
        }
    }

    /// Advances forward one step (when the current step's selection is valid).
    pub fn advance_step(
        &mut self,
        limbo: &mut LimboViewModel,
        state: Option<&CGameState>,
        avail: &TeamJoinAvailability,
    ) -> bool {
        match self.step {
            JoinStep::Team => {
                let Some(team) = self.chosen_team else {
                    return false;
                };
                self.select_team_and_advance(team, limbo, state, avail)
            }
            JoinStep::Class => {
                if self.chosen_team.is_none() {
                    return false;
                }
                refresh_loadout_for_selection(limbo, state);
                self.step = JoinStep::Weapon;
                true
            }
            JoinStep::Weapon => {
                if self.chosen_team.is_none() {
                    return false;
                }
                refresh_loadout_for_selection(limbo, state);
                self.step = JoinStep::Deploy;
                true
            }
            JoinStep::Deploy => false,
        }
    }

    /// Step 4 action: validates the selected loadout against current server restrictions and
    /// transitions into [`DeployStatus::Submitting`]. Returns `true` when the caller should emit
    /// [`LimboActionEvent::ConfirmAndClose`].
    pub fn begin_deploy(
        &mut self,
        limbo: &mut LimboViewModel,
        state: Option<&CGameState>,
        avail: &TeamJoinAvailability,
        now_secs: f64,
    ) -> bool {
        let team = self
            .chosen_team
            .filter(|t| matches!(t, Team::Allies | Team::Axis));
        let Some(team) = team else {
            self.deploy_status = DeployStatus::Rejected {
                reason: "Choose Allies or Axis before deploying.".to_owned(),
            };
            return false;
        };
        if let Some(reason) = deploy_blocker_reason(limbo, team, state, avail) {
            self.deploy_status = DeployStatus::Rejected { reason };
            return false;
        }
        limbo.selected_team = team;
        self.last_rejection = None;
        self.deploy_status = DeployStatus::Submitting {
            requested_team: team,
            requested_class: limbo.selected_class,
            submitted_at_secs: now_secs,
        };
        true
    }
}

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
    let toggles = gs
        .configstrings
        .get(&CS_SERVERTOGGLES)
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

    let snapshot = JoinFlowSnapshot {
        screen: *screen.get(),
        connection,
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
