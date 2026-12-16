//! Keep a moving wedge on the march and give each follower a stable post at rest.

use glam::{Vec2, Vec3};

use super::detour::{nearby_hulls, squad_stand_point};
use crate::bots::perception::evaluate_hazard_avoidance;
use crate::bots::runtime::{
    AssistTarget, BotPlayerObservation, BotRuntime, BotWorldContext, SlotIndexMap,
};
use crate::bots::squad::{FireteamMovementDirective, FireteamOrder};
use crate::territory::ExpandedFireteamManager;

const SETTLE_MS: i32 = 650;
const LEADER_LEASH: f32 = 56.0;
const POST_SPACING: f32 = 88.0;

#[derive(Clone, Copy, Debug)]
struct Post {
    position: Vec3,
    facing: Vec2,
    stop_radius: f32,
}

#[derive(Clone, Copy, Debug)]
pub(in crate::bots::runtime) struct Formation {
    leader: usize,
    order: FireteamOrder,
    rank: usize,
    anchor: Vec3,
    yaw: f32,
    since: i32,
    post: Option<Post>,
    holding: bool,
}

pub(super) enum SquadMove {
    Travel(FireteamMovementDirective),
    /// World point to watch when there's no contact.
    Hold(Vec3),
}

impl BotRuntime {
    pub(super) fn squad_move(
        &mut self,
        obs: &BotPlayerObservation,
        ctx: &BotWorldContext<'_>,
        player_by_slot: &SlotIndexMap,
        fireteams: Option<&ExpandedFireteamManager>,
    ) -> Option<SquadMove> {
        let slot = obs.slot_idx;
        let brain = self.brains.get(&slot)?;
        let escort = match brain.pending_human_assist {
            Some((AssistTarget::Escort(client), _)) => Some(client),
            _ => None,
        };
        let ft = &brain.fireteam;
        let ft_leader = ft
            .human_leader_client_num
            .and_then(|n| usize::try_from(n).ok());
        let leader_slot = escort.or(ft_leader)?;
        let leader = &ctx.players[player_by_slot.get(leader_slot)?];
        if leader.team != obs.team || leader.is_bot {
            return None;
        }
        let now = ctx.level_time_ms;
        let (order, rank) = if Some(leader_slot) != ft_leader {
            (FireteamOrder::FollowMe, 0)
        } else {
            ft.order_and_slot(fireteams?, slot as i32, now)?
        };
        let following = order == FireteamOrder::FollowMe;
        if following && !leader.alive {
            return None;
        }
        let anchor = match order {
            FireteamOrder::FollowMe => leader.origin,
            FireteamOrder::HoldPosition { position }
            | FireteamOrder::Fallback { position }
            | FireteamOrder::AttackPosition { position } => position,
            FireteamOrder::Release => return None,
        };
        let travelling =
            following && (leader.on_ladder || leader.water_level >= 2 || leader.seat.is_some());
        let moving = following && leader.velocity.length_squared() > 48.0 * 48.0;
        // Freeze the heading as soon as the leader stops. Looking around or taking
        // a small step should never send the squad running through the leader.
        let mut formation = brain
            .formation
            .filter(|f| {
                !travelling
                    && (!moving || f.post.is_some())
                    && f.leader == leader_slot
                    && f.order == order
                    && f.rank == rank
                    && f.anchor.distance_squared(anchor) <= LEADER_LEASH * LEADER_LEASH
            })
            .unwrap_or(Formation {
                leader: leader_slot,
                order,
                rank,
                anchor,
                yaw: leader.view_angles.y,
                since: now,
                post: None,
                holding: false,
            });

        let mut dir = order.movement(formation.anchor, formation.yaw, rank)?;
        let mut hold = None;
        let settled = following && !travelling && now.saturating_sub(formation.since) >= SETTLE_MS;
        if dir.hold_at_target || settled || formation.post.is_some() {
            // A late arrival may find a teammate or a parked vehicle in the way.
            // Retry locally on a stall, without probing every frame or moving settled bots.
            if !formation.holding
                && formation.post.is_some()
                && now.saturating_sub(formation.since) >= 2_000
                && obs.origin.distance_squared(formation.anchor) < 320.0 * 320.0
                && self
                    .manager
                    .agent(slot)
                    .is_some_and(|a| a.locomotion.is_stalled())
            {
                formation.post = None;
                formation.since = now;
            }
            let post = *formation.post.get_or_insert_with(|| {
                self.choose_squad_post(obs, ctx, formation.anchor, formation.yaw, rank)
            });
            dir.target_pos = post.position;
            // A wider release radius absorbs the last step of momentum and small bumps.
            let radius = post.stop_radius + if formation.holding { 22.0 } else { 0.0 };
            let delta = post.position - obs.origin;
            formation.holding = delta.truncate().length_squared() <= radius * radius
                && delta.z.abs() <= 36.0
                && !obs.on_ladder
                && obs.water_level < 2;
            if formation.holding {
                hold = Some(
                    obs.origin
                        + post.facing.extend(0.0) * 512.0
                        + Vec3::Z * obs.posture.eye_height(),
                );
            }
        }
        self.brains.get_mut(&slot)?.formation = Some(formation);
        Some(hold.map_or(SquadMove::Travel(dir), SquadMove::Hold))
    }

