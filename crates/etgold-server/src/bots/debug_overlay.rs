//! Admin/dev-gated server-side bot debug & authoring overlay publisher (#226).
//!
//! 100% pure Rust (Bevy-free) and strictly in native **id Tech 3 right-handed Z-up**
//! (`glam::Vec3`) Quake units.
//!
//! Key invariants:
//! - **Zero overhead when disabled**: when no authorized ETGold client has subscribed,
//!   [`BotDebugPublisher::publish_due_snapshots`] returns immediately without scanning the navmesh,
//!   goals, routes, or bots, and allocates nothing.
//! - **Strict client gating**: Classic / non-ETGold clients (`is_etgold_client == false`) and
//!   unauthorized clients are always rejected and never receive `bdbg` commands.
//! - **Hard bounds**: every exported primitive list is culled to the admin's inspection radius,
//!   prioritized nearest-first, and clamped to the wire caps in [`etgold_net::bot_debug`].

mod author_actions;
mod collect;
#[cfg(test)]
mod tests;

use std::collections::BTreeMap;

use etgold_bsp::EgwNavMesh;
use etgold_net::bot_debug::{
    BotDebugClientRequest, BotDebugLayers, DebugLosRay, DebugRouteEdge, encode_server_commands,
    sanitize_radius,
};
use glam::Vec3;

pub use author_actions::apply_goal_author_action;
pub use collect::collect_debug_snapshot;

use super::BotRuntime;
use super::classic_modes::ClassicMapGoals;
use super::path::DynamicNavState;
use super::scheduler::TeamBlackboard;

/// Default interval (ms) between debug snapshots pushed to one subscribed admin client (~6.6 Hz).
pub const DEFAULT_DEBUG_PUBLISH_INTERVAL_MS: i32 = 150;
/// Minimum permitted publish interval (ms) to cap per-admin bandwidth (20 Hz max).
pub const MIN_DEBUG_PUBLISH_INTERVAL_MS: i32 = 50;
/// Maximum permitted publish interval (ms) (0.5 Hz min).
pub const MAX_DEBUG_PUBLISH_INTERVAL_MS: i32 = 2_000;
/// Maximum simultaneous subscribed admin clients to prevent server-side fanout spikes.
pub const MAX_DEBUG_SUBSCRIBERS: usize = 8;

/// Authorization inputs evaluated before accepting a client's bot debug subscription or authoring
/// command.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BotDebugAuthContext {
    /// `true` iff the client advertised valid ETGold capabilities (`client.etgold_info.is_some()`).
    pub is_etgold_client: bool,
    /// `true` when the client slot is a server-hosted bot (never eligible).
    pub is_bot: bool,
    /// `true` when `sv_cheats != 0`.
    pub sv_cheats: bool,
    /// `true` when the client holds referee/admin privileges or local loopback dev access.
    pub is_admin_or_dev: bool,
}

impl BotDebugAuthContext {
    /// Returns `Ok(())` iff this client is allowed to receive native ETGold bot debug snapshots
    /// and execute interactive goal authoring commands.
    pub const fn authorize(self) -> Result<(), &'static str> {
        if self.is_bot || !self.is_etgold_client {
            return Err("bot debug overlay requires a native ETGold client");
        }
        if !self.sv_cheats && !self.is_admin_or_dev {
            return Err("bot debug overlay requires sv_cheats 1 or admin/dev privileges");
        }
        Ok(())
    }
}

/// Live per-bot observation supplied by the server host when exporting a debug snapshot.
#[derive(Debug, Clone, Default)]
pub struct BotDebugBotInput {
    /// Server client slot index.
    pub slot: usize,
    /// Current world origin in Z-up Quake units.
    pub origin: Vec3,
    /// Current health points.
    pub health: i32,
    /// Optional exact stalled timer (ms); when `None`, falls back to [`BotLocomotionState::is_stalled`].
    pub stalled_ms: Option<u32>,
    /// Number of currently perceived hostile targets.
    pub perceived_targets: usize,
    /// Optional perception LOS rays (Z-up) evaluated for this bot during the last perception tick.
    pub los_rays: Vec<DebugLosRay>,
}

