//! Guided 4-step match join flow (Team -> Class -> Weapon -> Deploy, Issue #377).
//!
//! Opens automatically once on a fresh live server connection when the match is ready and the
//! local player is unassigned/spectating, so new players can choose a team, class, and loadout
//! without knowing the Limbo keybind (`L`). Reuses ETGold's Limbo styling, VFS graphics (with
//! readable fallbacks), server restriction checks, and existing `LimboActionEvent` deployment
//! command path (`team <r|b|s> ...`).

use std::net::SocketAddr;

use bevy::prelude::*;
use bevy_egui::{EguiContexts, egui};
use etgold_cgame::{
    CGameState, GameStateKind, SkillCategory, Team as CgTeam, WeaponId, weapon_def,
};
use etgold_cvar::{CmdArgs, strip_colors};
use etgold_net::{ConnectionState, NetClient};
use etgold_physics::{PmFlags, STAT_HEALTH};

use crate::audio::UiAudioCue;
use crate::audio::announcer::reinforce_seconds;
use crate::bridge::ClientGameSession;
use crate::bridge::cgame_cmds::{secondary_unlocked, secondary_weapons_for};
use crate::bridge::limbo_secondary;
use crate::bridge::net_loop::LiveFrame;
use crate::bridge::viewmodels::{ui_class, ui_team};
use crate::demo_play::DemoPlayback;
use crate::ui::debriefing::DebriefingState;
use crate::ui::ingame_menu::IngameMenuState;
use crate::ui::limbo::{
    LimboAvailability, LimboIcons, cg_class, cg_team, class_fallback_badge, class_index,
    fit_image_size, limit_badge, selected_team_fill, sync_limbo_from_server, team_egui_color,
    weapon_limit, weapon_number_in_game,
};
use crate::ui::state::{
    LimboActionEvent, LimboViewModel, PlayerClass, ServerGame, Team, UiOverlays, UiScreen,
};
use crate::ui::stats::UiServerCommand;
use crate::ui::theme::{
    egui_colors, et_button, et_ingame_frame, et_primary_button, et_subwindow, et_titlebar,
    wire_ui_button_audio,
};
use crate::ui::vfs_assets::UiVfsImages;
use crate::ui::vote_menu::{
    CS_SERVERTOGGLES, CV_SVS_BALANCEDTEAMS, CV_SVS_LOCKTEAMS, server_toggles,
};

/// Seconds to wait for the server to confirm a `team` deploy command before surfacing a
/// recoverable rejection/retry state.
pub const DEPLOY_SUBMIT_TIMEOUT_SECS: f64 = 3.0;
/// Fallback message shown when a deploy submission times out without an explicit server reason.
const DEFAULT_DEPLOY_REJECT_REASON: &str =
    "Server did not accept this deployment. Revise your choice and try again.";

/// Stable identity of one live server connection (unchanged across respawns and map transitions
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