    fn choose_squad_post(
        &self,
        obs: &BotPlayerObservation,
        ctx: &BotWorldContext<'_>,
        anchor: Vec3,
        yaw: f32,
        rank: usize,
    ) -> Post {
        // The usual three followers take opposite flanks and the rear. Larger
        // fireteams fill the gaps, leaving the leader's forward lane clear.
        const SECTORS: [f32; 7] = [-90.0, 90.0, 180.0, -135.0, 135.0, -45.0, 45.0];
        let heading = yaw + SECTORS[rank % SECTORS.len()];
        let forward = Vec2::from_angle(yaw.to_radians());
        let hulls = nearby_hulls(ctx, anchor, 640.0, None);
        let mut open = None;
        for turn in [0.0_f32, 35.0, -35.0, 75.0, -75.0, 135.0, -135.0, 180.0] {
            // Prefer a wall within this sector. Only cross to another sector if blocked.
            if open.is_some() && turn.abs() > 35.0 {
                break;
            }
            let dir = Vec2::from_angle((heading + turn).to_radians());
            if dir.dot(forward) > 0.8 {
                continue;
            }
            let Some((position, wall)) = squad_stand_point(ctx.world, anchor, dir) else {
                continue;
            };
            if hulls.iter().any(|h| h.blocks_segment(anchor, position))
                || ctx.players.iter().any(|p| {
                    if !p.alive || p.slot_idx == obs.slot_idx || p.team != obs.team {
                        return false;
                    }
                    p.origin.distance_squared(position) < 64.0 * 64.0
                        || self
                            .brains
                            .get(&p.slot_idx)
                            .and_then(|b| b.formation?.post)
                            .is_some_and(|post| {
                                post.position.distance_squared(position)
                                    < POST_SPACING * POST_SPACING
                            })
                })
                || evaluate_hazard_avoidance(position, ctx.hazards).is_some()
            {
                continue;
            }
            if let Some(normal) = wall {
                // Look along the wall with a slight bias toward open ground.
                let along = normal.perp();
                let facing = along * along.dot(forward).signum() + normal * 0.35;
                return Post {
                    position,
                    facing,
                    stop_radius: 30.0,
                };
            }
            open.get_or_insert(Post {
                position,
                facing: dir,
                stop_radius: 30.0,
            });
        }
        // If the space is too tight, let a nearby follower wait where it stands.
        // Farther out, stop on the approach side before reaching the leader.
        open.unwrap_or_else(|| {
            let offset = obs.origin - anchor;
            let away = offset
                .truncate()
                .normalize_or(Vec2::from_angle(heading.to_radians()));
            Post {
                position: anchor,
                facing: away,
                stop_radius: 160.0,
            }
        })
    }
}
