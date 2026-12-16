//! Squad coordination, supply pickups, rate-throttled ET voice macros, and Fireteam integration
//! for server-hosted bots.
//!
//! Pure Rust (Bevy-free), native id Tech 3 right-handed Z-up (`glam::Vec3`), directly compatible
//! with [`crate::territory::ExpandedFireteamManager`].

use std::collections::BTreeMap;

use glam::Vec3;

use crate::territory::{ExpandedFireteamManager, MAX_NATIVE_FIRETEAM_SIZE};

use super::lifecycle::BotClass;
use super::path::BotTeam;

/// Maximum detour distance (world units) for grabbing dropped medpacks, ammo packs, or compatible
/// weapons lying on the ground.
pub const PICKUP_DETOUR_RADIUS: f32 = 200.0;

/// Maximum detour distance (world units) to visit a map health or ammo cabinet when depleted.
pub const CABINET_DETOUR_RADIUS: f32 = 640.0;

/// Base per-bot voice macro cooldown (milliseconds) at small bot counts (`<= 4` bots).
pub const BASE_BOT_VOICE_COOLDOWN_MS: i32 = 8_000;

/// Base team-wide voice macro cooldown (milliseconds) at small bot counts (`<= 4` bots).
pub const BASE_TEAM_VOICE_COOLDOWN_MS: i32 = 2_500;

/// Minimum cooldown (milliseconds) between identical team callouts of the same [`VoiceMacro`].
pub const BASE_SAME_MACRO_COOLDOWN_MS: i32 = 6_000;

/// Maximum response range (world units) for a bot to answer a human `NeedMedic`/`NeedAmmo` request.
pub const HUMAN_SUPPORT_RESPONSE_RANGE: f32 = 1_400.0;

/// Default duration (milliseconds) for a timed Fireteam order before reverting to `FollowMe`.
pub const DEFAULT_FIRETEAM_ORDER_DURATION_MS: i32 = 30_000;

/// Category of world supply pickup or map cabinet.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PickupKind {
    /// Dropped Medic medpack (`item_health`).
    Medpack,
    /// Dropped Field Ops ammo pack (`weapon_magicammo`).
    AmmoPack,
    /// Dropped weapon compatible with this bot's class/team.
    CompatibleWeapon,
    /// Map health cabinet (`trigger_heal` / `misc_cabinet_health`).
    HealthCabinet,
    /// Map ammo cabinet (`trigger_ammo` / `misc_cabinet_supply`).
    AmmoCabinet,
}

/// Supply pickup or cabinet observed in the world.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WorldPickup {
    /// Server entity index.
    pub entity_num: i32,
    /// Kind of pickup or cabinet.
    pub kind: PickupKind,
    /// Z-up world position.
    pub origin: Vec3,
    /// Whether the pickup is currently active and reachable.
    pub available: bool,
    /// Remaining charge/pool for map cabinets (ignored for dropped packs).
    pub remaining_charges: i32,
}

/// Current sustain status of a bot evaluating nearby pickups and cabinets.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SustainNeed {
    /// Bot Z-up origin.
    pub origin: Vec3,
    /// Current health.
    pub health: i32,
    /// Maximum health.
    pub max_health: i32,
    /// `true` when primary weapon reserve ammo is low/empty.
    pub ammo_low: bool,
    /// `true` when the bot wants an upgraded compatible dropped weapon (e.g. SMG over pistol).
    pub wants_better_weapon: bool,
    /// `true` when actively engaged in a firefight.
    pub in_combat: bool,
}

/// Chosen supply pickup or cabinet detour.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PickupSelection {
    /// Target entity index.
    pub entity_num: i32,
    /// Pickup category.
    pub kind: PickupKind,
    /// Destination Z-up world position.
    pub target_pos: Vec3,
    /// Distance from the bot in world units.
    pub distance: f32,
    /// Selection score (higher = more urgent).
    pub score: f32,
}