fn live_server_toggles_and_balance(session: &ClientGameSession) -> (u32, bool) {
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

fn local_reinforce_seconds(state: &CGameState, cg_time_ms: i32, team: CgTeam) -> u32 {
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

/// Invalidating cache key for VFS icons registered by [`render_join_flow_system`].
#[derive(Debug, Clone, PartialEq, Eq)]
struct JoinFlowIconsKey {
    has_ui_images: bool,
    server_game: ServerGame,
    selected_team: Team,
    selected_class: PlayerClass,
    selected_weapon: String,
}

/// Per-frame egui texture cache for the guided join flow.
#[derive(Default)]
pub struct JoinFlowCache {
    icons: LimboIcons,
    icons_key: Option<JoinFlowIconsKey>,
}

/// Renders the guided 4-step match join flow overlay (`EguiPrimaryContextPass`).
#[allow(clippy::too_many_arguments)]
pub fn render_join_flow_system(
    mut contexts: EguiContexts,
    time: Res<Time<Real>>,
    screen: Res<State<UiScreen>>,
    mut overlays: ResMut<UiOverlays>,
    mut limbo: ResMut<LimboViewModel>,
    mut join_flow: ResMut<JoinFlowState>,
    mut actions: MessageWriter<LimboActionEvent>,
    session: Option<Res<ClientGameSession>>,
    frame: Option<Res<LiveFrame>>,
    ui_images: Option<Res<UiVfsImages>>,
    ingame_menu: Option<Res<IngameMenuState>>,
    debriefing: Option<Res<DebriefingState>>,
    mut cache: Local<JoinFlowCache>,
) {
    if ui_images.as_ref().is_some_and(|u| u.is_changed()) {
        cache.icons_key = None;
    }
    if *screen.get() != UiScreen::InGame
        || !join_flow.open
        || overlays.show_limbo
        || overlays.show_settings
        || overlays.show_console
        || ingame_menu.as_deref().is_some_and(|m| m.open)
        || debriefing.as_deref().is_some_and(|d| d.show)
    {
        return;
    }

    let has_ui_images = ui_images.is_some();
    let icons_stale = cache.icons_key.as_ref().is_none_or(|k| {
        k.has_ui_images != has_ui_images
            || k.server_game != limbo.server_game
            || k.selected_team != limbo.selected_team
            || k.selected_class != limbo.selected_class
            || k.selected_weapon != limbo.selected_weapon
    });
    if icons_stale {
        cache.icons = ui_images
            .as_deref()
            .map(|imgs| LimboIcons::register(&mut contexts, imgs, &limbo))
            .unwrap_or_default();
        cache.icons_key = Some(JoinFlowIconsKey {
            has_ui_images,
            server_game: limbo.server_game,
            selected_team: limbo.selected_team,
            selected_class: limbo.selected_class,
            selected_weapon: limbo.selected_weapon.clone(),
        });
    }

    let Ok(ctx) = contexts.ctx_mut() else {
        return;
    };

    let cgame_state = session.as_deref().map(|s| &s.cgame.state);
    let (toggles, force_balance) = session
        .as_deref()
        .map_or((0, false), live_server_toggles_and_balance);
    let team_avail = cgame_state
        .map(|s| TeamJoinAvailability::compute(s, toggles, force_balance))
        .unwrap_or_default();
    let limbo_avail = cgame_state.map(|s| LimboAvailability::compute(s, &limbo));
    let skills: &[u8] = cgame_state
        .and_then(CGameState::local_player)
        .map_or(&[], |p| p.skill_levels.as_slice());
    let current_server_team = cgame_state
        .and_then(CGameState::local_player)
        .map(|p| ui_team(p.team));
    let map_name = cgame_state
        .map(|s| s.match_info.map_name.as_str())
        .filter(|m| !m.trim().is_empty())
        .or_else(|| (!limbo.map_name.trim().is_empty()).then_some(limbo.map_name.as_str()))
        .unwrap_or("MATCH")
        .to_ascii_uppercase();
    let cg_time_ms = frame
        .as_deref()
        .map(|f| f.cg_time_ms)
        .or_else(|| cgame_state.map(|s| s.server_time_ms))
        .unwrap_or(0);
    let now_secs = time.elapsed_secs_f64();

    let icons = &cache.icons;
    let viewport = ctx.content_rect().size();
    let win_w = (viewport.x * 0.72).clamp(520.0, 740.0);
    let mut open_classic_limbo = false;
    let mut emit_confirm = false;

    egui::Window::new("JOIN MATCH")
        .id(egui::Id::new("etgold_join_flow"))
        .title_bar(false)
        .frame(et_ingame_frame())
        .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
        .collapsible(false)
        .resizable(false)
        .min_width(win_w)
        .max_width(win_w)
        .show(ctx, |ui| {
            ui.set_width(win_w - 12.0);
            et_titlebar(ui, "JOIN MATCH", |ui| {
                if et_button(ui, "LIMBO & MAP", egui::vec2(104.0, 18.0)).clicked() {
                    open_classic_limbo = true;
                }
                ui.label(egui::RichText::new("|").color(egui_colors::ET_BORDER));
                ui.label(
                    egui::RichText::new(format!("OPERATION: {map_name}"))
                        .size(11.5)
                        .strong()
                        .color(egui_colors::ACCENT_GOLD),
                );
            });
            ui.add_space(6.0);

            render_step_progress_bar(ui, &mut join_flow);
            ui.add_space(6.0);

            match join_flow.step {
                JoinStep::Team => {
                    if render_step_team(
                        ui,
                        &mut join_flow,
                        &mut limbo,
                        icons,
                        cgame_state,
                        &team_avail,
                        current_server_team,
                    ) {
                        emit_confirm = true;
                    }
                }
                JoinStep::Class => {
                    render_step_class(
                        ui,
                        &mut join_flow,
                        &mut limbo,
                        icons,
                        cgame_state,
                        limbo_avail.as_ref(),
                        &team_avail,
                    );
                }
                JoinStep::Weapon => {
                    render_step_weapon(
                        ui,
                        &mut join_flow,
                        &mut limbo,
                        icons,
                        cgame_state,
                        skills,
                        &team_avail,
                    );
                }
                JoinStep::Deploy => {
                    if render_step_deploy(
                        ui,
                        &mut join_flow,
                        &mut limbo,
                        icons,
                        cgame_state,
                        skills,
                        &team_avail,
                        cg_time_ms,
                        now_secs,
                    ) {
                        emit_confirm = true;
                    }
                }
            }
        });

    if emit_confirm {
        actions.write(LimboActionEvent::ConfirmAndClose);
    }
    if open_classic_limbo {
        join_flow.close();
        overlays.show_join_flow = false;
        overlays.show_limbo = true;
    } else {
        overlays.show_join_flow = join_flow.open;
    }
}

/// Top 4-step breadcrumb strip (`1. TEAM > 2. CLASS > 3. WEAPON > 4. DEPLOY`).
fn render_step_progress_bar(ui: &mut egui::Ui, join_flow: &mut JoinFlowState) {
    let active_num = join_flow.step.number();
    let spacing = ui.spacing().item_spacing.x;
    let chip_w = ((ui.available_width() - 3.0 * spacing) / 4.0).max(90.0);

    ui.horizontal(|ui| {
        for step in JoinStep::ALL {
            let num = step.number();
            let is_active = step == join_flow.step;
            let is_done = num < active_num;
            let fill = if is_active {
                egui_colors::ET_BUTTON_PRIMARY
            } else if is_done {
                egui_colors::ET_HEADER_OLIVE
            } else {
                egui_colors::ET_TAB_BG
            };
            let stroke = if is_active {
                egui::Stroke::new(1.5, egui_colors::ACCENT_GOLD)
            } else if is_done {
                egui::Stroke::new(1.0, egui_colors::ACCENT_COMPATIBLE)
            } else {
                egui::Stroke::new(1.0, egui_colors::ET_BORDER)
            };
            let text_color = if is_active {
                egui_colors::ACCENT_GOLD
            } else if is_done {
                egui_colors::TEXT_PARCHMENT
            } else {
                egui_colors::TEXT_MUTED
            };
            let text = if is_done {
                format!("{num}. {} ✓", step.label())
            } else {
                format!("{num}. {}", step.label())
            };

            let resp = egui::Frame::new()
                .fill(fill)
                .stroke(stroke)
                .corner_radius(egui::CornerRadius::ZERO)
                .inner_margin(egui::Margin::symmetric(6, 4))
                .show(ui, |ui| {
                    ui.set_width((chip_w - 14.0).max(70.0));
                    ui.vertical_centered(|ui| {
                        ui.label(
                            egui::RichText::new(text)
                                .size(11.0)
                                .strong()
                                .color(text_color),
                        );
                    });
                })
                .response
                .interact(if is_done {
                    egui::Sense::click()
                } else {
                    egui::Sense::hover()
                });
            if is_done {
                wire_ui_button_audio(ui, &resp, UiAudioCue::Select);
                if resp.clicked() {
                    join_flow.go_to_step(step);
                }
            }
        }
    });
}

/// Step 1: Choose Allies, Axis, or Spectator. Returns `true` if `ConfirmAndClose` should be sent.
#[allow(clippy::too_many_arguments)]
fn render_step_team(
    ui: &mut egui::Ui,
    join_flow: &mut JoinFlowState,
    limbo: &mut LimboViewModel,
    icons: &LimboIcons,
    cgame_state: Option<&CGameState>,
    avail: &TeamJoinAvailability,
    current_server_team: Option<Team>,
) -> bool {
    let mut emit_confirm = false;

    et_subwindow(ui, "STEP 1 — CHOOSE YOUR TEAM", |ui| {
        ui.label(
            egui::RichText::new(
                "Select a team to choose your class and loadout, or spectate the match.",
            )
            .size(11.5)
            .color(egui_colors::TEXT_PARCHMENT),
        );
        if avail.teams_locked {
            ui.add_space(4.0);
            render_notice_banner(
                ui,
                egui_colors::ACCENT_GOLD,
                "Team lock is active on this server — locked teams may require a referee invite.",
            );
        }
        if let Some(reason) = &join_flow.last_rejection {
            ui.add_space(4.0);
            render_notice_banner(
                ui,
                egui_colors::ACCENT_CRIMSON,
                &format!("Previous deployment rejected: {reason}"),
            );
        }
        ui.add_space(8.0);

        let spacing = ui.spacing().item_spacing.x;
        let card_w = ((ui.available_width() - 2.0 * spacing) / 3.0).max(140.0);

        ui.horizontal_top(|ui| {
            for (team, accent, subtitle) in [
                (
                    Team::Allies,
                    egui_colors::ACCENT_ALLIES,
                    "Join Allied Forces",
                ),
                (Team::Axis, egui_colors::ACCENT_CRIMSON, "Join Axis Forces"),
                (
                    Team::Spectator,
                    egui_colors::ACCENT_GOLD,
                    "Watch the match first",
                ),
            ] {
                let status = avail.status(team);
                let blocked = status.is_some_and(|s| s.blocked);
                let selected = join_flow.chosen_team == Some(team);
                let fill = if blocked {
                    egui_colors::ET_TAB_BG
                } else if selected {
                    selected_team_fill(team)
                } else {
                    egui_colors::ET_BUTTON_BG
                };
                let stroke = if selected {
                    egui::Stroke::new(2.0, accent)
                } else {
                    egui::Stroke::new(1.0, egui_colors::ET_BORDER)
                };

                let resp = egui::Frame::new()
                    .fill(fill)
                    .stroke(stroke)
                    .corner_radius(egui::CornerRadius::ZERO)
                    .inner_margin(egui::Margin::same(10))
                    .show(ui, |ui| {
                        ui.set_width((card_w - 22.0).max(115.0));
                        ui.set_min_height(142.0);
                        ui.vertical_centered(|ui| {
                            if let Some((tex, nat)) = icons.team_flag(team) {
                                let sz = fit_image_size(nat, egui::vec2(68.0, 44.0));
                                ui.add(egui::Image::new(egui::load::SizedTexture::new(tex, sz)));
                            } else {
                                let fallback = match team {
                                    Team::Allies => "[ ALLIES ]",
                                    Team::Axis => "[ AXIS ]",
                                    Team::Spectator => "[ OBSERVER ]",
                                };
                                ui.add_space(10.0);
                                ui.label(
                                    egui::RichText::new(fallback)
                                        .monospace()
                                        .size(13.0)
                                        .strong()
                                        .color(accent),
                                );
                                ui.add_space(10.0);
                            }
                            ui.add_space(6.0);
                            ui.label(
                                egui::RichText::new(team.label().to_ascii_uppercase())
                                    .size(14.5)
                                    .strong()
                                    .color(if blocked {
                                        egui_colors::TEXT_MUTED
                                    } else {
                                        egui_colors::TEXT_PARCHMENT
                                    }),
                            );
                            let count_label = match status {
                                Some(s) => match s.max_players {
                                    Some(cap) => format!("{} / {cap} players", s.count),
                                    None => player_count_label(s.count),
                                },
                                None => spectator_count_label(avail.spectator_count),
                            };
                            ui.label(egui::RichText::new(count_label).size(11.5).color(accent));
                            ui.add_space(4.0);
                            if let Some(reason) = status.and_then(|s| s.reason.as_deref()) {
                                ui.label(
                                    egui::RichText::new(reason)
                                        .size(10.5)
                                        .color(egui_colors::ACCENT_CRIMSON),
                                );
                            } else {
                                ui.label(
                                    egui::RichText::new(subtitle)
                                        .size(10.5)
                                        .color(egui_colors::TEXT_MUTED),
                                );
                            }
                        });
                    })
                    .response
                    .interact(if blocked {
                        egui::Sense::hover()
                    } else {
                        egui::Sense::click()
                    });

                if !blocked && !selected && resp.hovered() {
                    ui.painter().rect_stroke(
                        resp.rect,
                        egui::CornerRadius::ZERO,
                        egui::Stroke::new(1.5, accent),
                        egui::StrokeKind::Inside,
                    );
                }
                wire_ui_button_audio(ui, &resp, UiAudioCue::Select);

                if resp.clicked() {
                    if team == Team::Spectator {
                        emit_confirm = join_flow.choose_spectator(limbo, current_server_team);
                    } else {
                        join_flow.select_team_and_advance(team, limbo, cgame_state, avail);
                    }
                }
            }
        });
    });

    if let Some(team) = join_flow.chosen_team.filter(|&t| !avail.is_blocked(t)) {
        ui.add_space(6.0);
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let next_label = format!("CONTINUE AS {} >", team.label().to_ascii_uppercase());
            if et_primary_button(ui, &next_label, egui::vec2(190.0, 26.0)).clicked() {
                join_flow.advance_step(limbo, cgame_state, avail);
            }
        });
    }

    emit_confirm
}

