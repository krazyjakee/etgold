//! Spectator and limbo follow-cam (`native-host.md` C.5 #79 / E #35 #36, `native-client.md`
//! S2 S3 S5 I11, #188):
//!
//! * g_cmds.c:`Cmd_Follow_f` (`follow <slot|name|axis|allies>`), `Cmd_FollowCycle_f`
//!   (`follownext` / `followprev`, attack while following) and `StopFollowing`.
//! * g_active.c:`SpectatorThink`: a free spectator's attack follows the player under the
//!   crosshair (`G_SpectatorAttackFollow`) or the next one; activate / jump drops back to free
//!   flight; a following spectator runs no pmove.
//! * g_client.c:`limbo`: a player entering limbo follows the same teammate as last time
//!   (`G_FollowSame`) or the next living teammate.
//! * g_active.c:`SpectatorClientEndFrame`: the follower's snapshot carries the followed
//!   client's playerstate with `PMF_FOLLOW` (limbo players keep `PMF_LIMBO`, their class,
//!   respawn counters and `pm_time`; everyone keeps their score and `EF_READY` / `EF_VOTED`).
//!   The host serves it through [`crate::game_abi::GameHost::client_view_state`], so game logic
//!   keeps the follower's own state.
//! * g_active.c:`WolfFindMedic`: a wounded player's view locks onto the nearest teammate medic
//!   in sight (`VIEWLOCK_MEDIC`).

use etgold_net::{PlayerState, buttons};
use etgold_physics::bg_classes::PC_MEDIC;
use etgold_physics::{
    CONTENTS_SOLID, CollisionWorld, PmFlags, PmType, STAND_MAXS, STAND_MINS, STAT_PLAYER_CLASS,
    angle_vectors,
};
use glam::Vec3;

use super::NativeVehicleGameHost;
use super::round::team_display_name;
use crate::game_abi::{GameEngineBridge, sanitized_player_name};
use crate::interest::EntityTeam;
use crate::vehicles::player::{NativePlayer, compute_delta_angles};
use crate::vehicles::ray_aabb_distance;

/// `VIEWLOCK_NONE`.
const VIEWLOCK_NONE: i32 = 0;
/// `VIEWLOCK_MEDIC`: look at the nearest medic.
const VIEWLOCK_MEDIC: i32 = 7;
/// `WolfFindMedic` search range.
const MEDIC_LOCK_RANGE: f32 = 1_024.0;
/// Release range for an already-locked medic so hovering near [`MEDIC_LOCK_RANGE`] never toggles
/// `VIEWLOCK_MEDIC` on and off.
const MEDIC_LOCK_RELEASE_RANGE: f32 = MEDIC_LOCK_RANGE + 96.0;
/// Another medic must be at least this much closer than the locked medic before switching targets,
/// preventing 180° ping-pong between two similarly distant medics.
const MEDIC_SWITCH_HYSTERESIS: f32 = 96.0;
/// Grace window (ms) to hold an existing medic lock across brief LOS occlusions (terrain crests,
/// trees, fences, crouching) before releasing back to `STAT_DEAD_YAW`.
const MEDIC_LOS_GRACE_MS: i32 = 600;
/// `EF_READY`.
const EF_READY: i32 = 0x0000_0008;
/// `EF_VOTED`.
const EF_VOTED: i32 = 0x0000_4000;
/// `PERS_SCORE`.
const PERS_SCORE: usize = 0;
/// `PERS_RESPAWNS_LEFT`.
const PERS_RESPAWNS_LEFT: usize = 7;
/// `PERS_RESPAWNS_PENALTY`.
const PERS_RESPAWNS_PENALTY: usize = 8;
/// `MAX_TRACE`.
const MAX_TRACE: f32 = 8_192.0;
/// `G_SpectatorAttackFollow` starts the trace this far ahead of the spectator.
const ATTACK_FOLLOW_START: f32 = 75.0;
/// `G_SpectatorAttackFollow` `enlargeMins` / `enlargeMaxs`.
const ATTACK_FOLLOW_ENLARGE_MINS: Vec3 = Vec3::new(-4.0, -4.0, -3.0);
const ATTACK_FOLLOW_ENLARGE_MAXS: Vec3 = Vec3::new(4.0, 4.0, 0.0);