/// Select the best nearby medpack, ammo pack, compatible weapon, or health/ammo cabinet.
///
/// Dropped items are strictly capped to [`PICKUP_DETOUR_RADIUS`] (`200u`) so bots grab supplies
/// along their route without wandering off objectives. Map cabinets allow up to
/// [`CABINET_DETOUR_RADIUS`] when the bot is genuinely depleted and not locked in close combat.
#[must_use]
pub fn select_sustain_pickup(
    need: &SustainNeed,
    pickups: &[WorldPickup],
) -> Option<PickupSelection> {
    let max_hp = need.max_health.max(1);
    let hp_frac = (need.health as f32 / max_hp as f32).clamp(0.0, 1.0);
    let wants_health = need.health < max_hp && hp_frac < 0.85;
    let critically_low_hp = hp_frac < 0.60;

    let mut best: Option<PickupSelection> = None;

    for pickup in pickups {
        if !pickup.available {
            continue;
        }
        let dist = need.origin.distance(pickup.origin);
        let (max_range, base_urgency) = match pickup.kind {
            PickupKind::Medpack => {
                if !wants_health {
                    continue;
                }
                (PICKUP_DETOUR_RADIUS, (1.0 - hp_frac) * 120.0 + 30.0)
            }
            PickupKind::AmmoPack => {
                if !need.ammo_low {
                    continue;
                }
                (PICKUP_DETOUR_RADIUS, 85.0)
            }
            PickupKind::CompatibleWeapon => {
                if !need.wants_better_weapon || need.in_combat {
                    continue;
                }
                (PICKUP_DETOUR_RADIUS, 45.0)
            }
            PickupKind::HealthCabinet => {
                if !critically_low_hp || pickup.remaining_charges <= 0 {
                    continue;
                }
                let cap = if need.in_combat {
                    PICKUP_DETOUR_RADIUS
                } else {
                    CABINET_DETOUR_RADIUS
                };
                (cap, (1.0 - hp_frac) * 105.0 + 15.0)
            }
            PickupKind::AmmoCabinet => {
                if !need.ammo_low || pickup.remaining_charges <= 0 {
                    continue;
                }
                let cap = if need.in_combat {
                    PICKUP_DETOUR_RADIUS
                } else {
                    CABINET_DETOUR_RADIUS
                };
                (cap, 75.0)
            }
        };

        if dist > max_range {
            continue;
        }
        let score = base_urgency - dist * 0.12;
        if best.is_none_or(|b| score > b.score) {
            best = Some(PickupSelection {
                entity_num: pickup.entity_num,
                kind: pickup.kind,
                target_pos: pickup.origin,
                distance: dist,
                score,
            });
        }
    }

    best
}

/// Authentic Wolfenstein: Enemy Territory team voice macros (`vsay_team`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum VoiceMacro {
    NeedMedic,
    NeedAmmo,
    Constructing,
    CoverMe,
    EnemyDisguised,
    DisarmDynamite,
    Thanks,
    Welcome,
    Sorry,
    FollowMe,
    Affirmative,
    Negative,
    Incoming,
    HoldFire,
}

impl VoiceMacro {
    /// Canonical ET `vsay_team` client command string.
    #[must_use]
    pub const fn vsay_team_command(self) -> &'static str {
        match self {
            Self::NeedMedic => "vsay_team Medic",
            Self::NeedAmmo => "vsay_team NeedAmmo",
            Self::Constructing => "vsay_team ClearPath",
            Self::CoverMe => "vsay_team CoverMe",
            Self::EnemyDisguised => "vsay_team EnemyDisguised",
            Self::DisarmDynamite => "vsay_team DisarmDynamite",
            Self::Thanks => "vsay_team Thanks",
            Self::Welcome => "vsay_team Welcome",
            Self::Sorry => "vsay_team Sorry",
            Self::FollowMe => "vsay_team FollowMe",
            Self::Affirmative => "vsay_team Affirmative",
            Self::Negative => "vsay_team Negative",
            Self::Incoming => "vsay_team Incoming",
            Self::HoldFire => "vsay_team HoldFire",
        }
    }
}

/// Scales voice macro rate limits inversely with active bot count so large matches (`64..256`
/// bots) remain readable without team-chat spam.
#[derive(Debug, Clone, Default)]
pub struct VoiceChatLimiter {
    last_bot_speak_ms: BTreeMap<usize, i32>,
    last_team_speak_ms: BTreeMap<BotTeam, i32>,
    last_team_macro_ms: BTreeMap<(BotTeam, VoiceMacro), i32>,
}