/// Step 2: Choose one of the five ET classes.
#[allow(clippy::too_many_arguments)]
fn render_step_class(
    ui: &mut egui::Ui,
    join_flow: &mut JoinFlowState,
    limbo: &mut LimboViewModel,
    icons: &LimboIcons,
    cgame_state: Option<&CGameState>,
    limbo_avail: Option<&LimboAvailability>,
    team_avail: &TeamJoinAvailability,
) {
    let chosen_team = join_flow.chosen_team.unwrap_or(limbo.selected_team);
    render_selected_team_strip(ui, chosen_team, None, icons);
    ui.add_space(5.0);

    et_subwindow(ui, "STEP 2 — CHOOSE YOUR CLASS", |ui| {
        for (idx, class) in PlayerClass::ALL.into_iter().enumerate() {
            let selected = limbo.selected_class == class;
            let limit = limbo_avail.map(|a| a.classes[class_index(class)]);
            let disabled = !selected && limit.is_some_and(|l| l.disabled);
            let fill = if selected {
                egui_colors::ET_BUTTON_PRIMARY
            } else {
                egui_colors::ET_BUTTON_BG
            };
            let stroke = if selected {
                egui::Stroke::new(1.5, egui_colors::ACCENT_GOLD)
            } else {
                egui::Stroke::new(1.0, egui_colors::ET_BORDER)
            };

            let resp = egui::Frame::new()
                .fill(fill)
                .stroke(stroke)
                .corner_radius(egui::CornerRadius::ZERO)
                .inner_margin(egui::Margin::symmetric(8, 6))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        if let Some((tex, _)) = icons.class_icon(class) {
                            ui.add(egui::Image::new(egui::load::SizedTexture::new(
                                tex,
                                egui::vec2(28.0, 28.0),
                            )));
                        } else {
                            ui.label(
                                egui::RichText::new(class_fallback_badge(class))
                                    .monospace()
                                    .size(14.0)
                                    .strong()
                                    .color(egui_colors::ACCENT_GOLD),
                            );
                        }
                        ui.add_space(6.0);
                        ui.vertical(|ui| {
                            let badge = limit.as_ref().map(limit_badge).unwrap_or_default();
                            ui.horizontal(|ui| {
                                ui.label(
                                    egui::RichText::new(class.label())
                                        .size(13.0)
                                        .strong()
                                        .color(if disabled {
                                            egui_colors::TEXT_MUTED
                                        } else if selected {
                                            egui_colors::ACCENT_GOLD
                                        } else {
                                            egui_colors::TEXT_PARCHMENT
                                        }),
                                );
                                if !badge.is_empty() {
                                    let badge_text = if disabled {
                                        format!("FULL ({badge})")
                                    } else {
                                        badge
                                    };
                                    ui.label(
                                        egui::RichText::new(badge_text).size(11.0).strong().color(
                                            if disabled {
                                                egui_colors::ACCENT_CRIMSON
                                            } else {
                                                egui_colors::TEXT_MUTED
                                            },
                                        ),
                                    );
                                }
                            });
                            ui.label(
                                egui::RichText::new(class.role_summary())
                                    .size(11.0)
                                    .color(egui_colors::TEXT_MUTED),
                            );
                        });
                    });
                })
                .response
                .interact(if disabled {
                    egui::Sense::hover()
                } else {
                    egui::Sense::click()
                });

            if !selected && !disabled && resp.hovered() {
                ui.painter().rect_stroke(
                    resp.rect,
                    egui::CornerRadius::ZERO,
                    egui::Stroke::new(1.0, egui_colors::ACCENT_GOLD),
                    egui::StrokeKind::Inside,
                );
            }
            wire_ui_button_audio(ui, &resp, UiAudioCue::Select);

            if resp.clicked() {
                join_flow.select_class(class, limbo, cgame_state);
            }
            if resp.double_clicked() && join_flow.select_class(class, limbo, cgame_state) {
                join_flow.advance_step(limbo, cgame_state, team_avail);
            }
            if idx + 1 < PlayerClass::ALL.len() {
                ui.add_space(4.0);
            }
        }
    });

    ui.add_space(6.0);
    ui.horizontal(|ui| {
        if et_button(ui, "< BACK", egui::vec2(110.0, 26.0)).clicked() {
            join_flow.go_back();
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if et_primary_button(ui, "NEXT: WEAPON >", egui::vec2(160.0, 26.0)).clicked() {
                join_flow.advance_step(limbo, cgame_state, team_avail);
            }
        });
    });
}