/// Inspecting admin's live camera pose in native id Tech 3 Z-up space.
#[derive(Debug, Clone, Copy, Default)]
pub struct BotDebugCamera {
    /// Camera / eye position in Z-up Quake units.
    pub origin: Vec3,
    /// Normalized forward aim direction in Z-up space.
    pub forward: Vec3,
}

/// Read-only view of server bot/nav/goal state passed into [`BotDebugPublisher`].
pub struct BotDebugWorldView<'a> {
    /// Current server simulation time in milliseconds.
    pub server_time_ms: i32,
    /// Loaded `ENAV1` navigation mesh, if any.
    pub navmesh: Option<&'a EgwNavMesh>,
    /// Active runtime dynamic navmesh gate state.
    pub dynamic_nav: &'a DynamicNavState,
    /// Active classic MapGoals & `RouteTable`, if any.
    pub classic_goals: Option<&'a ClassicMapGoals>,
    /// Team coordination blackboard storing live `InProgress` / `InUse` counts.
    pub blackboard: &'a TeamBlackboard,
    /// Unified bot runtime owning agents and job labels.
    pub runtime: &'a BotRuntime,
    /// Live per-bot physics/perception telemetry observations.
    pub bot_inputs: &'a [BotDebugBotInput],
    /// Optional extra weighted route edges supplied directly by the caller.
    pub extra_route_edges: &'a [DebugRouteEdge],
}

/// Active subscription entry for one authorized ETGold admin client.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BotDebugSubscriber {
    /// Server client slot index.
    pub client_num: usize,
    /// Enabled overlay layer bitmask (always non-empty while stored).
    pub layers: BotDebugLayers,
    /// Optional selected bot slot for detailed A* path + LOS ray inspection.
    pub selected_bot: Option<u16>,
    /// Inspection cull radius around the admin camera in Quake units.
    pub inspect_radius: f32,
    /// Server timestamp (ms) of the last published snapshot.
    pub last_sent_ms: i32,
    /// Next monotonically increasing snapshot sequence number.
    pub next_seq: u32,
}

/// Server-side manager tracking authorized ETGold debug overlay subscribers and publishing
/// bounded Z-up [`etgold_net::bot_debug::BotDebugSnapshot`]s.
///
/// When [`Self::has_active_subscribers`] is `false` (normal gameplay), all publish paths are
/// strictly zero-work early returns.
#[derive(Debug, Clone)]
pub struct BotDebugPublisher {
    subscribers: BTreeMap<usize, BotDebugSubscriber>,
    publish_interval_ms: i32,
}

impl Default for BotDebugPublisher {
    fn default() -> Self {
        Self::new()
    }
}

impl BotDebugPublisher {
    /// Create a fresh publisher with zero subscribers and default 150 ms cadence.
    #[must_use]
    pub fn new() -> Self {
        Self {
            subscribers: BTreeMap::new(),
            publish_interval_ms: DEFAULT_DEBUG_PUBLISH_INTERVAL_MS,
        }
    }

    /// Returns `true` iff at least one authorized ETGold client currently has debug layers active.
    #[inline]
    #[must_use]
    pub fn has_active_subscribers(&self) -> bool {
        !self.subscribers.is_empty()
    }

    /// Read-only access to one subscriber's configuration.
    #[inline]
    #[must_use]
    pub fn subscriber(&self, client_num: usize) -> Option<&BotDebugSubscriber> {
        self.subscribers.get(&client_num)
    }

    /// Remove a subscriber when they disconnect or disable debug layers.
    pub fn unsubscribe(&mut self, client_num: usize) {
        self.subscribers.remove(&client_num);
    }

    /// Clear all subscribers (e.g. on server shutdown or full reset).
    pub fn clear(&mut self) {
        self.subscribers.clear();
    }

    /// Remove any subscribers that lost authorization (e.g. if `sv_cheats` was turned off).
    pub fn prune_unauthorized(&mut self, mut is_authorized: impl FnMut(usize) -> bool) {
        if self.subscribers.is_empty() {
            return;
        }
        self.subscribers.retain(|&slot, _| is_authorized(slot));
    }