impl VoiceChatLimiter {
    /// Create a fresh voice-chat rate limiter.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Compute the effective cooldown multiplier for `active_bot_count` bots.
    ///
    /// - `<= 4` bots -> `1x`
    /// - `16` bots -> `4x`
    /// - `64` bots -> `16x`
    /// - `256` bots -> `64x`
    #[must_use]
    pub fn bot_count_scale(active_bot_count: usize) -> i32 {
        (active_bot_count / 4).clamp(1, 64) as i32
    }

    /// Attempt to emit `macro_kind` for `bot_client_num` on `team`.
    ///
    /// Returns `Some("vsay_team ...")` when allowed and updates all cooldown timestamps, or `None`
    /// when rate-limited. Urgent tactical alerts (`DisarmDynamite`, `EnemyDisguised`, `Incoming`)
    /// halve the team-wide cooldown so critical warnings still break through.
    pub fn try_emit(
        &mut self,
        bot_client_num: usize,
        team: BotTeam,
        active_bot_count: usize,
        macro_kind: VoiceMacro,
        now_ms: i32,
        urgent: bool,
    ) -> Option<&'static str> {
        let scale = Self::bot_count_scale(active_bot_count);
        let bot_cd = BASE_BOT_VOICE_COOLDOWN_MS.saturating_mul(scale);
        let mut team_cd = BASE_TEAM_VOICE_COOLDOWN_MS.saturating_mul(scale);
        let mut same_macro_cd = BASE_SAME_MACRO_COOLDOWN_MS.saturating_mul(scale);
        if urgent {
            team_cd = (team_cd / 2).max(1_000);
            same_macro_cd = (same_macro_cd / 2).max(2_000);
        }

        if let Some(&last) = self.last_bot_speak_ms.get(&bot_client_num)
            && now_ms.saturating_sub(last) < bot_cd
        {
            return None;
        }
        if let Some(&last) = self.last_team_speak_ms.get(&team)
            && now_ms.saturating_sub(last) < team_cd
        {
            return None;
        }
        if let Some(&last) = self.last_team_macro_ms.get(&(team, macro_kind))
            && now_ms.saturating_sub(last) < same_macro_cd
        {
            return None;
        }

        self.last_bot_speak_ms.insert(bot_client_num, now_ms);
        self.last_team_speak_ms.insert(team, now_ms);
        self.last_team_macro_ms.insert((team, macro_kind), now_ms);
        Some(macro_kind.vsay_team_command())
    }

    /// Clear state for a disconnected/kicked bot slot.
    pub fn forget_bot(&mut self, bot_client_num: usize) {
        self.last_bot_speak_ms.remove(&bot_client_num);
    }
}

/// Parsed request issued by a human teammate via quick-voice (`vsay_team`) or team chat.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum HumanSquadRequest {
    NeedMedic {
        requester_client_num: i32,
        requester_pos: Vec3,
    },
    NeedAmmo {
        requester_client_num: i32,
        requester_pos: Vec3,
    },
    CoverMe {
        requester_client_num: i32,
        requester_pos: Vec3,
    },
    FollowMe {
        requester_client_num: i32,
        requester_pos: Vec3,
    },
    ClassChange {
        requester_client_num: i32,
        requested_class: BotClass,
    },
}

/// Action a bot can take in response to a [`HumanSquadRequest`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum HumanRequestAction {
    /// Move to assist the human teammate (deliver medpack, ammo, or escort).
    AssistTeammate {
        target_client_num: i32,
        target_pos: Vec3,
        ack_macro: VoiceMacro,
    },
    /// Queue a class change on next respawn (or immediately in warmup/limbo).
    QueueClassSwitch {
        target_class: BotClass,
        ack_macro: VoiceMacro,
    },
}

/// Parse an ET `vsay_team` identifier sent by a human player into a [`HumanSquadRequest`].
#[must_use]
pub fn parse_human_voice_macro(
    vsay_id: &str,
    requester_client_num: i32,
    requester_pos: Vec3,
) -> Option<HumanSquadRequest> {
    let lower = vsay_id.trim().to_ascii_lowercase();
    match lower.as_str() {
        "medic" | "fthealme" | "ftreviveteammate" => Some(HumanSquadRequest::NeedMedic {
            requester_client_num,
            requester_pos,
        }),
        "needammo" | "ftresupplyme" => Some(HumanSquadRequest::NeedAmmo {
            requester_client_num,
            requester_pos,
        }),
        "coverme" | "ftprovidecover" => Some(HumanSquadRequest::CoverMe {
            requester_client_num,
            requester_pos,
        }),
        "followme" | "ftfallin" => Some(HumanSquadRequest::FollowMe {
            requester_client_num,
            requester_pos,
        }),
        "needengineer" => Some(HumanSquadRequest::ClassChange {
            requester_client_num,
            requested_class: BotClass::Engineer,
        }),
        "needops" => Some(HumanSquadRequest::ClassChange {
            requester_client_num,
            requested_class: BotClass::FieldOps,
        }),
        _ => None,
    }
}