/// Step 3: Choose primary and supported secondary weapons.
#[allow(clippy::too_many_arguments)]
fn render_step_weapon(
    ui: &mut egui::Ui,
    join_flow: &mut JoinFlowState,
    limbo: &mut LimboViewModel,
    icons: &LimboIcons,
    cgame_state: Option<&CGameState>,
    skills: &[u8],
    team_avail: &TeamJoinAvailability,
) {
    let chosen_team = join_flow.chosen_team.unwrap_or(limbo.selected_team);
    render_selected_team_strip(ui, chosen_team, Some(limbo.selected_class), icons);
    ui.add_space(5.0);

    et_subwindow(ui, "STEP 3 — PRIMARY WEAPON", |ui| {
        let weapons = limbo.primary_weapons();
        ui.horizontal_wrapped(|ui| {
            for &weapon in weapons {
                let selected = limbo.selected_weapon == weapon;
                let limit = cgame_state.and_then(|s| weapon_limit(s, limbo, weapon));
                let disabled = !selected && limit.is_some_and(|l| l.disabled);
                let badge = limit.as_ref().map(limit_badge).unwrap_or_default();
                let fill = if selected {
                    egui_colors::ET_BUTTON_PRIMARY
                } else {
                    egui_colors::ET_BUTTON_BG
                };
                let stroke = if selected {
                    egui::Stroke::new(1.5, egui_colors::ACCENT_GOLD)
                } else {
                    egui::Stroke::new(1.0, egui_colors::ET_BORDER)
                };

                let resp = egui::Frame::new()
                    .fill(fill)
                    .stroke(stroke)
                    .corner_radius(egui::CornerRadius::ZERO)
                    .inner_margin(egui::Margin::symmetric(10, 7))
                    .show(ui, |ui| {
                        ui.set_min_width(150.0);
                        ui.vertical_centered(|ui| {
                            render_weapon_graphic_or_fallback(
                                ui,
                                icons,
                                weapon,
                                egui::vec2(72.0, 28.0),
                            );
                            ui.add_space(4.0);
                            let label = if badge.is_empty() {
                                weapon.to_owned()
                            } else if disabled {
                                format!("{weapon} (FULL {badge})")
                            } else {
                                format!("{weapon} ({badge})")
                            };
                            ui.label(egui::RichText::new(label).size(11.5).strong().color(
                                if disabled {
                                    egui_colors::TEXT_MUTED
                                } else if selected {
                                    egui_colors::ACCENT_GOLD
                                } else {
                                    egui_colors::TEXT_PARCHMENT
                                },
                            ));
                        });
                    })
                    .response
                    .interact(if disabled {
                        egui::Sense::hover()
                    } else {
                        egui::Sense::click()
                    });

                if !selected && !disabled && resp.hovered() {
                    ui.painter().rect_stroke(
                        resp.rect,
                        egui::CornerRadius::ZERO,
                        egui::Stroke::new(1.0, egui_colors::ACCENT_GOLD),
                        egui::StrokeKind::Inside,
                    );
                }
                wire_ui_button_audio(ui, &resp, UiAudioCue::Select);

                if resp.clicked() {
                    join_flow.select_weapon(weapon, limbo, cgame_state);
                }
                if resp.double_clicked() && join_flow.select_weapon(weapon, limbo, cgame_state) {
                    join_flow.advance_step(limbo, cgame_state, team_avail);
                }
            }
        });
    });

    ui.add_space(5.0);
    et_subwindow(ui, "SECONDARY WEAPON", |ui| {
        let team = cg_team(chosen_team);
        let class = cg_class(limbo.selected_class);
        let primary =
            weapon_number_in_game(limbo, &limbo.selected_weapon).unwrap_or(WeaponId::None);
        let current = limbo_secondary(limbo, team, class, primary, skills);

        ui.horizontal_wrapped(|ui| {
            for entry in secondary_weapons_for(team, class) {
                let weapon = entry.0;
                let skill_ok = secondary_unlocked(&entry, skills);
                let same_as_primary = weapon == primary;
                let unlocked = skill_ok && !same_as_primary;
                let selected = weapon == current;
                let name = weapon_def(weapon).name;
                let fill = if selected {
                    egui_colors::ET_BUTTON_PRIMARY
                } else {
                    egui_colors::ET_BUTTON_BG
                };
                let stroke = if selected {
                    egui::Stroke::new(1.5, egui_colors::ACCENT_GOLD)
                } else {
                    egui::Stroke::new(1.0, egui_colors::ET_BORDER)
                };

                let resp = egui::Frame::new()
                    .fill(fill)
                    .stroke(stroke)
                    .corner_radius(egui::CornerRadius::ZERO)
                    .inner_margin(egui::Margin::symmetric(8, 5))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            if let Some((tex, nat)) = icons.weapon_icon(name) {
                                let sz = fit_image_size(nat, egui::vec2(44.0, 18.0));
                                ui.add(egui::Image::new(egui::load::SizedTexture::new(tex, sz)));
                            }
                            ui.vertical(|ui| {
                                ui.label(egui::RichText::new(name).size(11.5).strong().color(
                                    if !unlocked {
                                        egui_colors::TEXT_MUTED
                                    } else if selected {
                                        egui_colors::ACCENT_GOLD
                                    } else {
                                        egui_colors::TEXT_PARCHMENT
                                    },
                                ));
                                if !skill_ok {
                                    ui.label(
                                        egui::RichText::new(format!(
                                            "Requires {} Lv{}",
                                            skill_label(entry.1),
                                            entry.2
                                        ))
                                        .size(9.5)
                                        .color(egui_colors::TEXT_MUTED),
                                    );
                                } else if same_as_primary {
                                    ui.label(
                                        egui::RichText::new("Equipped as primary")
                                            .size(9.5)
                                            .color(egui_colors::TEXT_MUTED),
                                    );
                                }
                            });
                        });
                    })
                    .response
                    .interact(if unlocked {
                        egui::Sense::click()
                    } else {
                        egui::Sense::hover()
                    });

                if unlocked && !selected && resp.hovered() {
                    ui.painter().rect_stroke(
                        resp.rect,
                        egui::CornerRadius::ZERO,
                        egui::Stroke::new(1.0, egui_colors::ACCENT_GOLD),
                        egui::StrokeKind::Inside,
                    );
                }
                wire_ui_button_audio(ui, &resp, UiAudioCue::Select);
                if unlocked && resp.clicked() {
                    join_flow.select_secondary(weapon, limbo);
                }
            }
        });
    });

    ui.add_space(6.0);
    ui.horizontal(|ui| {
        if et_button(ui, "< BACK", egui::vec2(110.0, 26.0)).clicked() {
            join_flow.go_back();
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if et_primary_button(ui, "NEXT: DEPLOY >", egui::vec2(160.0, 26.0)).clicked() {
                join_flow.advance_step(limbo, cgame_state, team_avail);
            }
        });
    });
}