    /// Subscribe, update, or unsubscribe `client_num` after verifying [`BotDebugAuthContext`].
    pub fn set_subscription(
        &mut self,
        client_num: usize,
        auth: BotDebugAuthContext,
        layers: BotDebugLayers,
        selected_bot: Option<u16>,
        radius: f32,
    ) -> Result<(), &'static str> {
        if layers.is_empty() {
            self.subscribers.remove(&client_num);
            return Ok(());
        }
        auth.authorize()?;
        if !self.subscribers.contains_key(&client_num)
            && self.subscribers.len() >= MAX_DEBUG_SUBSCRIBERS
        {
            return Err("maximum concurrent bot debug subscribers reached");
        }
        let clamped_radius = sanitize_radius(radius);
        self.subscribers
            .entry(client_num)
            .and_modify(|sub| {
                sub.layers = layers;
                sub.selected_bot = selected_bot;
                sub.inspect_radius = clamped_radius;
                // Trigger an immediate refresh on the next publish tick.
                sub.last_sent_ms = i32::MIN / 2;
            })
            .or_insert(BotDebugSubscriber {
                client_num,
                layers,
                selected_bot,
                inspect_radius: clamped_radius,
                last_sent_ms: i32::MIN / 2,
                next_seq: 1,
            });
        Ok(())
    }

    /// Handle a raw `botdebug ...` client command for `client_num`.
    ///
    /// Returns a concise human-readable status message to echo back to the inspecting admin
    /// console, or an error string if rejected.
    pub fn handle_client_command(
        &mut self,
        client_num: usize,
        auth: BotDebugAuthContext,
        raw_cmd: &str,
        camera: BotDebugCamera,
        classic_goals: Option<&mut ClassicMapGoals>,
    ) -> Result<String, String> {
        let req =
            BotDebugClientRequest::parse_client_command(raw_cmd).map_err(|err| err.to_string())?;
        match req {
            BotDebugClientRequest::SetSubscription {
                layers,
                selected_bot,
                radius,
            } => {
                self.set_subscription(client_num, auth, layers, selected_bot, radius)
                    .map_err(str::to_owned)?;
                if layers.is_empty() {
                    Ok("bot debug overlay disabled".to_owned())
                } else {
                    Ok(format!(
                        "bot debug overlay active: layers={} radius={:.0} bot={}",
                        layers.format_names(),
                        sanitize_radius(radius),
                        selected_bot.map_or_else(|| "auto".to_owned(), |s| s.to_string())
                    ))
                }
            }
            BotDebugClientRequest::AuthorGoal(action) => {
                auth.authorize().map_err(str::to_owned)?;
                let goals = classic_goals
                    .ok_or_else(|| "no active ClassicMapGoals on this map".to_owned())?;
                let msg = apply_goal_author_action(&action, camera, goals)?;
                // Force immediate visual refresh for all active subscribers.
                for sub in self.subscribers.values_mut() {
                    sub.last_sent_ms = i32::MIN / 2;
                }
                Ok(msg)
            }
        }
    }

    /// Publish encoded `bdbg` server-command chunks for every subscriber whose publish interval has
    /// elapsed.
    ///
    /// **Zero-overhead fast path**: returns immediately with an empty `Vec` (zero heap allocation,
    /// zero navmesh/goal/bot scans) whenever no authorized client is subscribed.
    pub fn publish_due_snapshots(
        &mut self,
        world: &BotDebugWorldView<'_>,
        mut camera_for_client: impl FnMut(usize) -> Option<BotDebugCamera>,
    ) -> Vec<(usize, Vec<String>)> {
        if self.subscribers.is_empty() {
            return Vec::new();
        }
        let mut out = Vec::new();
        let interval = self.publish_interval_ms;
        for sub in self.subscribers.values_mut() {
            if world.server_time_ms.saturating_sub(sub.last_sent_ms) < interval {
                continue;
            }
            let Some(camera) = camera_for_client(sub.client_num) else {
                continue;
            };
            let seq = sub.next_seq;
            let snapshot = collect_debug_snapshot(world, sub, camera, seq);
            match encode_server_commands(&snapshot) {
                Ok(cmds) if !cmds.is_empty() => {
                    sub.next_seq = sub.next_seq.wrapping_add(1).max(1);
                    sub.last_sent_ms = world.server_time_ms;
                    out.push((sub.client_num, cmds));
                }
                Ok(_) => {}
                Err(err) => {
                    tracing::warn!(
                        client_num = sub.client_num,
                        %err,
                        "failed to encode bot debug snapshot"
                    );
                }
            }
        }
        out
    }
}