/// Parse a human team-chat line (`say_team`) for natural support or class-change requests
/// (e.g. `"need medic"`, `"go engi"`, `"we need fops"`, `"switch to covert"`).
#[must_use]
pub fn parse_human_chat_request(
    message: &str,
    requester_client_num: i32,
    requester_pos: Vec3,
) -> Option<HumanSquadRequest> {
    let lower = message.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return None;
    }

    let asks_class_switch = lower.contains("go ")
        || lower.contains("switch")
        || lower.contains("we need")
        || lower.contains("need more")
        || lower.contains("play ");
    let wants_class_or_need = asks_class_switch || lower.contains("need");

    if wants_class_or_need && (lower.contains("engi") || lower.contains("engineer")) {
        return Some(HumanSquadRequest::ClassChange {
            requester_client_num,
            requested_class: BotClass::Engineer,
        });
    }
    if wants_class_or_need
        && (lower.contains("fops") || lower.contains("field ops") || lower.contains("fieldops"))
    {
        return Some(HumanSquadRequest::ClassChange {
            requester_client_num,
            requested_class: BotClass::FieldOps,
        });
    }
    if wants_class_or_need
        && (lower.contains("covert") || lower.contains("covops") || lower.contains("sniper"))
    {
        return Some(HumanSquadRequest::ClassChange {
            requester_client_num,
            requested_class: BotClass::CovertOps,
        });
    }
    if wants_class_or_need
        && (lower.contains("soldier") || lower.contains("panzer") || lower.contains("mortar"))
    {
        return Some(HumanSquadRequest::ClassChange {
            requester_client_num,
            requested_class: BotClass::Soldier,
        });
    }
    if lower.contains("medic") {
        if asks_class_switch {
            return Some(HumanSquadRequest::ClassChange {
                requester_client_num,
                requested_class: BotClass::Medic,
            });
        }
        if lower.contains("need") || lower.contains("heal") || lower.contains("revive") {
            return Some(HumanSquadRequest::NeedMedic {
                requester_client_num,
                requester_pos,
            });
        }
    }
    if lower.contains("ammo") {
        return Some(HumanSquadRequest::NeedAmmo {
            requester_client_num,
            requester_pos,
        });
    }
    if lower.contains("cover me") || lower.contains("coverme") {
        return Some(HumanSquadRequest::CoverMe {
            requester_client_num,
            requester_pos,
        });
    }
    if lower.contains("follow me") || lower.contains("followme") {
        return Some(HumanSquadRequest::FollowMe {
            requester_client_num,
            requester_pos,
        });
    }
    None
}