/// Step 4: Summary card + explicit Deploy action, waiting-to-spawn feedback, and rejection
/// recovery. Returns `true` when `LimboActionEvent::ConfirmAndClose` should be emitted.
#[allow(clippy::too_many_arguments)]
fn render_step_deploy(
    ui: &mut egui::Ui,
    join_flow: &mut JoinFlowState,
    limbo: &mut LimboViewModel,
    icons: &LimboIcons,
    cgame_state: Option<&CGameState>,
    skills: &[u8],
    team_avail: &TeamJoinAvailability,
    cg_time_ms: i32,
    now_secs: f64,
) -> bool {
    let mut emit_confirm = false;
    let chosen_team = join_flow.chosen_team.unwrap_or(limbo.selected_team);
    let primary = weapon_number_in_game(limbo, &limbo.selected_weapon).unwrap_or(WeaponId::None);
    let secondary_id = limbo_secondary(
        limbo,
        cg_team(chosen_team),
        cg_class(limbo.selected_class),
        primary,
        skills,
    );
    let secondary_name = weapon_def(secondary_id).name;
    let next_wave_secs = cgame_state.map_or(0, |s| {
        local_reinforce_seconds(s, cg_time_ms, cg_team(chosen_team))
    });
    let blocker = deploy_blocker_reason(limbo, chosen_team, cgame_state, team_avail);

    et_subwindow(ui, "STEP 4 — REVIEW & DEPLOY", |ui| {
        ui.horizontal(|ui| {
            if let Some((tex, nat)) = icons.team_flag(chosen_team) {
                let sz = fit_image_size(nat, egui::vec2(38.0, 26.0));
                ui.add(egui::Image::new(egui::load::SizedTexture::new(tex, sz)));
            }
            ui.vertical(|ui| {
                ui.label(
                    egui::RichText::new("TEAM")
                        .size(9.5)
                        .color(egui_colors::TEXT_MUTED),
                );
                ui.label(
                    egui::RichText::new(chosen_team.label().to_ascii_uppercase())
                        .size(13.5)
                        .strong()
                        .color(team_egui_color(chosen_team)),
                );
            });
            ui.add_space(16.0);
            if let Some((tex, _)) = icons.class_icon(limbo.selected_class) {
                ui.add(egui::Image::new(egui::load::SizedTexture::new(
                    tex,
                    egui::vec2(28.0, 28.0),
                )));
            } else {
                ui.label(
                    egui::RichText::new(class_fallback_badge(limbo.selected_class))
                        .monospace()
                        .size(13.5)
                        .strong()
                        .color(egui_colors::ACCENT_GOLD),
                );
            }
            ui.vertical(|ui| {
                ui.label(
                    egui::RichText::new("CLASS")
                        .size(9.5)
                        .color(egui_colors::TEXT_MUTED),
                );
                ui.label(
                    egui::RichText::new(limbo.selected_class.label())
                        .size(13.5)
                        .strong()
                        .color(egui_colors::TEXT_PARCHMENT),
                );
            });
        });

        ui.add_space(6.0);
        ui.separator();
        ui.add_space(6.0);

        ui.horizontal_wrapped(|ui| {
            ui.vertical(|ui| {
                ui.label(
                    egui::RichText::new("PRIMARY WEAPON")
                        .size(9.5)
                        .color(egui_colors::TEXT_MUTED),
                );
                ui.horizontal(|ui| {
                    render_weapon_graphic_or_fallback(
                        ui,
                        icons,
                        &limbo.selected_weapon,
                        egui::vec2(56.0, 22.0),
                    );
                    ui.label(
                        egui::RichText::new(&limbo.selected_weapon)
                            .size(12.5)
                            .strong()
                            .color(egui_colors::ACCENT_GOLD),
                    );
                });
            });
            ui.add_space(20.0);
            ui.vertical(|ui| {
                ui.label(
                    egui::RichText::new("SECONDARY WEAPON")
                        .size(9.5)
                        .color(egui_colors::TEXT_MUTED),
                );
                ui.horizontal(|ui| {
                    if let Some((tex, nat)) = icons.weapon_icon(secondary_name) {
                        let sz = fit_image_size(nat, egui::vec2(44.0, 18.0));
                        ui.add(egui::Image::new(egui::load::SizedTexture::new(tex, sz)));
                    }
                    ui.label(
                        egui::RichText::new(secondary_name)
                            .size(12.0)
                            .color(egui_colors::TEXT_PARCHMENT),
                    );
                });
            });
        });

        ui.add_space(6.0);
        let wave_hint = if next_wave_secs > 0 {
            format!("Next reinforcement wave in {next_wave_secs}s")
        } else {
            "Ready to deploy on the next available spawn".to_owned()
        };
        ui.label(
            egui::RichText::new(wave_hint)
                .size(11.0)
                .color(egui_colors::TEXT_MUTED),
        );
    });

    if let Some(reason) = &blocker {
        ui.add_space(6.0);
        render_notice_banner(ui, egui_colors::ACCENT_CRIMSON, reason);
    }

    match &join_flow.deploy_status {
        DeployStatus::Ready => {}
        DeployStatus::Submitting {
            requested_team,
            requested_class,
            ..
        } => {
            ui.add_space(6.0);
            render_notice_banner(
                ui,
                egui_colors::ACCENT_GOLD,
                &format!(
                    "Deploying as {} {} — waiting for server confirmation...",
                    requested_team.label(),
                    requested_class.label()
                ),
            );
        }
        DeployStatus::WaitingToSpawn {
            team,
            class,
            reinforce_secs,
        } => {
            ui.add_space(6.0);
            let msg = if *reinforce_secs > 0 {
                format!(
                    "Queued for {} {} — waiting to spawn in {}s.",
                    team.label(),
                    class.label(),
                    reinforce_secs
                )
            } else {
                format!(
                    "Queued for {} {} — waiting for the next spawn wave.",
                    team.label(),
                    class.label()
                )
            };
            render_notice_banner(ui, egui_colors::ACCENT_COMPATIBLE, &msg);
        }
        DeployStatus::Rejected { reason } => {
            ui.add_space(6.0);
            render_notice_banner(
                ui,
                egui_colors::ACCENT_CRIMSON,
                &format!("Deployment rejected: {reason}"),
            );
        }
    }

    ui.add_space(8.0);
    let is_submitting = matches!(join_flow.deploy_status, DeployStatus::Submitting { .. });
    let is_waiting = matches!(join_flow.deploy_status, DeployStatus::WaitingToSpawn { .. });
    let is_rejected = matches!(join_flow.deploy_status, DeployStatus::Rejected { .. });

    ui.horizontal(|ui| {
        if et_button(ui, "< BACK", egui::vec2(104.0, 28.0)).clicked() {
            join_flow.go_back();
        }
        if is_rejected && et_button(ui, "CHANGE TEAM", egui::vec2(126.0, 28.0)).clicked() {
            join_flow.go_to_step(JoinStep::Team);
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if is_waiting {
                if et_primary_button(ui, "CLOSE & WATCH", egui::vec2(150.0, 28.0)).clicked() {
                    join_flow.close();
                }
            } else {
                let can_deploy = !is_submitting && blocker.is_none();
                let deploy_label = if is_submitting {
                    "DEPLOYING..."
                } else {
                    "DEPLOY"
                };
                ui.add_enabled_ui(can_deploy, |ui| {
                    if et_primary_button(ui, deploy_label, egui::vec2(150.0, 28.0)).clicked()
                        && join_flow.begin_deploy(limbo, cgame_state, team_avail, now_secs)
                    {
                        emit_confirm = true;
                    }
                });
            }
        });
    });

    emit_confirm
}