/// `sess.spectatorState` / `spectatorClient` / `userSpectatorClient` / `spec_team`.
#[derive(Debug, Clone, Copy, Default)]
pub(in crate::vehicles) struct FollowState {
    /// The followed client (`SPECTATOR_FOLLOW`); `None` = free (`SPECTATOR_FREE`).
    pub target: Option<i32>,
    /// `spectatorClient`: where the next cycle starts.
    pub cursor: i32,
    /// `userSpectatorClient`: the last client picked by the player (not the server).
    pub user_target: Option<i32>,
    /// `spec_team`: `follow axis|allies` locks the cycle onto one team.
    pub spec_team: Option<EntityTeam>,
    /// `limbo()` already chose a follow target for this death.
    pub limbo_started: bool,
    /// `client->oldbuttons`.
    pub old_buttons: u8,
    /// Currently locked medic (`VIEWLOCK_MEDIC`) for hysteresis while downed.
    pub medic_lock_target: Option<i32>,
    /// Server time (`level_time`) when [`Self::medic_lock_target`] last had clear LOS.
    pub medic_lock_seen_ms: i32,
}

fn in_limbo(p: &NativePlayer) -> bool {
    !p.spectator && p.pm_ps.pm_flags.contains(PmFlags::LIMBO)
}

/// The `Cmd_FollowCycle_f` / `Cmd_Follow_f` filters and `G_desiredFollow`: never a spectator or
/// a limbo player; limbo players only follow their own team; `spec_team` locks the team.
fn can_follow(
    follower: &NativePlayer,
    target: &NativePlayer,
    spec_team: Option<EntityTeam>,
) -> bool {
    if target.spectator || target.pm_ps.pm_flags.contains(PmFlags::LIMBO) {
        return false;
    }
    if in_limbo(follower) && target.team != follower.team {
        return false;
    }
    spec_team.is_none_or(|t| t == target.team)
}

/// `Cmd_FollowCycle_f`'s walk: step `dir` from `cursor` through the ascending client slots,
/// wrapping round, and return the first that `eligible` accepts. The cursor itself is never
/// picked again (`while (clientnum != spectatorClient)`).
fn next_follow_target(
    clients: &[i32],
    cursor: i32,
    dir: i32,
    eligible: impl Fn(i32) -> bool,
) -> Option<i32> {
    let n = clients.len();
    if n == 0 {
        return None;
    }
    let start = if dir > 0 {
        clients.iter().position(|&c| c > cursor).unwrap_or(0)
    } else {
        clients.iter().rposition(|&c| c < cursor).unwrap_or(n - 1)
    };
    (0..n)
        .map(|k| {
            if dir > 0 {
                clients[(start + k) % n]
            } else {
                clients[(start + n - k) % n]
            }
        })
        .find(|&c| c != cursor && eligible(c))
}

/// `Q_CleanStr`: drop `^x` colour codes.
fn clean_name(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars();
    while let Some(c) = chars.next() {
        if c == '^' {
            let _ = chars.next();
        } else {
            out.push(c);
        }
    }
    out
}

impl NativeVehicleGameHost {
    /// g_cmds.c:Cmd_FollowCycle_f; `true` when a (new) client is being followed.
    pub(super) fn follow_cycle(
        &mut self,
        client: i32,
        dir: i32,
        skip_bots: bool,
        server_forced: bool,
    ) -> bool {
        let Some(follower) = self.players.get(&client) else {
            return false;
        };
        let state = self.round.follow.get(&client).copied().unwrap_or_default();
        let mut clients: Vec<i32> = self.players.keys().copied().collect();
        clients.sort_unstable();
        let pick = next_follow_target(&clients, state.cursor, dir, |c| {
            c != client
                && !(skip_bots && self.votes.is_bot_client(c))
                && self
                    .players
                    .get(&c)
                    .is_some_and(|t| can_follow(follower, t, state.spec_team))
        });
        let Some(target) = pick else {
            return false;
        };
        let f = self.round.follow.entry(client).or_default();
        f.target = Some(target);
        f.cursor = target;
        if !server_forced {
            f.user_target = Some(target);
        }
        true
    }