/// Evaluate whether a bot with `bot_class` at `bot_pos` should answer a [`HumanSquadRequest`].
#[must_use]
pub fn evaluate_human_request_response(
    bot_class: BotClass,
    bot_pos: Vec3,
    request: &HumanSquadRequest,
    allow_class_switch: bool,
) -> Option<HumanRequestAction> {
    match *request {
        HumanSquadRequest::NeedMedic {
            requester_client_num,
            requester_pos,
        } => {
            if bot_class == BotClass::Medic
                && bot_pos.distance(requester_pos) <= HUMAN_SUPPORT_RESPONSE_RANGE
            {
                Some(HumanRequestAction::AssistTeammate {
                    target_client_num: requester_client_num,
                    target_pos: requester_pos,
                    ack_macro: VoiceMacro::Affirmative,
                })
            } else {
                None
            }
        }
        HumanSquadRequest::NeedAmmo {
            requester_client_num,
            requester_pos,
        } => {
            if bot_class == BotClass::FieldOps
                && bot_pos.distance(requester_pos) <= HUMAN_SUPPORT_RESPONSE_RANGE
            {
                Some(HumanRequestAction::AssistTeammate {
                    target_client_num: requester_client_num,
                    target_pos: requester_pos,
                    ack_macro: VoiceMacro::Affirmative,
                })
            } else {
                None
            }
        }
        HumanSquadRequest::CoverMe {
            requester_client_num,
            requester_pos,
        }
        | HumanSquadRequest::FollowMe {
            requester_client_num,
            requester_pos,
        } => {
            if bot_pos.distance(requester_pos) <= HUMAN_SUPPORT_RESPONSE_RANGE {
                Some(HumanRequestAction::AssistTeammate {
                    target_client_num: requester_client_num,
                    target_pos: requester_pos,
                    ack_macro: VoiceMacro::Affirmative,
                })
            } else {
                None
            }
        }
        HumanSquadRequest::ClassChange {
            requested_class, ..
        } => {
            if allow_class_switch && bot_class != requested_class {
                Some(HumanRequestAction::QueueClassSwitch {
                    target_class: requested_class,
                    ack_macro: VoiceMacro::Affirmative,
                })
            } else {
                None
            }
        }
    }
}

/// Tactical order issued by a human Fireteam leader to bot squadmates.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub enum FireteamOrder {
    /// Follow the leader in staggered formation.
    #[default]
    FollowMe,
    /// Camp and defend `position`.
    HoldPosition { position: Vec3 },
    /// Push and attack `position`.
    AttackPosition { position: Vec3 },
    /// Fall back to `position`.
    Fallback { position: Vec3 },
    /// Release bots back to autonomous map objective play.
    Release,
}

/// Result of a bot evaluating an incoming Fireteam invitation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FireteamInviteDecision {
    Accepted { fireteam_id: u16 },
    DeclinedUnknownFireteam,
    DeclinedWrongTeam,
    DeclinedFull,
    DeclinedAlreadyInFireteam,
}

/// Result of synchronizing a bot's Fireteam membership with [`ExpandedFireteamManager`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FireteamSyncStatus {
    /// Bot is not currently in a Fireteam.
    NotInFireteam,
    /// Bot remains an active member under a connected human leader.
    Active { fireteam_id: u16 },
    /// Human leader disconnected/left; bot left the Fireteam (other members may remain).
    LeftLeaderDisconnected { fireteam_id: u16 },
    /// Human leader disconnected/left and this bot was the last member, disbanding the Fireteam.
    LeftAndDisbanded { fireteam_id: u16 },
}

/// Navigation & stance directive derived from an active Fireteam order.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FireteamMovementDirective {
    /// World Z-up destination for the bot.
    pub target_pos: Vec3,
    /// `true` when the bot should hold/camp defensively upon arrival.
    pub hold_at_target: bool,
    /// `true` when the bot should sprint to catch up or retreat quickly.
    pub urgent_sprint: bool,
}

/// Per-bot Fireteam membership and active squad-leader order state.
#[derive(Debug, Clone, Default)]
pub struct BotFireteamState {
    /// Active [`ExpandedFireteamManager`] fireteam id, if any.
    pub fireteam_id: Option<u16>,
    /// Client slot of the human leader who invited this bot.
    pub human_leader_client_num: Option<i32>,
    /// Currently active squad order.
    pub active_order: FireteamOrder,
    /// Server time when `active_order` was issued.
    pub order_issued_ms: i32,
    /// Server time when a timed order expires back to [`FireteamOrder::FollowMe`] (`0` = none).
    pub order_expiry_ms: i32,
}

impl BotFireteamState {
    /// Accept a Fireteam invitation from a same-team Fireteam when the bot is not already in one.
    pub fn accept_invite(
        &mut self,
        manager: &mut ExpandedFireteamManager,
        fireteam_id: u16,
        bot_client_num: i32,
        bot_team: BotTeam,
        now_ms: i32,
    ) -> FireteamInviteDecision {
        if self.fireteam_id.is_some() || manager.fireteam_of(bot_client_num).is_some() {
            return FireteamInviteDecision::DeclinedAlreadyInFireteam;
        }
        let Some(ft) = manager.get(fireteam_id) else {
            return FireteamInviteDecision::DeclinedUnknownFireteam;
        };
        let entity_team = bot_team.to_entity_team();
        if ft.team != entity_team {
            return FireteamInviteDecision::DeclinedWrongTeam;
        }
        if ft.members.len() >= MAX_NATIVE_FIRETEAM_SIZE {
            return FireteamInviteDecision::DeclinedFull;
        }
        let leader_client_num = ft.leader_client_num;
        if manager
            .join_fireteam(fireteam_id, bot_client_num, entity_team)
            .is_err()
        {
            return FireteamInviteDecision::DeclinedFull;
        }
        self.fireteam_id = Some(fireteam_id);
        self.human_leader_client_num = Some(leader_client_num);
        self.active_order = FireteamOrder::FollowMe;
        self.order_issued_ms = now_ms;
        self.order_expiry_ms = 0;
        FireteamInviteDecision::Accepted { fireteam_id }
    }