fn render_selected_team_strip(
    ui: &mut egui::Ui,
    team: Team,
    class: Option<PlayerClass>,
    icons: &LimboIcons,
) {
    egui::Frame::new()
        .fill(egui_colors::ET_TAB_BG)
        .stroke(egui::Stroke::new(1.0, egui_colors::ET_BORDER))
        .corner_radius(egui::CornerRadius::ZERO)
        .inner_margin(egui::Margin::symmetric(8, 4))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.label(
                    egui::RichText::new("SELECTED:")
                        .size(10.5)
                        .color(egui_colors::TEXT_MUTED),
                );
                if let Some((tex, nat)) = icons.team_flag(team) {
                    let sz = fit_image_size(nat, egui::vec2(24.0, 16.0));
                    ui.add(egui::Image::new(egui::load::SizedTexture::new(tex, sz)));
                }
                ui.label(
                    egui::RichText::new(team.label().to_ascii_uppercase())
                        .size(11.5)
                        .strong()
                        .color(team_egui_color(team)),
                );
                if let Some(c) = class {
                    ui.label(egui::RichText::new("•").color(egui_colors::ET_BORDER));
                    if let Some((tex, _)) = icons.class_icon(c) {
                        ui.add(egui::Image::new(egui::load::SizedTexture::new(
                            tex,
                            egui::vec2(18.0, 18.0),
                        )));
                    } else {
                        ui.label(
                            egui::RichText::new(class_fallback_badge(c))
                                .monospace()
                                .size(11.0)
                                .strong()
                                .color(egui_colors::ACCENT_GOLD),
                        );
                    }
                    ui.label(
                        egui::RichText::new(c.label())
                            .size(11.5)
                            .strong()
                            .color(egui_colors::TEXT_PARCHMENT),
                    );
                }
            });
        });
}

fn render_weapon_graphic_or_fallback(
    ui: &mut egui::Ui,
    icons: &LimboIcons,
    weapon_name: &str,
    max_size: egui::Vec2,
) {
    if let Some((tex, nat)) = icons.weapon_icon(weapon_name) {
        let sz = fit_image_size(nat, max_size);
        ui.add(egui::Image::new(egui::load::SizedTexture::new(tex, sz)));
    } else {
        egui::Frame::new()
            .fill(egui_colors::BG_DARK)
            .stroke(egui::Stroke::new(1.0, egui_colors::ET_BORDER))
            .corner_radius(egui::CornerRadius::ZERO)
            .inner_margin(egui::Margin::symmetric(6, 3))
            .show(ui, |ui| {
                ui.label(
                    egui::RichText::new(weapon_fallback_tag(weapon_name))
                        .monospace()
                        .size(10.5)
                        .strong()
                        .color(egui_colors::ACCENT_GOLD),
                );
            });
    }
}

fn render_notice_banner(ui: &mut egui::Ui, accent: egui::Color32, message: &str) {
    egui::Frame::new()
        .fill(egui_colors::BG_ELEVATED)
        .stroke(egui::Stroke::new(1.0, accent))
        .corner_radius(egui::CornerRadius::ZERO)
        .inner_margin(egui::Margin::symmetric(8, 6))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(
                egui::RichText::new(message)
                    .size(11.5)
                    .strong()
                    .color(accent),
            );
        });
}

#[must_use]
fn weapon_fallback_tag(weapon_name: &str) -> String {
    let initials: String = weapon_name
        .split_whitespace()
        .filter_map(|word| word.chars().next())
        .take(4)
        .collect();
    if initials.is_empty() {
        "WPN".to_owned()
    } else {
        initials.to_ascii_uppercase()
    }
}

#[must_use]
fn player_count_label(count: usize) -> String {
    if count == 1 {
        "1 player".to_owned()
    } else {
        format!("{count} players")
    }
}

#[must_use]
fn spectator_count_label(count: usize) -> String {
    if count == 1 {
        "1 spectator".to_owned()
    } else {
        format!("{count} spectators")
    }
}

#[must_use]
const fn skill_label(skill: SkillCategory) -> &'static str {
    match skill {
        SkillCategory::BattleSense => "Battle Sense",
        SkillCategory::ExplosivesAndConstruction => "Engineering",
        SkillCategory::FirstAid => "First Aid",
        SkillCategory::Signals => "Signals",
        SkillCategory::LightWeapons => "Light Weapons",
        SkillCategory::HeavyWeapons => "Heavy Weapons",
        SkillCategory::MilitaryIntelligence => "Covert Ops",
    }
}

#[cfg(test)]
mod tests {
    use std::net::{IpAddr, Ipv4Addr};

    use etgold_cgame::{PlayerInfo, TeamRestrictions};

    use super::*;