    /// `follownext` / `followprev`. ET first makes a playing team member a spectator; the
    /// Native host only lets spectators and limbo players cycle.
    pub(super) fn cmd_follow_cycle(&mut self, client: i32, dir: i32) {
        if self
            .players
            .get(&client)
            .is_some_and(|p| p.spectator || in_limbo(p))
        {
            self.follow_cycle(client, dir, false, false);
        }
    }

    /// g_cmds.c:StopFollowing: a spectator drops to free flight where the followed client was,
    /// looking the same way; a limbo player goes back to the own body.
    pub(super) fn stop_following(&mut self, client: i32) {
        let Some(target) = self
            .round
            .follow
            .get_mut(&client)
            .and_then(|f| f.target.take())
        else {
            return;
        };
        let pose = self
            .players
            .get(&target)
            .map(|t| (t.wire_ps.origin, t.wire_ps.viewangles));
        if let Some(p) = self.players.get_mut(&client)
            && p.spectator
            && let Some((origin, angles)) = pose
        {
            let (delta_wire, delta_deg) = compute_delta_angles(angles, p.last_raw_cmd_angles);
            p.pm_ps.origin = origin;
            p.wire_ps.origin = origin;
            p.pm_ps.velocity = Vec3::ZERO;
            p.wire_ps.velocity = Vec3::ZERO;
            p.pm_ps.view_angles = angles;
            p.wire_ps.viewangles = angles;
            p.pm_ps.delta_angles = delta_deg;
            p.wire_ps.delta_angles = delta_wire;
        }
    }

    /// `G_ClientNumberFromString`: a slot number, else a unique (colour-stripped,
    /// case-insensitive) name match.
    fn client_number_from_string(&self, raw: &str, engine: &dyn GameEngineBridge) -> Option<i32> {
        let raw = raw.trim();
        if let Ok(slot) = raw.parse::<i32>() {
            return self.players.contains_key(&slot).then_some(slot);
        }
        let wanted = clean_name(raw).to_ascii_lowercase();
        if wanted.is_empty() {
            return None;
        }
        let mut matches = self.players.keys().copied().filter(|&cid| {
            clean_name(&sanitized_player_name(engine, cid))
                .to_ascii_lowercase()
                .contains(&wanted)
        });
        let first = matches.next()?;
        matches.next().is_none().then_some(first)
    }