    /// Record a new leader order (e.g. from Fireteam quick-menu or team chat).
    pub fn issue_order(&mut self, order: FireteamOrder, now_ms: i32, duration_ms: i32) {
        self.active_order = order;
        self.order_issued_ms = now_ms;
        self.order_expiry_ms = if duration_ms > 0 {
            now_ms.saturating_add(duration_ms)
        } else {
            0
        };
    }

    /// Synchronize membership with [`ExpandedFireteamManager`].
    ///
    /// If the human leader disconnected or left the Fireteam (so no human leads it anymore), the
    /// bot automatically leaves via [`ExpandedFireteamManager::leave_fireteam`], cleanly disbanding
    /// the Fireteam once the last bot exits.
    pub fn sync_membership(
        &mut self,
        manager: &mut ExpandedFireteamManager,
        bot_client_num: i32,
        is_human_connected: impl Fn(i32) -> bool,
    ) -> FireteamSyncStatus {
        let Some(ft_id) = self.fireteam_id else {
            return FireteamSyncStatus::NotInFireteam;
        };

        let leader_still_active = manager.get(ft_id).is_some_and(|ft| {
            let tracked_ok = self
                .human_leader_client_num
                .is_some_and(|leader| ft.members.contains(&leader) && is_human_connected(leader));
            tracked_ok || is_human_connected(ft.leader_client_num)
        });

        if leader_still_active {
            if let Some(ft) = manager.get(ft_id)
                && is_human_connected(ft.leader_client_num)
            {
                self.human_leader_client_num = Some(ft.leader_client_num);
            }
            return FireteamSyncStatus::Active { fireteam_id: ft_id };
        }

        let disbanded = manager.leave_fireteam(bot_client_num);
        self.fireteam_id = None;
        self.human_leader_client_num = None;
        self.active_order = FireteamOrder::Release;
        self.order_expiry_ms = 0;

        if disbanded.is_some() {
            FireteamSyncStatus::LeftAndDisbanded { fireteam_id: ft_id }
        } else {
            FireteamSyncStatus::LeftLeaderDisconnected { fireteam_id: ft_id }
        }
    }

    pub(super) fn order_and_slot(
        &self,
        manager: &ExpandedFireteamManager,
        bot_client_num: i32,
        now_ms: i32,
    ) -> Option<(FireteamOrder, usize)> {
        let ft_id = self.fireteam_id?;
        let ft = manager.get(ft_id)?;
        let slot = ft
            .members
            .iter()
            .filter(|&&m| m != ft.leader_client_num)
            .position(|&m| m == bot_client_num)?;
        let effective_order = if self.order_expiry_ms > 0 && now_ms >= self.order_expiry_ms {
            FireteamOrder::FollowMe
        } else {
            self.active_order
        };
        Some((effective_order, slot))
    }

    /// Compute the active movement directive for this bot based on the current Fireteam order.
    #[must_use]
    pub fn evaluate_order(
        &self,
        manager: &ExpandedFireteamManager,
        bot_client_num: i32,
        leader_pos: Vec3,
        leader_yaw_deg: f32,
        now_ms: i32,
    ) -> Option<FireteamMovementDirective> {
        let (order, slot) = self.order_and_slot(manager, bot_client_num, now_ms)?;
        order.movement(leader_pos, leader_yaw_deg, slot)
    }
}