    fn conn(challenge: i32) -> LiveConnectionId {
        LiveConnectionId {
            server_addr: Some(SocketAddr::new(
                IpAddr::V4(Ipv4Addr::new(192, 0, 2, 10)),
                27960,
            )),
            local_addr: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 40000),
            challenge,
        }
    }

    fn base_snap(connection: Option<LiveConnectionId>) -> JoinFlowSnapshot {
        JoinFlowSnapshot {
            screen: UiScreen::InGame,
            connection,
            demo_active: false,
            match_ready: true,
            intermission: false,
            local_team: Some(Team::Spectator),
            local_class: Some(PlayerClass::Soldier),
            shoutcaster: false,
            local_alive: false,
            local_reinforce_secs: 0,
            limbo_open: false,
            now_secs: 10.0,
        }
    }

    fn state_with(players: &[(i32, &str)], local: i32, restrictions: &str) -> CGameState {
        let mut state = CGameState::default();
        for &(num, info) in players {
            let p = PlayerInfo::parse_configstring(num, info).expect("valid player configstring");
            state.players.insert(num, p);
        }
        state.local_client_num = local;
        state.team_restrictions = TeamRestrictions::parse(restrictions);
        state
    }

    #[test]
    fn fresh_live_connection_auto_opens_once_and_skips_respawns_and_map_transitions() {
        let mut flow = JoinFlowState::default();
        let mut limbo = LimboViewModel::default();
        let c1 = conn(1001);

        // Menus / loading screen: stays closed.
        let mut loading = base_snap(Some(c1));
        loading.screen = UiScreen::Connecting;
        loading.match_ready = false;
        flow.sync_lifecycle(&loading, &mut limbo, None);
        assert!(!flow.open);
        assert_eq!(flow.handled_connection, None);

        // Fresh live match ready while spectating: opens at Step 1 (Team).
        let ready = base_snap(Some(c1));
        flow.sync_lifecycle(&ready, &mut limbo, None);
        assert!(flow.open);
        assert_eq!(flow.step, JoinStep::Team);
        assert_eq!(flow.handled_connection, Some(c1));

        // Player chooses Spectator: closes immediately and does NOT re-open on next frame.
        assert!(!flow.choose_spectator(&mut limbo, Some(Team::Spectator)));
        assert!(!flow.open);
        flow.sync_lifecycle(&ready, &mut limbo, None);
        assert!(!flow.open);

        // Normal respawn cycle while playing: stays closed.
        let mut dead = ready;
        dead.local_team = Some(Team::Allies);
        dead.local_alive = false;
        flow.sync_lifecycle(&dead, &mut limbo, None);
        assert!(!flow.open);
        let mut alive = dead;
        alive.local_alive = true;
        flow.sync_lifecycle(&alive, &mut limbo, None);
        assert!(!flow.open);

        // Map transition within the same connection (`InGame -> Connecting -> InGame`).
        let mut map_load = base_snap(Some(c1));
        map_load.screen = UiScreen::Connecting;
        map_load.match_ready = false;
        flow.sync_lifecycle(&map_load, &mut limbo, None);
        assert!(!flow.open);
        assert_eq!(flow.handled_connection, Some(c1));

        flow.sync_lifecycle(&ready, &mut limbo, None);
        assert!(
            !flow.open,
            "same connection map transition must not re-open"
        );

        // Disconnect resets connection tracking; a fresh connection auto-opens again.
        let disconnected = base_snap(None);
        flow.sync_lifecycle(&disconnected, &mut limbo, None);
        assert_eq!(flow.handled_connection, None);

        let c2 = conn(2002);
        flow.sync_lifecycle(&base_snap(Some(c2)), &mut limbo, None);
        assert!(flow.open);
        assert_eq!(flow.step, JoinStep::Team);
        assert_eq!(flow.handled_connection, Some(c2));
    }

    #[test]
    fn never_auto_opens_in_demos_intermission_shoutcaster_or_assigned_team() {
        let mut limbo = LimboViewModel::default();

        // Demo playback.
        let mut flow = JoinFlowState::default();
        let mut demo = base_snap(Some(conn(1)));
        demo.demo_active = true;
        flow.sync_lifecycle(&demo, &mut limbo, None);
        assert!(!flow.open);

        // Intermission.
        let mut flow = JoinFlowState::default();
        let mut inter = base_snap(Some(conn(2)));
        inter.intermission = true;
        flow.sync_lifecycle(&inter, &mut limbo, None);
        assert!(!flow.open);

        // Shoutcaster.
        let mut flow = JoinFlowState::default();
        let mut caster = base_snap(Some(conn(3)));
        caster.shoutcaster = true;
        flow.sync_lifecycle(&caster, &mut limbo, None);
        assert!(!flow.open);

        // Already on a playable team on first ready snapshot.
        let mut flow = JoinFlowState::default();
        let mut playing = base_snap(Some(conn(4)));
        playing.local_team = Some(Team::Axis);
        flow.sync_lifecycle(&playing, &mut limbo, None);
        assert!(!flow.open);
        assert_eq!(flow.handled_connection, Some(conn(4)));
    }

    #[test]
    fn guided_four_step_flow_and_back_navigation_preserve_valid_choices() {
        let mut flow = JoinFlowState::default();
        let mut limbo = LimboViewModel::default();
        let state = state_with(&[(0, "\\n\\me\\t\\3\\c\\0\\w\\0")], 0, "");
        let avail = TeamJoinAvailability::compute(&state, 0, false);

        flow.open = true;
        assert_eq!(flow.step, JoinStep::Team);

        // Step 1 -> Step 2 (Allies).
        assert!(flow.select_team_and_advance(Team::Allies, &mut limbo, Some(&state), &avail));
        assert_eq!(flow.step, JoinStep::Class);
        assert_eq!(flow.chosen_team, Some(Team::Allies));
        assert_eq!(limbo.selected_team, Team::Allies);

        // Step 2 -> Step 3 (Engineer).
        assert!(flow.select_class(PlayerClass::Engineer, &mut limbo, Some(&state)));
        assert!(flow.advance_step(&mut limbo, Some(&state), &avail));
        assert_eq!(flow.step, JoinStep::Weapon);
        assert_eq!(limbo.selected_class, PlayerClass::Engineer);

        // Step 3 -> Step 4 (M1 Garand Rifle Grenade).
        assert!(flow.select_weapon("M1 Garand Rifle Grenade", &mut limbo, Some(&state)));
        assert!(flow.advance_step(&mut limbo, Some(&state), &avail));
        assert_eq!(flow.step, JoinStep::Deploy);
        assert_eq!(limbo.selected_weapon, "M1 Garand Rifle Grenade");

        // Back navigation across all steps preserves team, class, and weapon.
        flow.go_back();
        assert_eq!(flow.step, JoinStep::Weapon);
        assert_eq!(limbo.selected_weapon, "M1 Garand Rifle Grenade");

        flow.go_back();
        assert_eq!(flow.step, JoinStep::Class);
        assert_eq!(limbo.selected_class, PlayerClass::Engineer);

        flow.go_back();
        assert_eq!(flow.step, JoinStep::Team);
        assert_eq!(flow.chosen_team, Some(Team::Allies));
        assert_eq!(limbo.selected_class, PlayerClass::Engineer);
        assert_eq!(limbo.selected_weapon, "M1 Garand Rifle Grenade");
    }

    #[test]
    fn changing_team_or_class_refreshes_loadout_for_etmain_and_legacy() {
        let mut flow = JoinFlowState::default();
        let mut limbo = LimboViewModel {
            server_game: ServerGame::Legacy,
            ..LimboViewModel::default()
        };
        let state = state_with(&[(0, "\\n\\me\\t\\3\\c\\0\\w\\0")], 0, "");
        let avail = TeamJoinAvailability::compute(&state, 0, false);

        flow.open = true;
        // Allies Soldier -> Bazooka + manual secondary Colt.
        assert!(flow.select_team_and_advance(Team::Allies, &mut limbo, Some(&state), &avail));
        assert!(flow.select_class(PlayerClass::Soldier, &mut limbo, Some(&state)));
        assert!(flow.select_weapon("Bazooka", &mut limbo, Some(&state)));
        flow.select_secondary(WeaponId::Colt, &mut limbo);
        assert!(limbo.secondary_manually_set);

        // Switch team to Axis: Bazooka is Allies-only, so weapon refreshes to Axis Soldier default
        // (MP40) and manual Allies pistol selection resets.
        flow.go_to_step(JoinStep::Team);
        assert!(flow.select_team_and_advance(Team::Axis, &mut limbo, Some(&state), &avail));
        assert_eq!(limbo.selected_weapon, "MP40");
        assert!(!limbo.secondary_manually_set);
        assert_eq!(limbo.selected_secondary, WeaponId::None);

        // Switch class to Covert Ops on ET:Legacy Axis: weapon refreshes to MP 34.
        assert!(flow.select_class(PlayerClass::CovertOps, &mut limbo, Some(&state)));
        assert_eq!(limbo.selected_weapon, "MP 34");
    }

    #[test]
    fn server_team_class_and_weapon_restrictions_block_and_explain_choices() {
        // 2 Axis players vs 1 Allies player, max 2 players/team, 1 Soldier max, 1 Panzerfaust max.
        let state = state_with(
            &[
                (0, "\\n\\me\\t\\3\\c\\0\\w\\0"),
                (1, "\\n\\ax1\\t\\1\\c\\0\\w\\5"),
                (2, "\\n\\ax2\\t\\1\\c\\1\\w\\3"),
                (3, "\\n\\al1\\t\\2\\c\\0\\w\\5"),
            ],
            0,
            "\\m\\2\\c0\\1\\w3\\1",
        );

        // Axis is full (2/2) while Allies has room (1/2).
        let avail = TeamJoinAvailability::compute(&state, 0, false);
        assert_eq!(avail.axis.count, 2);
        assert_eq!(avail.allies.count, 1);
        assert_eq!(avail.spectator_count, 1);
        assert!(avail.axis.blocked);
        assert!(
            avail
                .axis
                .reason
                .as_deref()
                .is_some_and(|r| r.contains("full"))
        );
        assert!(!avail.allies.blocked);

        let mut flow = JoinFlowState {
            open: true,
            ..JoinFlowState::default()
        };
        let mut limbo = LimboViewModel::default();
        assert!(!flow.select_team_and_advance(Team::Axis, &mut limbo, Some(&state), &avail));
        assert_eq!(flow.step, JoinStep::Team);

        // Selecting Allies succeeds and auto-skips disabled Soldier class (1/1 taken by al1).
        assert!(flow.select_team_and_advance(Team::Allies, &mut limbo, Some(&state), &avail));
        assert_ne!(limbo.selected_class, PlayerClass::Soldier);

        // Balanced teams (`CV_SVS_BALANCEDTEAMS`) blocks the larger team even without `m`.
        let uncap = state_with(
            &[
                (0, "\\n\\me\\t\\3\\c\\0\\w\\0"),
                (1, "\\n\\ax1\\t\\1\\c\\0\\w\\3"),
                (2, "\\n\\ax2\\t\\1\\c\\1\\w\\3"),
                (3, "\\n\\al1\\t\\2\\c\\1\\w\\8"),
            ],
            0,
            "",
        );
        let balanced = TeamJoinAvailability::compute(&uncap, CV_SVS_BALANCEDTEAMS, false);
        assert!(balanced.axis.blocked);
        assert!(
            balanced
                .axis
                .reason
                .as_deref()
                .is_some_and(|r| r.contains("balance"))
        );
        assert!(!balanced.allies.blocked);

        // Locked teams flag is surfaced as an advisory notice.
        let locked = TeamJoinAvailability::compute(&uncap, CV_SVS_LOCKTEAMS, false);
        assert!(locked.teams_locked);
    }

    #[test]
    fn deploy_waiting_for_spawn_wave_and_auto_close_on_spawn() {
        let c1 = conn(55);
        let mut flow = JoinFlowState {
            open: true,
            step: JoinStep::Deploy,
            chosen_team: Some(Team::Allies),
            handled_connection: Some(c1),
            ..JoinFlowState::default()
        };
        let mut limbo = LimboViewModel {
            selected_team: Team::Allies,
            selected_class: PlayerClass::Medic,
            selected_weapon: "Thompson".to_owned(),
            ..LimboViewModel::default()
        };
        let avail = TeamJoinAvailability::default();

        assert!(flow.begin_deploy(&mut limbo, None, &avail, 10.0));
        assert!(matches!(
            flow.deploy_status,
            DeployStatus::Submitting {
                requested_team: Team::Allies,
                requested_class: PlayerClass::Medic,
                ..
            }
        ));

        // Server puts player on Allies in limbo wave (12s countdown).
        let mut queued = base_snap(Some(c1));
        queued.local_team = Some(Team::Allies);
        queued.local_class = Some(PlayerClass::Medic);
        queued.local_alive = false;
        queued.local_reinforce_secs = 12;
        queued.now_secs = 10.4;
        flow.sync_lifecycle(&queued, &mut limbo, None);
        assert!(flow.open);
        assert_eq!(
            flow.deploy_status,
            DeployStatus::WaitingToSpawn {
                team: Team::Allies,
                class: PlayerClass::Medic,
                reinforce_secs: 12,
            }
        );

        // Wave spawns and player becomes alive: join flow auto-closes.
        let mut spawned = queued;
        spawned.local_alive = true;
        spawned.now_secs = 22.4;
        flow.sync_lifecycle(&spawned, &mut limbo, None);
        assert!(!flow.open);
    }

    #[test]
    fn server_rejection_surfaces_reason_and_allows_revising() {
        let c1 = conn(77);
        let mut flow = JoinFlowState {
            open: true,
            step: JoinStep::Deploy,
            chosen_team: Some(Team::Axis),
            handled_connection: Some(c1),
            ..JoinFlowState::default()
        };
        let mut limbo = LimboViewModel {
            selected_team: Team::Axis,
            selected_class: PlayerClass::Soldier,
            selected_weapon: "MP40".to_owned(),
            ..LimboViewModel::default()
        };
        let avail = TeamJoinAvailability::default();

        assert!(flow.begin_deploy(&mut limbo, None, &avail, 20.0));

        // Server rejects with a color-coded centerprint.
        flow.on_server_command("cp \"^1Axis has too many players.\n\"");
        assert_eq!(
            flow.deploy_status,
            DeployStatus::Rejected {
                reason: "Axis has too many players.".to_owned(),
            }
        );
        assert!(flow.open);

        // Player revises back to Step 1 and picks Allies.
        flow.go_to_step(JoinStep::Team);
        assert_eq!(flow.step, JoinStep::Team);
        assert!(flow.select_team_and_advance(Team::Allies, &mut limbo, None, &avail));
        assert_eq!(flow.deploy_status, DeployStatus::Ready);
        assert_eq!(flow.last_rejection, None);

        // Silent rejection / timeout recovery also unlocks Deploy cleanly.
        flow.step = JoinStep::Deploy;
        assert!(flow.begin_deploy(&mut limbo, None, &avail, 30.0));
        let mut timed_out = base_snap(Some(c1));
        timed_out.now_secs = 30.0 + DEPLOY_SUBMIT_TIMEOUT_SECS + 0.1;
        flow.sync_lifecycle(&timed_out, &mut limbo, None);
        assert!(matches!(flow.deploy_status, DeployStatus::Rejected { .. }));
    }

    #[test]
    fn spectator_reopen_and_classic_limbo_coexistence() {
        let c1 = conn(99);
        let mut flow = JoinFlowState::default();
        let mut limbo = LimboViewModel::default();

        // Initial auto-open, then Spectator dismisses immediately.
        flow.sync_lifecycle(&base_snap(Some(c1)), &mut limbo, None);
        assert!(flow.open);
        assert!(!flow.choose_spectator(&mut limbo, Some(Team::Spectator)));
        assert!(!flow.open);

        // Spectator Deploy button reopens Step 1.
        flow.reopen_for_deploy();
        assert!(flow.open);
        assert_eq!(flow.step, JoinStep::Team);

        // Opening classic Limbo Menu (`L`) immediately yields without fighting.
        let mut limbo_open = base_snap(Some(c1));
        limbo_open.limbo_open = true;
        flow.sync_lifecycle(&limbo_open, &mut limbo, None);
        assert!(!flow.open);

        // Choosing Spectator while on a playable team signals `team s 0 0 0` commit.
        flow.reopen_for_deploy();
        assert!(flow.choose_spectator(&mut limbo, Some(Team::Allies)));
        assert_eq!(limbo.selected_team, Team::Spectator);
        assert!(!flow.open);
    }

    #[test]
    fn rejection_classifier_ignores_normal_messages_and_catches_server_denials() {
        assert_eq!(
            classify_deploy_rejection("[lon]^1Axis team is locked![lof]\n"),
            Some("Axis team is locked!".to_owned())
        );
        assert_eq!(
            classify_deploy_rejection("^3Too many Panzerfausts on this team."),
            Some("Too many Panzerfausts on this team.".to_owned())
        );
        assert_eq!(classify_deploy_rejection("Player joined the Allies."), None);
        assert_eq!(
            classify_deploy_rejection("You will spawn as an Allies Medic with a Thompson."),
            None
        );
        assert_eq!(classify_deploy_rejection("Objective destroyed!"), None);
    }
}