    /// g_cmds.c:Cmd_Follow_f.
    pub(super) fn cmd_follow(&mut self, client: i32, engine: &mut dyn GameEngineBridge) {
        let Some(p) = self.players.get(&client) else {
            return;
        };
        let (spectator, limbo, team) = (p.spectator, in_limbo(p), p.team);
        if engine.argc() != 2 {
            self.stop_following(client);
            return;
        }
        if !spectator && !limbo {
            engine.send_server_command(
                client,
                "print \"Can't follow while not in limbo if on a team!\n\"",
            );
            return;
        }
        let arg = engine.argv(1);
        let team_arg = if arg.trim().eq_ignore_ascii_case("axis") {
            Some(EntityTeam::Axis)
        } else if arg.trim().eq_ignore_ascii_case("allies") {
            Some(EntityTeam::Allies)
        } else {
            None
        };
        if let Some(wanted) = team_arg {
            if !spectator && team != wanted {
                engine.send_server_command(
                    client,
                    "print \"Can't follow a player on an enemy team!\n\"",
                );
                return;
            }
            let members = self
                .players
                .iter()
                .filter(|&(&cid, q)| cid != client && !q.spectator && q.team == wanted)
                .count();
            let name = team_display_name(wanted);
            if members == 0 {
                let verb = if spectator || team != wanted {
                    "is"
                } else {
                    "would be"
                };
                engine.send_server_command(
                    client,
                    &format!("print \"The {name} team {verb} empty!  Follow command ignored.\n\""),
                );
                return;
            }
            let f = self.round.follow.entry(client).or_default();
            if f.spec_team == Some(wanted) {
                f.spec_team = None;
                engine.send_server_command(
                    client,
                    &format!("print \"{name} team spectating is now disabled.\n\""),
                );
            } else {
                f.spec_team = Some(wanted);
                engine.send_server_command(
                    client,
                    &format!("print \"Spectator follow is now locked on the {name} team.\n\""),
                );
                self.follow_cycle(client, 1, false, false);
            }
            return;
        }
        let Some(target) = self.client_number_from_string(&arg, engine) else {
            engine.send_server_command(
                client,
                "print \"[lon]Bad client slot: [lof]no single connected player matches\n\"",
            );
            return;
        };
        let Some(t) = self.players.get(&target) else {
            return;
        };
        if !spectator && t.team != team {
            engine.send_server_command(
                client,
                "print \"Can't follow a player on an enemy team!\n\"",
            );
            return;
        }
        if target == client || t.spectator || t.pm_ps.pm_flags.contains(PmFlags::LIMBO) {
            return;
        }
        let f = self.round.follow.entry(client).or_default();
        f.target = Some(target);
        f.cursor = target;
        f.user_target = Some(target);
    }

    /// g_active.c:G_SpectatorAttackFollow: follow the living player under the crosshair. The
    /// trace only hits bodies (`CONTENTS_BODY`); passes 2..4 sweep a growing box.
    fn spectator_attack_follow(&mut self, client: i32) -> bool {
        let Some(p) = self.players.get(&client) else {
            return false;
        };
        let (forward, _, _) = angle_vectors(p.wire_ps.viewangles);
        let start = p.wire_ps.origin + forward * ATTACK_FOLLOW_START;
        let range = MAX_TRACE - ATTACK_FOLLOW_START;
        let mut hit = None;
        for pass in 0..4 {
            let (sweep_mins, sweep_maxs) = if pass == 0 {
                (Vec3::ZERO, Vec3::ZERO)
            } else {
                let scale = 4f32.powi(pass);
                (
                    STAND_MINS + ATTACK_FOLLOW_ENLARGE_MINS * scale,
                    STAND_MAXS + ATTACK_FOLLOW_ENLARGE_MAXS * scale,
                )
            };
            hit = self
                .players
                .iter()
                .filter(|&(&cid, t)| cid != client && !t.spectator && t.health > 0)
                .filter_map(|(&cid, t)| {
                    let origin = t.wire_ps.origin;
                    // Minkowski sum: the swept box against the body box.
                    let mins = origin + STAND_MINS - sweep_maxs;
                    let maxs = origin + STAND_MAXS - sweep_mins;
                    ray_aabb_distance(start, forward, mins, maxs, range).map(|d| (cid, d))
                })
                .min_by(|a, b| a.1.total_cmp(&b.1).then(a.0.cmp(&b.0)))
                .map(|(cid, _)| cid);
            if hit.is_some() {
                break;
            }
        }
        let Some(target) = hit else {
            return false;
        };
        let f = self.round.follow.entry(client).or_default();
        f.target = Some(target);
        f.cursor = target;
        f.user_target = Some(target);
        true
    }