impl FireteamOrder {
    pub(super) fn movement(
        self,
        leader_pos: Vec3,
        leader_yaw_deg: f32,
        slot: usize,
    ) -> Option<FireteamMovementDirective> {
        match self {
            FireteamOrder::Release => None,
            FireteamOrder::FollowMe => Some(FireteamMovementDirective {
                target_pos: formation_follow_pos(leader_pos, leader_yaw_deg, slot),
                hold_at_target: false,
                urgent_sprint: false,
            }),
            FireteamOrder::HoldPosition { position } => Some(FireteamMovementDirective {
                target_pos: position,
                hold_at_target: true,
                urgent_sprint: false,
            }),
            FireteamOrder::AttackPosition { position } => Some(FireteamMovementDirective {
                target_pos: position,
                hold_at_target: false,
                urgent_sprint: true,
            }),
            FireteamOrder::Fallback { position } => Some(FireteamMovementDirective {
                target_pos: position,
                hold_at_target: true,
                urgent_sprint: true,
            }),
        }
    }
}

/// Compute a staggered wedge formation point behind a Fireteam leader in Z-up world coordinates so
/// bot squadmates neither stack on the same tile nor block the leader's sightline/doorway.
#[must_use]
pub fn formation_follow_pos(
    leader_pos: Vec3,
    leader_yaw_deg: f32,
    follower_slot_index: usize,
) -> Vec3 {
    let yaw = leader_yaw_deg.to_radians();
    let forward = Vec3::new(yaw.cos(), yaw.sin(), 0.0);
    // In id Tech 3 right-handed Z-up, +X is forward at yaw=0 and -Y is right.
    let right = Vec3::new(yaw.sin(), -yaw.cos(), 0.0);

    let row = (follower_slot_index / 2) as f32;
    let side = if follower_slot_index.is_multiple_of(2) {
        1.0
    } else {
        -1.0
    };

    let back_dist = 104.0 + row * 72.0;
    let lateral_dist = 64.0 + row * 24.0;
    leader_pos - forward * back_dist + right * (side * lateral_dist)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::interest::EntityTeam;

    #[test]
    fn sustain_pickup_detours_within_200u_and_uses_cabinets_when_depleted() {
        let pickups = vec![
            WorldPickup {
                entity_num: 10,
                kind: PickupKind::Medpack,
                origin: Vec3::new(150.0, 0.0, 0.0),
                available: true,
                remaining_charges: 1,
            },
            WorldPickup {
                entity_num: 11,
                kind: PickupKind::Medpack,
                origin: Vec3::new(350.0, 0.0, 0.0),
                available: true,
                remaining_charges: 1,
            },
            WorldPickup {
                entity_num: 12,
                kind: PickupKind::AmmoCabinet,
                origin: Vec3::new(480.0, 0.0, 0.0),
                available: true,
                remaining_charges: 4,
            },
        ];

        // Injured bot grabs nearby medpack within 200u.
        let injured = SustainNeed {
            origin: Vec3::ZERO,
            health: 45,
            max_health: 100,
            ammo_low: true,
            wants_better_weapon: false,
            in_combat: false,
        };
        let picked = select_sustain_pickup(&injured, &pickups).expect("medpack chosen");
        assert_eq!(picked.entity_num, 10);

        // Healthy bot low on ammo skips medpacks and routes to ammo cabinet within 640u.
        let dry = SustainNeed {
            origin: Vec3::ZERO,
            health: 100,
            max_health: 100,
            ammo_low: true,
            wants_better_weapon: false,
            in_combat: false,
        };
        let picked_ammo = select_sustain_pickup(&dry, &pickups).expect("ammo cabinet chosen");
        assert_eq!(picked_ammo.entity_num, 12);

        // Far dropped medpack alone (> 200u) is never chased.
        let far_only = select_sustain_pickup(&injured, &pickups[1..2]);
        assert!(far_only.is_none());
    }

    #[test]
    fn voice_macro_limiter_scales_with_bot_count_and_parses_human_requests() {
        let mut limiter = VoiceChatLimiter::new();
        assert_eq!(VoiceChatLimiter::bot_count_scale(4), 1);
        assert_eq!(VoiceChatLimiter::bot_count_scale(64), 16);

        // First callout succeeds.
        let cmd = limiter.try_emit(1, BotTeam::Allies, 64, VoiceMacro::NeedMedic, 10_000, false);
        assert_eq!(cmd, Some("vsay_team Medic"));

        // Another bot on the same team is throttled under 64-bot scaling (team_cd = 40_000 ms).
        let blocked = limiter.try_emit(2, BotTeam::Allies, 64, VoiceMacro::CoverMe, 25_000, false);
        assert!(blocked.is_none());

        // Urgent dynamite warning breaks through once half the team cooldown elapses (20_000 ms).
        let urgent = limiter.try_emit(
            3,
            BotTeam::Allies,
            64,
            VoiceMacro::DisarmDynamite,
            31_000,
            true,
        );
        assert_eq!(urgent, Some("vsay_team DisarmDynamite"));

        // Human team chat parsing for class switches and support calls.
        let req = parse_human_chat_request("we need engi for the bridge", 0, Vec3::ZERO)
            .expect("parsed class change");
        assert_eq!(
            req,
            HumanSquadRequest::ClassChange {
                requester_client_num: 0,
                requested_class: BotClass::Engineer,
            }
        );
        let action = evaluate_human_request_response(BotClass::Soldier, Vec3::ZERO, &req, true)
            .expect("soldier agrees to switch");
        assert_eq!(
            action,
            HumanRequestAction::QueueClassSwitch {
                target_class: BotClass::Engineer,
                ack_macro: VoiceMacro::Affirmative,
            }
        );
    }

    #[test]
    fn fireteam_accepts_invite_follows_formation_and_disbands_on_human_disconnect() {
        let mut manager = ExpandedFireteamManager::new();
        let ft_id = manager
            .create_fireteam(EntityTeam::Allies, 0, false)
            .expect("human creates fireteam");

        let mut bot1 = BotFireteamState::default();
        let mut bot2 = BotFireteamState::default();

        // Enemy bot is declined.
        let mut enemy_bot = BotFireteamState::default();
        assert_eq!(
            enemy_bot.accept_invite(&mut manager, ft_id, 5, BotTeam::Axis, 1_000),
            FireteamInviteDecision::DeclinedWrongTeam
        );

        // Two friendly bots accept.
        assert_eq!(
            bot1.accept_invite(&mut manager, ft_id, 1, BotTeam::Allies, 1_000),
            FireteamInviteDecision::Accepted { fireteam_id: ft_id }
        );
        assert_eq!(
            bot2.accept_invite(&mut manager, ft_id, 2, BotTeam::Allies, 1_000),
            FireteamInviteDecision::Accepted { fireteam_id: ft_id }
        );

        // Staggered formation places bot1 and bot2 behind the leader on opposite flanks.
        let leader_pos = Vec3::new(500.0, 200.0, 0.0);
        let dir1 = bot1
            .evaluate_order(&manager, 1, leader_pos, 0.0, 2_000)
            .expect("bot1 follows");
        let dir2 = bot2
            .evaluate_order(&manager, 2, leader_pos, 0.0, 2_000)
            .expect("bot2 follows");
        assert!(dir1.target_pos.x < leader_pos.x);
        assert!(dir2.target_pos.x < leader_pos.x);
        assert!(dir1.target_pos.y < leader_pos.y);
        assert!(dir2.target_pos.y > leader_pos.y);

        // Leader issues HoldPosition order.
        let hold_pt = Vec3::new(800.0, 200.0, 0.0);
        bot1.issue_order(
            FireteamOrder::HoldPosition { position: hold_pt },
            3_000,
            DEFAULT_FIRETEAM_ORDER_DURATION_MS,
        );
        let hold_dir = bot1
            .evaluate_order(&manager, 1, leader_pos, 0.0, 4_000)
            .expect("bot1 holds");
        assert!(hold_dir.hold_at_target);
        assert_eq!(hold_dir.target_pos, hold_pt);

        // Human leader disconnects -> bots leave and disband the fireteam cleanly.
        manager.leave_fireteam(0);
        let is_human = |slot: i32| slot == 0;
        let s1 = bot1.sync_membership(&mut manager, 1, is_human);
        assert_eq!(
            s1,
            FireteamSyncStatus::LeftLeaderDisconnected { fireteam_id: ft_id }
        );
        let s2 = bot2.sync_membership(&mut manager, 2, is_human);
        assert_eq!(
            s2,
            FireteamSyncStatus::LeftAndDisbanded { fireteam_id: ft_id }
        );
        assert!(manager.get(ft_id).is_none());
    }
}