    /// g_active.c:SpectatorThink's follow controls for spectators and limbo players. `true`
    /// when the usercmd is fully handled (a following spectator runs no pmove).
    pub(super) fn follow_client_think(
        &mut self,
        client: i32,
        engine: &mut dyn GameEngineBridge,
    ) -> bool {
        let Some(p) = self.players.get(&client) else {
            return false;
        };
        let spectator = p.spectator;
        let limbo = in_limbo(p);
        let cmd = engine.get_usercmd(client);
        let f = self.round.follow.entry(client).or_default();
        let old = std::mem::replace(&mut f.old_buttons, cmd.buttons);
        if !spectator && !limbo {
            return false;
        }
        let following = f.target.is_some();
        let held = |b: u8| cmd.buttons & b != 0;
        let pressed = |b: u8| held(b) && old & b == 0;
        if spectator && !following {
            if pressed(buttons::BUTTON_ATTACK)
                && !self.spectator_attack_follow(client)
                && !held(buttons::BUTTON_SPRINT)
            {
                // Attack + walk cycles through humans only; with none, any player.
                if held(buttons::BUTTON_WALKING) {
                    self.follow_cycle(client, 1, true, false);
                }
                if self
                    .round
                    .follow
                    .get(&client)
                    .is_none_or(|f| f.target.is_none())
                {
                    self.follow_cycle(client, 1, false, false);
                }
            }
            // Free flight: the normal spectator pmove runs.
            return false;
        }
        if pressed(buttons::BUTTON_ATTACK) && !held(buttons::BUTTON_ACTIVATE) {
            self.follow_cycle(client, 1, held(buttons::BUTTON_WALKING), false);
        } else if spectator && (pressed(buttons::BUTTON_ACTIVATE) || cmd.up_move > 0) {
            self.stop_following(client);
        }
        if !spectator {
            // Limbo: the dead body's think continues.
            return false;
        }
        if let Some(p) = self.players.get_mut(&client) {
            p.last_cmd_time = cmd.server_time;
            p.last_raw_cmd_angles = cmd.angles;
            p.pm_ps.command_time = cmd.server_time;
            p.wire_ps.command_time = cmd.server_time;
        }
        true
    }

    /// g_client.c:limbo's follow pick: the same teammate as last time (`G_FollowSame`), else
    /// the next living teammate after the own slot; nobody means watching the own body.
    fn enter_limbo_follow(&mut self, client: i32) {
        if let Some(p) = self.players.get_mut(&client) {
            p.wire_ps.viewlocked = VIEWLOCK_NONE;
            p.wire_ps.viewlocked_ent_num = 0;
        }
        let state = self.round.follow.get(&client).copied().unwrap_or_default();
        let same = state.user_target.filter(|&u| {
            u != client
                && self
                    .players
                    .get(&client)
                    .zip(self.players.get(&u))
                    .is_some_and(|(me, t)| can_follow(me, t, state.spec_team))
        });
        let f = self.round.follow.entry(client).or_default();
        f.limbo_started = true;
        f.target = same;
        f.medic_lock_target = None;
        f.medic_lock_seen_ms = 0;
        if let Some(u) = same {
            f.cursor = u;
            return;
        }
        f.cursor = client;
        self.follow_cycle(client, 1, false, true);
    }

    /// g_active.c:WolfFindMedic: lock a wounded player's view onto the nearest living unseated
    /// teammate medic within 1024 units whose eye is in sight (`CONTENTS_SOLID`,
    /// `fraction >= 0.95`), with target-switch, range, and brief LOS-occlusion hysteresis so
    /// uneven terrain or moving medics do not repeatedly flip the death camera 180°.
    fn find_medic(&mut self, client: i32, now: i32, world: &dyn CollisionWorld) {
        let Some((my_team, start)) = self.players.get(&client).map(|me| {
            (
                me.team,
                me.wire_ps.origin + Vec3::Z * me.wire_ps.viewheight as f32,
            )
        }) else {
            return;
        };

        let is_eligible = |cid: i32, p: &NativePlayer| -> bool {
            cid != client
                && !p.spectator
                && p.team == my_team
                && p.health > 0
                && !matches!(p.pm_ps.pm_type, PmType::Dead)
                && !p.pm_ps.pm_flags.contains(PmFlags::LIMBO)
                && p.player_class == PC_MEDIC
                && p.seat.is_none()
        };
        let has_los = |end: Vec3| -> bool {
            let tr = world.trace_world_and_entities(
                start,
                end,
                Vec3::ZERO,
                Vec3::ZERO,
                client,
                CONTENTS_SOLID,
                false,
            );
            tr.fraction >= 0.95
        };

        let (prev_target, prev_seen_ms) = self
            .round
            .follow
            .get(&client)
            .map_or((None, 0), |f| (f.medic_lock_target, f.medic_lock_seen_ms));
        let prev_state = prev_target.and_then(|prev_cid| {
            let p = self.players.get(&prev_cid)?;
            if !is_eligible(prev_cid, p) {
                return None;
            }
            let end = p.wire_ps.origin + Vec3::Z * p.wire_ps.viewheight as f32;
            let dist = start.distance(end);
            (dist < MEDIC_LOCK_RELEASE_RANGE).then(|| (prev_cid, dist, has_los(end)))
        });

        let mut other_visible: Option<(i32, f32)> = None;
        for (&cid, p) in &self.players {
            if Some(cid) == prev_target || !is_eligible(cid, p) {
                continue;
            }
            let end = p.wire_ps.origin + Vec3::Z * p.wire_ps.viewheight as f32;
            let dist = start.distance(end);
            let better = match other_visible {
                None => dist < MEDIC_LOCK_RANGE,
                Some((best_cid, best_dist)) => {
                    dist < best_dist || (dist == best_dist && cid < best_cid)
                }
            };
            if !better {
                continue;
            }
            if has_los(end) {
                other_visible = Some((cid, dist));
            }
        }

        let (chosen, seen_ms) = match prev_state {
            Some((prev_cid, prev_dist, true)) => match other_visible {
                Some((other_cid, other_dist))
                    if other_dist + MEDIC_SWITCH_HYSTERESIS < prev_dist =>
                {
                    (Some(other_cid), now)
                }
                _ => (Some(prev_cid), now),
            },
            Some((prev_cid, _, false)) => {
                if let Some((other_cid, _)) = other_visible {
                    (Some(other_cid), now)
                } else {
                    let elapsed = now.saturating_sub(prev_seen_ms);
                    if (0..MEDIC_LOS_GRACE_MS).contains(&elapsed) {
                        (Some(prev_cid), prev_seen_ms)
                    } else {
                        (None, 0)
                    }
                }
            }
            None => other_visible.map_or((None, 0), |(cid, _)| (Some(cid), now)),
        };

        let f = self.round.follow.entry(client).or_default();
        f.medic_lock_target = chosen;
        f.medic_lock_seen_ms = seen_ms;

        let (lock, ent) = chosen.map_or((VIEWLOCK_NONE, 0), |medic| (VIEWLOCK_MEDIC, medic));
        if let Some(me) = self.players.get_mut(&client) {
            me.wire_ps.viewlocked = lock;
            me.wire_ps.viewlocked_ent_num = ent;
        }
    }

    /// End-of-frame follow upkeep (`SpectatorClientEndFrame`'s target check, `limbo()`'s pick,
    /// `WolfFindMedic` for the wounded). A spectator whose target left the teams or went to
    /// limbo moves on to the next player (free flight when nobody is left); a limbo player
    /// re-picks a teammate (`ClientBegin` -> `limbo`).
    pub(super) fn follow_end_frame(&mut self, now: i32, world: &dyn CollisionWorld) {
        let mut ids: Vec<i32> = self.players.keys().copied().collect();
        ids.sort_unstable();
        for cid in ids {
            let Some(p) = self.players.get(&cid) else {
                continue;
            };
            let spectator = p.spectator;
            let limbo = in_limbo(p);
            if !spectator && !limbo {
                let wounded = p.health <= 0;
                if let Some(f) = self.round.follow.get_mut(&cid) {
                    f.target = None;
                    f.limbo_started = false;
                    if !wounded {
                        f.medic_lock_target = None;
                        f.medic_lock_seen_ms = 0;
                    }
                }
                if wounded {
                    self.find_medic(cid, now, world);
                } else if let Some(me) = self.players.get_mut(&cid)
                    && me.wire_ps.viewlocked == VIEWLOCK_MEDIC
                {
                    me.wire_ps.viewlocked = VIEWLOCK_NONE;
                    me.wire_ps.viewlocked_ent_num = 0;
                }
                continue;
            }
            let state = self.round.follow.get(&cid).copied().unwrap_or_default();
            if limbo && !state.limbo_started {
                self.enter_limbo_follow(cid);
                continue;
            }
            let Some(target) = state.target else {
                continue;
            };
            let valid = target != cid
                && self
                    .players
                    .get(&cid)
                    .zip(self.players.get(&target))
                    .is_some_and(|(me, t)| can_follow(me, t, state.spec_team));
            if valid {
                continue;
            }
            if !self.follow_cycle(cid, 1, false, true) {
                if spectator {
                    self.stop_following(cid);
                } else if let Some(f) = self.round.follow.get_mut(&cid) {
                    f.target = None;
                }
            }
        }
    }

    /// g_active.c:SpectatorClientEndFrame's playerstate copy for `client`'s snapshot.
    pub(super) fn follow_view_state(&self, client: i32) -> PlayerState {
        let Some(p) = self.players.get(&client) else {
            return PlayerState {
                client_num: client,
                ..Default::default()
            };
        };
        let own = &p.wire_ps;
        let own_flags = (own.e_flags & (EF_VOTED | EF_READY))
            | if self.round.ready.contains(&client) {
                EF_READY
            } else {
                0
            };
        let target = self
            .round
            .follow
            .get(&client)
            .and_then(|f| f.target)
            .filter(|&t| t != client)
            .and_then(|t| self.players.get(&t));
        let Some(t) = target else {
            let mut ps = own.clone();
            ps.e_flags |= own_flags;
            return ps;
        };
        let mut ps = t.wire_ps.clone();
        ps.pm_flags |= PmFlags::FOLLOW.bits() as i32;
        if in_limbo(p) {
            ps.pm_flags |= PmFlags::LIMBO.bits() as i32;
            ps.pm_time = own.pm_time;
            ps.persistant[PERS_RESPAWNS_LEFT] = own.persistant[PERS_RESPAWNS_LEFT];
            ps.persistant[PERS_RESPAWNS_PENALTY] = own.persistant[PERS_RESPAWNS_PENALTY];
            ps.stats[STAT_PLAYER_CLASS] = own.stats[STAT_PLAYER_CLASS];
        }
        ps.persistant[PERS_SCORE] = own.persistant[PERS_SCORE];
        ps.e_flags = (ps.e_flags & !(EF_VOTED | EF_READY)) | own_flags;
        ps
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn follow_cycle_walks_slots_and_wraps() {
        let clients = [0, 2, 5, 9];
        assert_eq!(next_follow_target(&clients, 2, 1, |_| true), Some(5));
        assert_eq!(next_follow_target(&clients, 9, 1, |_| true), Some(0));
        assert_eq!(next_follow_target(&clients, 2, -1, |_| true), Some(0));
        assert_eq!(next_follow_target(&clients, 0, -1, |_| true), Some(9));
        // A cursor that is no client (limbo start from the own slot 3).
        assert_eq!(next_follow_target(&clients, 3, 1, |c| c != 5), Some(9));
        // Only the current target qualifies: keep it (`None`, "leave it where it was").
        assert_eq!(next_follow_target(&clients, 5, 1, |c| c == 5), None);
        assert_eq!(next_follow_target(&[], 0, 1, |_| true), None);
    }

    #[test]
    fn clean_name_strips_colour_codes() {
        assert_eq!(clean_name("^1Red^7Baron"), "RedBaron");
        assert_eq!(clean_name("plain^"), "plain");
    }
}
