use std::net::SocketAddr;
use std::time::Instant;

use etgold_net::{
    DownloadMessage, EntityState, EtGoldServerMode, InlineAreaMask, MAX_BATCH_SIZE, NetError,
    PlayerState, ProtocolProfile, SNAPFLAG_NOT_ACTIVE, Snapshot,
};
use etgold_physics::{CollisionWorld, MAX_MAP_AREA_BYTES, PERS_TEAM};
use glam::Vec3;

use super::engine_bridge::ServerState;
use super::{DEFAULT_NATIVE_VIEW_DISTANCE, MAX_SNAPSHOT_ENTITIES};
use crate::anticheat::DemoPlayerPose;
use crate::client::{ClientSlotState, ServerClient};
use crate::config::NATIVE_MAX_CLIENTS;
use crate::game_abi::{
    SVF_BROADCAST, SVF_CLIENTMASK, SVF_NOCLIENT, SVF_NOTSINGLECLIENT, SVF_SINGLECLIENT,
    SnapshotEntityEntry, cluster_areas_visible_in_pvs, collect_box_cluster_areas,
};
use crate::interest::{
    AssembledSnapshotEntities, DEFAULT_MTU_PAYLOAD_LIMIT, DEFAULT_MTU_TRAILER_RESERVE,
    DynamicMtuBudget, EntityTeam, ObserverChaseCamera, ObserverView, TrackedEntity,
    evaluate_observer_with_dynamic_mtu_raw_into,
};
use crate::pure::{ClientDownload, MAX_DOWNLOAD_WINDOW};

struct SyncMutPtr<T>(*mut T);

impl<T> Clone for SyncMutPtr<T> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<T> Copy for SyncMutPtr<T> {}

impl<T> SyncMutPtr<T> {
    #[inline]
    unsafe fn add(self, count: usize) -> *mut T {
        // SAFETY: Caller guarantees `count` is in-bounds of the backing slice.
        unsafe { self.0.add(count) }
    }
}

// SAFETY: Workers only dereference strictly disjoint element indices partitioned atomically by
// `InterestEngine::par_for_each_with_writer`, and `T: Send` permits exclusive mutable access on
// any worker thread.
unsafe impl<T: Send> Sync for SyncMutPtr<T> {}

/// Per-tick precomputed BSP leaf `(cluster, area)` slice inside `DedicatedServer::pvs_leaves_scratch`
/// so `send_client_messages_with_entries` computes `box_leafnums` once per entity instead of once
/// per `(client, entity)`.
#[derive(Debug, Clone, Copy)]
pub(super) struct EntryPvsCache {
    start: u32,
    len: u32,
    point_fallback: bool,
}

pub(super) type SnapshotDebugInfo = (
    i32,
    i32,
    i32,
    i16,
    i16,
    Vec3,
    usize,
    i32,
    i32,
    i32,
    i32,
    i32,
);

pub(super) struct ReadyClient {
    slot_idx: usize,
    client_state: ClientSlotState,
    profile: ProtocolProfile,
    outgoing_seq: i32,
    reliable_seq: i32,
    dl_msg: Option<DownloadMessage>,
    ps: Option<PlayerState>,
}

pub(super) struct ClassicPvsJob {
    rc_idx: usize,
    slot_idx: usize,
    client_state: ClientSlotState,
    profile: ProtocolProfile,
    outgoing_seq: i32,
    reliable_seq: i32,
    ps: Option<PlayerState>,
    visible_entities: Vec<EntityState>,
    visible_enemies: Vec<i32>,
    snapshot: Option<Snapshot>,
}

pub(super) struct TxWorkItem {
    slot_idx: usize,
    dl_msg: Option<DownloadMessage>,
    snap: Option<Snapshot>,
    tx_dgram: Vec<u8>,
    addr: SocketAddr,
    res: Result<(), NetError>,
    debug_info: Option<SnapshotDebugInfo>,
    has_more_fragments: bool,
    encoded: bool,
}

pub(super) struct NativeTxJob {
    slot_idx: usize,
    client_state: ClientSlotState,
    profile: ProtocolProfile,
    outgoing_seq: i32,
    reliable_seq: i32,
    obs_idx: Option<usize>,
    ps: Option<PlayerState>,
    dl_msg: Option<DownloadMessage>,
    assembled: AssembledSnapshotEntities,
    sparse_delays: Vec<(i32, i32)>,
    tx_dgram: Vec<u8>,
    addr: SocketAddr,
    res: Result<(), NetError>,
    debug_info: Option<SnapshotDebugInfo>,
    has_more_fragments: bool,
    encoded: bool,
}

impl super::DedicatedServer {
    fn collect_demo_player_poses(&mut self) {
        self.demo_players_scratch.clear();
        for client in self.state.clients.iter().flatten() {
            if client.state == ClientSlotState::Active {
                let cid = client.client_num as i32;
                let pose = if let Some(ps) = self.hosts.active().client_player_state_ref(cid) {
                    DemoPlayerPose::from_player_state(ps)
                } else {
                    let owned = self.hosts.active().client_player_state(cid);
                    DemoPlayerPose::from_player_state(&owned)
                };
                self.demo_players_scratch.push(pose);
            }
        }
    }

    pub(super) fn record_demo_frame(&mut self, snapshot_entries: &[SnapshotEntityEntry]) {
        if !self.demo_buffer.is_enabled() || self.state.active_client_count() == 0 {
            return;
        }
        self.collect_demo_player_poses();
        self.demo_buffer.record_snapshot_poses_iter(
            self.state.level_time_ms,
            self.demo_players_scratch.iter().copied(),
            snapshot_entries.iter().map(|entry| &entry.entity),
        );
    }

    pub(super) fn record_demo_frame_from_tracked(&mut self, tracked: &[TrackedEntity]) {
        if !self.demo_buffer.is_enabled() || self.state.active_client_count() == 0 {
            return;
        }
        self.collect_demo_player_poses();
        self.demo_buffer.record_snapshot_poses_iter(
            self.state.level_time_ms,
            self.demo_players_scratch.iter().copied(),
            tracked.iter().map(|entry| &entry.state),
        );
    }

    #[cfg(test)]
    pub(super) fn send_client_messages(&mut self, now: Instant) {
        let has_snapshot_clients = self.state.clients.iter().flatten().any(|c| {
            !c.is_bot
                && matches!(c.state, ClientSlotState::Primed | ClientSlotState::Active)
                && !c.has_unsent_fragments()
        });
        let snapshot_entries = if has_snapshot_clients {
            self.hosts.active().snapshot_entities_with_meta()
        } else {
            Vec::new()
        };
        self.send_client_messages_with_entries(now, &snapshot_entries, None);
    }

    pub(super) fn send_client_messages_with_entries(
        &mut self,
        now: Instant,
        snapshot_entries: &[SnapshotEntityEntry],
        precomputed_tracked: Option<&[TrackedEntity]>,
    ) {
        // Deferred `donedl` gamestates whose fragments drained last frame.
        self.send_requested_gamestates(now);

        // Drain staged paced Netchan fragments first per client rate budget.
        let client_slots = self.state.clients.len();
        for slot_idx in 0..client_slots {
            let needs_poll = self.state.clients[slot_idx].as_ref().is_some_and(|c| {
                !c.is_bot && ServerState::is_live_client_state(c.state) && c.has_unsent_fragments()
            });
            if !needs_poll {
                continue;
            }
            let mut tx_dgram = self.pop_tx_buf();
            let sent_addr = self.state.clients[slot_idx].as_mut().and_then(|client| {
                client
                    .poll_next_fragment_into(now, &mut tx_dgram)
                    .then_some(client.addr)
            });
            if let Some(addr) = sent_addr {
                self.tx_batch.push((tx_dgram, addr));
                if self.tx_batch.len() >= MAX_BATCH_SIZE {
                    self.flush_tx_batch();
                }
            } else {
                self.recycle_tx_buf(tx_dgram);
            }
        }

        // Poll active `.pk3` downloads and gather snapshot-eligible clients into reusable scratch.
        let mut ready_clients = std::mem::take(&mut self.ready_clients_scratch);
        ready_clients.clear();
        let mut snap_ready_indices = std::mem::take(&mut self.snap_ready_indices_scratch);
        snap_ready_indices.clear();
        for slot_idx in 0..client_slots {
            let Some((client_state, profile, outgoing_seq, reliable_seq, dl_msg, streaming)) =
                self.state.clients[slot_idx].as_mut().and_then(|client| {
                    // A deferred gamestate goes first: starting another (possibly fragmented)
                    // message would keep `unsent_fragments` set and starve it.
                    if client.is_bot
                        || !matches!(
                            client.state,
                            ClientSlotState::Primed | ClientSlotState::Active
                        )
                        || client.has_unsent_fragments()
                        || client.gamestate_requested
                    {
                        return None;
                    }
                    if client
                        .download
                        .as_ref()
                        .is_some_and(ClientDownload::is_udp_complete)
                    {
                        client.download = None;
                    }
                    // UDP blocks are streamed by `pump_udp_downloads` (step 5); only one-shot
                    // redirect / error messages go out here. A client receiving UDP blocks gets
                    // no snapshots (`SV_SendClientMessages`).
                    let streaming = client
                        .download
                        .as_ref()
                        .is_some_and(ClientDownload::is_udp_streaming);
                    let dl_msg = if streaming {
                        None
                    } else {
                        client
                            .download
                            .as_mut()
                            .and_then(|dl| dl.next_message_at(now))
                    };
                    Some((
                        client.state,
                        client.profile,
                        client.netchan.outgoing_sequence,
                        client.reliable_sequence,
                        dl_msg,
                        streaming,
                    ))
                })
            else {
                continue;
            };

            let ps = if dl_msg.is_none() && !streaming {
                // Followers (spectator chase cam, limbo) see the followed client's state.
                let ps = self.hosts.active().client_view_state(slot_idx as i32);
                if let Some(client) = self.state.clients[slot_idx].as_mut() {
                    // `PERS_SCORE = 0` in `persEnum_t`.
                    client.score = i32::from(ps.persistant[0]);
                }
                snap_ready_indices.push(ready_clients.len());
                Some(ps)
            } else {
                None
            };

            ready_clients.push(ReadyClient {
                slot_idx,
                client_state,
                profile,
                outgoing_seq,
                reliable_seq,
                dl_msg,
                ps,
            });
        }

        // Emit snapshots for BOTH `Active` and `Primed` clients when no download block is
        // being streamed (`SNAPFLAG_NOT_ACTIVE` for `Primed`):
        // - Native mode fuses `InterestEngine` (precomputed PVS, lazy LOS, dynamic MTU raw-field
        //   packing, zero-copy `snapshot_ring` carry-forward) with `area_mask`, sound routing,
        //   and `write_snapshot_with_raw` datagram encoding into a SINGLE parallel dispatch.
        // - Classic mode preserves exact `SVF_*` / bmodel AABB PVS / `snapshot_callback_ext` /
        //   `MAX_SNAPSHOT_ENTITIES` (256) parity.
        let mut snapshots = std::mem::take(&mut self.snapshots_scratch);
        snapshots.clear();
        let mut native_fused_sent = false;

        if !snap_ready_indices.is_empty() {
            let mut scratch_tracked = None;
            let tracked: &[TrackedEntity] = if let Some(pre) = precomputed_tracked {
                pre
            } else if self.state.mode == EtGoldServerMode::Native {
                let mut buf = std::mem::take(&mut self.tracked_entities_scratch);
                self.hosts.active().tracked_entities_into(&mut buf);
                scratch_tracked.insert(buf).as_slice()
            } else {
                &[]
            };
            // In Native mode `server.rs` skips `snapshot_entities_with_meta()` unless demo
            // recording needs it; fetch lazily only when `tracked` is empty so hosts/tests
            // without `tracked_entities()` still fall back cleanly.
            let lazy_entries;
            let snapshot_entries: &[SnapshotEntityEntry] = if self.state.mode
                == EtGoldServerMode::Native
                && tracked.is_empty()
                && snapshot_entries.is_empty()
            {
                lazy_entries = self.hosts.active().snapshot_entities_with_meta();
                &lazy_entries
            } else {
                snapshot_entries
            };
            let use_interest_engine = self.state.mode == EtGoldServerMode::Native
                && (!tracked.is_empty() || snapshot_entries.is_empty());

            if use_interest_engine {
                native_fused_sent = true;
                let sound_events = self.hosts.active().last_sound_events();
                self.interest_engine.rebuild_grid(tracked);

                let mut observer_views = std::mem::take(&mut self.observer_views_scratch);
                let mut native_jobs = std::mem::take(&mut self.native_tx_jobs_scratch);
                observer_views.clear();

                let view_distance = self
                    .state
                    .config
                    .effective_view_distance(DEFAULT_NATIVE_VIEW_DISTANCE);
                let mut active_native_jobs = 0usize;

                for rc in ready_clients.drain(..) {
                    let slot_idx = rc.slot_idx;
                    let has_snap = rc.ps.is_some();
                    let Some(addr) = self.state.clients[slot_idx].as_ref().and_then(|client| {
                        (matches!(
                            client.state,
                            ClientSlotState::Primed | ClientSlotState::Active
                        ) && (rc.dl_msg.is_some()
                            || has_snap
                            || client.reliable_sent != client.reliable_sequence))
                            .then_some(client.addr)
                    }) else {
                        continue;
                    };

                    let obs_idx = if let Some(ps) = rc.ps.as_ref() {
                        let (eye_origin, chase_camera) = self
                            .hosts
                            .active()
                            .client_observer_eyes(ps, self.state.world.collision());
                        let idx = observer_views.len();
                        observer_views.push(ObserverView {
                            client_num: ps.client_num,
                            eye_origin,
                            chase_camera,
                            velocity: ps.velocity,
                            team: team_from_player_state(ps),
                            view_distance,
                            byte_budget: DEFAULT_MTU_PAYLOAD_LIMIT
                                .saturating_sub(DEFAULT_MTU_TRAILER_RESERVE),
                        });
                        Some(idx)
                    } else {
                        None
                    };

                    let tx_dgram = self.pop_tx_buf();
                    if active_native_jobs < native_jobs.len() {
                        let job = &mut native_jobs[active_native_jobs];
                        job.slot_idx = slot_idx;
                        job.client_state = rc.client_state;
                        job.profile = rc.profile;
                        job.outgoing_seq = rc.outgoing_seq;
                        job.reliable_seq = rc.reliable_seq;
                        job.obs_idx = obs_idx;
                        job.ps = rc.ps;
                        job.dl_msg = rc.dl_msg;
                        job.sparse_delays.clear();
                        job.tx_dgram = tx_dgram;
                        job.addr = addr;
                        job.res = Ok(());
                        job.debug_info = None;
                        job.has_more_fragments = false;
                        job.encoded = false;
                    } else {
                        native_jobs.push(NativeTxJob {
                            slot_idx,
                            client_state: rc.client_state,
                            profile: rc.profile,
                            outgoing_seq: rc.outgoing_seq,
                            reliable_seq: rc.reliable_seq,
                            obs_idx,
                            ps: rc.ps,
                            dl_msg: rc.dl_msg,
                            assembled: AssembledSnapshotEntities::default(),
                            sparse_delays: Vec::new(),
                            tx_dgram,
                            addr,
                            res: Ok(()),
                            debug_info: None,
                            has_more_fragments: false,
                            encoded: false,
                        });
                    }
                    active_native_jobs += 1;
                }

                if active_native_jobs > 0 {
                    debug_assert!(
                        native_jobs[..active_native_jobs]
                            .windows(2)
                            .all(|w| w[0].slot_idx < w[1].slot_idx)
                    );
                    debug_assert!(
                        native_jobs[..active_native_jobs]
                            .iter()
                            .all(|j| j.slot_idx < self.state.clients.len())
                    );

                    let log_heartbeat = self.frame_count.is_multiple_of(20);
                    let level_time_ms = self.state.level_time_ms;
                    let snap_flag_server_bit = self.state.snap_flag_server_bit;
                    let clients_ptr = SyncMutPtr(self.state.clients.as_mut_ptr());
                    let jobs_ptr = SyncMutPtr(native_jobs.as_mut_ptr());
                    let world = self.state.world.collision();
                    let baselines_map = self.state.world.baselines();
                    let flat_baselines = self.state.flat_baselines.as_slice();
                    let flat_baselines_raw = self.state.flat_baselines_raw.as_slice();
                    let obs_views_slice = observer_views.as_slice();
                    let sound_events_slice = sound_events.as_slice();

                    self.interest_engine.run_fused_mtu_and_encode(
                        world,
                        tracked,
                        obs_views_slice,
                        active_native_jobs,
                        8,
                        |job_idx, grid, tick_ctx, entity_raw_fields, scratch| {
                            // SAFETY: `run_fused_mtu_and_encode` partitions
                            // `0..active_native_jobs` into strictly disjoint indices, and every
                            // `native_jobs[i].slot_idx` is strictly ascending and in-bounds of
                            // `self.state.clients`, so each worker gets exclusive access to its
                            // own `NativeTxJob` and `Option<ServerClient>`.
                            let (job, client_slot) = unsafe {
                                let job = &mut *jobs_ptr.add(job_idx);
                                let client_slot = &mut *clients_ptr.add(job.slot_idx);
                                (job, client_slot)
                            };
                            let Some(client) = client_slot.as_mut() else {
                                return;
                            };

                            if let Some(obs_i) = job.obs_idx
                                && let Some(ps) = job.ps.take()
                            {
                                let obs_view = obs_views_slice[obs_i];
                                let max_entities = if matches!(
                                    job.profile,
                                    ProtocolProfile::Et260b | ProtocolProfile::EtLegacy
                                ) {
                                    MAX_SNAPSHOT_ENTITIES
                                } else {
                                    usize::MAX
                                };
                                let recycled_entities = std::mem::take(&mut job.assembled.entities);
                                let recycled_entities_raw =
                                    std::mem::take(&mut job.assembled.entities_raw);
                                let recycled_enemies =
                                    std::mem::take(&mut job.assembled.visible_enemies);
                                let recycled_relevant =
                                    std::mem::take(&mut job.assembled.relevant_entity_nums);

                                {
                                    let (interest_state, old_ref, last_sent_ref) =
                                        client.interest_and_ring_refs();
                                    let budget = DynamicMtuBudget {
                                        old_snap: old_ref.map(|(s, _)| s),
                                        baselines: baselines_map,
                                        profile: job.profile,
                                        remaining_bytes: DEFAULT_MTU_PAYLOAD_LIMIT
                                            .saturating_sub(DEFAULT_MTU_TRAILER_RESERVE)
                                            .saturating_sub(128),
                                        max_entities,
                                    };
                                    job.assembled = evaluate_observer_with_dynamic_mtu_raw_into(
                                        world,
                                        grid,
                                        tracked,
                                        Some(entity_raw_fields),
                                        &obs_view,
                                        Some(obs_i),
                                        interest_state,
                                        &budget,
                                        old_ref.map(|(_, r)| r),
                                        Some(last_sent_ref),
                                        Some(flat_baselines),
                                        Some(flat_baselines_raw),
                                        Some(tick_ctx),
                                        scratch,
                                        recycled_entities,
                                        recycled_entities_raw,
                                        recycled_enemies,
                                        recycled_relevant,
                                    );
                                }

                                client.routed_sounds.clear();
                                for ev in sound_events_slice {
                                    client.routed_sounds.push(
                                        job.assembled
                                            .route_sound_origin(ev.vehicle_entity_num, ev.origin),
                                    );
                                }
                                if job.profile == ProtocolProfile::EtGoldNative {
                                    client
                                        .interest_state
                                        .collect_sparse_interp_delays(&mut job.sparse_delays);
                                } else {
                                    job.sparse_delays.clear();
                                }

                                let area_mask = compute_observer_area_mask(
                                    world,
                                    ps.origin,
                                    obs_view.eye_origin,
                                    obs_view.chase_camera,
                                );
                                let mut snap_flags = snap_flag_server_bit;
                                if job.client_state == ClientSlotState::Primed {
                                    snap_flags |= SNAPFLAG_NOT_ACTIVE;
                                }
                                let snap_entities = std::mem::take(&mut job.assembled.entities);
                                let snap_raw = std::mem::take(&mut job.assembled.entities_raw);
                                let snap = Snapshot {
                                    server_time: level_time_ms,
                                    message_num: job.outgoing_seq,
                                    delta_num: -1,
                                    snap_flags,
                                    area_mask,
                                    player_state: ps,
                                    entities: snap_entities,
                                    server_command_num: job.reliable_seq,
                                    valid: true,
                                };
                                if log_heartbeat {
                                    job.debug_info = Some((
                                        snap.player_state.command_time,
                                        snap.player_state.pm_type,
                                        snap.player_state.pm_flags,
                                        snap.player_state.stats[0],
                                        snap.player_state.persistant[3],
                                        snap.player_state.origin,
                                        snap.entities.len(),
                                        client.last_raw_usercmd_time,
                                        client.netchan.outgoing_sequence,
                                        client.delta_message,
                                        client.reliable_sequence,
                                        client.reliable_acknowledge,
                                    ));
                                }
                                match client.build_paced_outbound_datagram_with_raw_into(
                                    scratch.snapshot_writer(),
                                    job.dl_msg.as_ref(),
                                    Some((snap, snap_raw)),
                                    flat_baselines,
                                    flat_baselines_raw,
                                    now,
                                    &mut job.tx_dgram,
                                ) {
                                    Ok((evicted_ents, evicted_raw)) => {
                                        job.assembled.entities = evicted_ents;
                                        job.assembled.entities_raw = evicted_raw;
                                        client.interest_state.last_sent_snapshot_seq =
                                            Some(job.outgoing_seq);
                                        job.has_more_fragments = client.has_unsent_fragments();
                                        job.res = Ok(());
                                    }
                                    Err(err) => {
                                        job.res = Err(err);
                                    }
                                }
                                job.encoded = true;
                            } else {
                                job.res = client.build_paced_outbound_datagram_into(
                                    scratch.snapshot_writer(),
                                    None,
                                    job.dl_msg.as_ref(),
                                    None,
                                    flat_baselines,
                                    now,
                                    &mut job.tx_dgram,
                                );
                                job.has_more_fragments = client.has_unsent_fragments();
                                job.encoded = true;
                            }
                        },
                    );

                    for job in &mut native_jobs[..active_native_jobs] {
                        if job.obs_idx.is_some() {
                            if let Some(client) = self.state.clients[job.slot_idx].as_ref() {
                                self.suspicion.update_visible_enemies(
                                    job.slot_idx as i32,
                                    client.interest_state.visible_enemies(),
                                    self.state.level_time_ms,
                                );
                            }
                            self.hosts.active_mut().set_client_sparse_interp_delays(
                                job.slot_idx as i32,
                                &job.sparse_delays,
                            );
                        }
                        let tx_dgram = std::mem::take(&mut job.tx_dgram);
                        let debug_info = job.debug_info.take();
                        let res = std::mem::replace(&mut job.res, Ok(()));
                        job.dl_msg = None;
                        job.ps = None;
                        if !job.encoded {
                            self.recycle_tx_buf(tx_dgram);
                            continue;
                        }
                        match res {
                            Ok(()) => {
                                if let Some((
                                    cmd_time,
                                    pm_type,
                                    pm_flags,
                                    health,
                                    team,
                                    origin,
                                    ents,
                                    last_ucmd,
                                    out_seq,
                                    delta_msg,
                                    rel_seq,
                                    rel_ack,
                                )) = debug_info
                                {
                                    tracing::debug!(
                                        client_num = job.slot_idx,
                                        level_time = self.state.level_time_ms,
                                        cmd_time,
                                        pm_type,
                                        pm_flags,
                                        health,
                                        team,
                                        origin = ?origin.to_array(),
                                        last_ucmd,
                                        out_seq,
                                        delta_msg,
                                        rel_seq,
                                        rel_ack,
                                        ents,
                                        fragmented = job.has_more_fragments,
                                        "snapshot heartbeat"
                                    );
                                }
                                self.tx_batch.push((tx_dgram, job.addr));
                                if self.tx_batch.len() >= MAX_BATCH_SIZE {
                                    self.flush_tx_batch();
                                }
                            }
                            Err(err) => {
                                self.recycle_tx_buf(tx_dgram);
                                tracing::warn!(
                                    client_num = job.slot_idx,
                                    addr = %job.addr,
                                    %err,
                                    "failed to build outbound snapshot datagram"
                                );
                            }
                        }
                    }
                }

                self.observer_views_scratch = observer_views;
                self.native_tx_jobs_scratch = native_jobs;
            } else {
                snapshots.resize_with(ready_clients.len(), || None);
                let mut player_teams = [EntityTeam::Neutral; NATIVE_MAX_CLIENTS];
                for slot_idx in 0..client_slots.min(NATIVE_MAX_CLIENTS) {
                    if self.state.clients[slot_idx]
                        .as_ref()
                        .is_some_and(|c| c.state == ClientSlotState::Active)
                    {
                        let cid = slot_idx as i32;
                        let owned;
                        let other_ps =
                            if let Some(ps) = self.hosts.active().client_player_state_ref(cid) {
                                ps
                            } else {
                                owned = self.hosts.active().client_player_state(cid);
                                &owned
                            };
                        player_teams[slot_idx] = team_from_player_state(other_ps);
                    }
                }

                // Precompute each entity's BSP `box_leafnums` -> deduplicated `(cluster, area)` pairs
                // once per tick into reusable scratch buffers before iterating clients.
                self.pvs_entries_scratch.clear();
                self.pvs_leaves_scratch.clear();
                self.pvs_entries_scratch.reserve(snapshot_entries.len());
                {
                    let world = self.state.world.collision();
                    for entry in snapshot_entries {
                        if (entry.sv_flags & (SVF_NOCLIENT | SVF_BROADCAST)) != 0 {
                            self.pvs_entries_scratch.push(EntryPvsCache {
                                start: 0,
                                len: 0,
                                point_fallback: false,
                            });
                            continue;
                        }
                        let valid_aabb = entry.absmin.x < entry.absmax.x
                            && entry.absmin.y < entry.absmax.y
                            && entry.absmin.z < entry.absmax.z;
                        if !valid_aabb {
                            self.pvs_entries_scratch.push(EntryPvsCache {
                                start: 0,
                                len: 0,
                                point_fallback: true,
                            });
                            continue;
                        }
                        let start = self.pvs_leaves_scratch.len();
                        collect_box_cluster_areas(
                            world,
                            entry.absmin,
                            entry.absmax,
                            &mut self.pvs_leaves_scratch,
                        );
                        let len = self.pvs_leaves_scratch.len() - start;
                        self.pvs_entries_scratch.push(EntryPvsCache {
                            start: start as u32,
                            len: len as u32,
                            point_fallback: len == 0,
                        });
                    }
                }

                let has_snapshot_callbacks = snapshot_entries.iter().any(|e| e.snapshot_callback);
                if !has_snapshot_callbacks {
                    let mut pvs_jobs = std::mem::take(&mut self.classic_pvs_jobs_scratch);
                    pvs_jobs.clear();
                    for &rc_idx in &snap_ready_indices {
                        let rc = &mut ready_clients[rc_idx];
                        let Some(ps) = rc.ps.take() else {
                            continue;
                        };
                        let (visible_entities, _) =
                            self.state.clients[rc.slot_idx].as_mut().map_or_else(
                                || (Vec::new(), InlineAreaMask::new()),
                                ServerClient::take_reusable_snapshot_buffers,
                            );
                        pvs_jobs.push(ClassicPvsJob {
                            rc_idx,
                            slot_idx: rc.slot_idx,
                            client_state: rc.client_state,
                            profile: rc.profile,
                            outgoing_seq: rc.outgoing_seq,
                            reliable_seq: rc.reliable_seq,
                            ps: Some(ps),
                            visible_entities,
                            visible_enemies: Vec::new(),
                            snapshot: None,
                        });
                    }

                    if !pvs_jobs.is_empty() {
                        let jobs_ptr = SyncMutPtr(pvs_jobs.as_mut_ptr());
                        let world = self.state.world.collision();
                        let pvs_entries = self.pvs_entries_scratch.as_slice();
                        let pvs_leaves = self.pvs_leaves_scratch.as_slice();
                        let level_time_ms = self.state.level_time_ms;
                        let snap_flag_server_bit = self.state.snap_flag_server_bit;

                        self.interest_engine.par_for_each_with_writer(
                            pvs_jobs.len(),
                            8,
                            |job_idx, _writer| {
                                // SAFETY: `par_for_each_with_writer` partitions `0..pvs_jobs.len()`
                                // into strictly disjoint indices, so each worker gets exclusive
                                // mutable access to its own `ClassicPvsJob`.
                                let job = unsafe { &mut *jobs_ptr.add(job_idx) };
                                let Some(ps) = job.ps.take() else {
                                    return;
                                };
                                let view_client_num = ps.client_num;
                                let obs_team = team_from_player_state(&ps);
                                let leaf = world.point_leafnum(ps.origin);
                                let view_cluster = world.leaf_cluster(leaf);
                                let view_area = world.leaf_area(leaf);
                                let area_mask = InlineAreaMask::from_writer(|buf| {
                                    world.write_area_bits(view_area, buf).max(1)
                                });

                                let classic_cap = matches!(
                                    job.profile,
                                    ProtocolProfile::Et260b | ProtocolProfile::EtLegacy
                                );
                                let max_snap_entities = if classic_cap {
                                    MAX_SNAPSHOT_ENTITIES
                                } else {
                                    usize::MAX
                                };
                                let desired_cap = snapshot_entries.len().min(MAX_SNAPSHOT_ENTITIES);
                                if job.visible_entities.capacity() < desired_cap {
                                    job.visible_entities
                                        .reserve(desired_cap - job.visible_entities.len());
                                }
                                job.visible_enemies.clear();

                                for (entry_idx, entry) in snapshot_entries.iter().enumerate() {
                                    if (entry.sv_flags & SVF_NOCLIENT) != 0 {
                                        continue;
                                    }
                                    if entry.entity.number == view_client_num {
                                        continue;
                                    }
                                    if (entry.sv_flags & SVF_SINGLECLIENT) != 0
                                        && entry.single_client != view_client_num
                                    {
                                        continue;
                                    }
                                    if (entry.sv_flags & SVF_NOTSINGLECLIENT) != 0
                                        && entry.single_client == view_client_num
                                    {
                                        continue;
                                    }
                                    if (entry.sv_flags & SVF_CLIENTMASK) != 0 {
                                        let mask = if entry.client_mask != 0 {
                                            entry.client_mask
                                        } else {
                                            u64::from(entry.single_client as u32)
                                        };
                                        if !(0..64).contains(&view_client_num)
                                            || (mask & (1u64 << view_client_num)) == 0
                                        {
                                            continue;
                                        }
                                    }
                                    if (entry.sv_flags & SVF_BROADCAST) == 0
                                        && !entry_visible_in_pvs(
                                            world,
                                            ps.origin,
                                            view_cluster,
                                            view_area,
                                            entry,
                                            pvs_entries[entry_idx],
                                            pvs_leaves,
                                        )
                                    {
                                        continue;
                                    }
                                    if let Ok(ent_slot) = usize::try_from(entry.entity.number)
                                        && ent_slot < NATIVE_MAX_CLIENTS
                                        && obs_team.is_enemy_of(player_teams[ent_slot])
                                    {
                                        job.visible_enemies.push(entry.entity.number);
                                    }
                                    job.visible_entities.push(entry.entity);
                                    if job.visible_entities.len() >= max_snap_entities {
                                        break;
                                    }
                                }

                                let mut snap_flags = snap_flag_server_bit;
                                if job.client_state == ClientSlotState::Primed {
                                    snap_flags |= SNAPFLAG_NOT_ACTIVE;
                                }
                                job.snapshot = Some(Snapshot {
                                    server_time: level_time_ms,
                                    message_num: job.outgoing_seq,
                                    delta_num: -1,
                                    snap_flags,
                                    area_mask,
                                    player_state: ps,
                                    entities: std::mem::take(&mut job.visible_entities),
                                    server_command_num: job.reliable_seq,
                                    valid: true,
                                });
                            },
                        );

                        // Apply suspicion updates sequentially in ascending `slot_idx` order.
                        for job in pvs_jobs.drain(..) {
                            self.suspicion.update_visible_enemies(
                                job.slot_idx as i32,
                                &job.visible_enemies,
                                self.state.level_time_ms,
                            );
                            snapshots[job.rc_idx] = job.snapshot;
                        }
                    }
                    self.classic_pvs_jobs_scratch = pvs_jobs;
                } else {
                    for &rc_idx in &snap_ready_indices {
                        let rc = &mut ready_clients[rc_idx];
                        let Some(ps) = rc.ps.take() else {
                            continue;
                        };
                        let view_client_num = ps.client_num;
                        let obs_team = team_from_player_state(&ps);
                        let (mut visible_entities, _) =
                            self.state.clients[rc.slot_idx].as_mut().map_or_else(
                                || (Vec::new(), InlineAreaMask::new()),
                                ServerClient::take_reusable_snapshot_buffers,
                            );
                        let (view_cluster, view_area, area_mask) = {
                            let world = self.state.world.collision();
                            let leaf = world.point_leafnum(ps.origin);
                            let cluster = world.leaf_cluster(leaf);
                            let area = world.leaf_area(leaf);
                            let area_mask = InlineAreaMask::from_writer(|buf| {
                                world.write_area_bits(area, buf).max(1)
                            });
                            (cluster, area, area_mask)
                        };

                        let classic_cap = matches!(
                            rc.profile,
                            ProtocolProfile::Et260b | ProtocolProfile::EtLegacy
                        );
                        let max_snap_entities = if classic_cap {
                            MAX_SNAPSHOT_ENTITIES
                        } else {
                            usize::MAX
                        };
                        let desired_cap = snapshot_entries.len().min(MAX_SNAPSHOT_ENTITIES);
                        if visible_entities.capacity() < desired_cap {
                            visible_entities.reserve(desired_cap - visible_entities.len());
                        }
                        self.visible_enemies_scratch.clear();
                        for (entry_idx, entry) in snapshot_entries.iter().enumerate() {
                            if (entry.sv_flags & SVF_NOCLIENT) != 0 {
                                continue;
                            }
                            if entry.entity.number == view_client_num {
                                continue;
                            }
                            if (entry.sv_flags & SVF_SINGLECLIENT) != 0
                                && entry.single_client != view_client_num
                            {
                                continue;
                            }
                            if (entry.sv_flags & SVF_NOTSINGLECLIENT) != 0
                                && entry.single_client == view_client_num
                            {
                                continue;
                            }
                            if (entry.sv_flags & SVF_CLIENTMASK) != 0 {
                                let mask = if entry.client_mask != 0 {
                                    entry.client_mask
                                } else {
                                    u64::from(entry.single_client as u32)
                                };
                                if !(0..64).contains(&view_client_num)
                                    || (mask & (1u64 << view_client_num)) == 0
                                {
                                    continue;
                                }
                            }
                            if (entry.sv_flags & SVF_BROADCAST) == 0
                                && !entry_visible_in_pvs(
                                    self.state.world.collision(),
                                    ps.origin,
                                    view_cluster,
                                    view_area,
                                    entry,
                                    self.pvs_entries_scratch[entry_idx],
                                    &self.pvs_leaves_scratch,
                                )
                            {
                                continue;
                            }
                            if entry.snapshot_callback
                                && !self.hosts.active_mut().snapshot_callback_ext(
                                    entry.entity.number,
                                    view_client_num,
                                    rc.slot_idx as i32,
                                    &mut self.state,
                                )
                            {
                                continue;
                            }
                            if let Ok(ent_slot) = usize::try_from(entry.entity.number)
                                && ent_slot < NATIVE_MAX_CLIENTS
                                && obs_team.is_enemy_of(player_teams[ent_slot])
                            {
                                self.visible_enemies_scratch.push(entry.entity.number);
                            }
                            visible_entities.push(entry.entity);
                            if visible_entities.len() >= max_snap_entities {
                                break;
                            }
                        }

                        self.suspicion.update_visible_enemies(
                            rc.slot_idx as i32,
                            &self.visible_enemies_scratch,
                            self.state.level_time_ms,
                        );

                        let mut snap_flags = self.state.snap_flag_server_bit;
                        if rc.client_state == ClientSlotState::Primed {
                            snap_flags |= SNAPFLAG_NOT_ACTIVE;
                        }
                        snapshots[rc_idx] = Some(Snapshot {
                            server_time: self.state.level_time_ms,
                            message_num: rc.outgoing_seq,
                            delta_num: -1,
                            snap_flags,
                            area_mask,
                            player_state: ps,
                            entities: visible_entities,
                            server_command_num: rc.reliable_seq,
                            valid: true,
                        });
                    }
                }
            }
            if let Some(buf) = scratch_tracked {
                self.tracked_entities_scratch = buf;
            }
        }
        self.snap_ready_indices_scratch = snap_ready_indices;

        if !native_fused_sent {
            if snapshots.len() < ready_clients.len() {
                snapshots.resize_with(ready_clients.len(), || None);
            }
            // Encode outbound messages in parallel across the persistent worker pool (each worker
            // reuses its own `MAX_MSGLEN` `MsgWriter` and reads `self.state.flat_baselines`), then
            // submit completed datagrams via batched `UdpTransport::send_batch`.
            let mut tx_jobs = std::mem::take(&mut self.tx_jobs_scratch);
            tx_jobs.clear();
            for (rc, snap) in ready_clients.drain(..).zip(snapshots.drain(..)) {
                let slot_idx = rc.slot_idx;
                let Some(addr) = self.state.clients[slot_idx].as_ref().and_then(|client| {
                    (matches!(
                        client.state,
                        ClientSlotState::Primed | ClientSlotState::Active
                    ) && (rc.dl_msg.is_some()
                        || snap.is_some()
                        || client.reliable_sent != client.reliable_sequence))
                        .then_some(client.addr)
                }) else {
                    continue;
                };
                let tx_dgram = self.pop_tx_buf();
                tx_jobs.push(TxWorkItem {
                    slot_idx,
                    dl_msg: rc.dl_msg,
                    snap,
                    tx_dgram,
                    addr,
                    res: Ok(()),
                    debug_info: None,
                    has_more_fragments: false,
                    encoded: false,
                });
            }

            if !tx_jobs.is_empty() {
                debug_assert!(tx_jobs.windows(2).all(|w| w[0].slot_idx < w[1].slot_idx));
                debug_assert!(
                    tx_jobs
                        .iter()
                        .all(|j| j.slot_idx < self.state.clients.len())
                );

                let log_heartbeat = self.frame_count.is_multiple_of(20);
                let clients_ptr = SyncMutPtr(self.state.clients.as_mut_ptr());
                let jobs_ptr = SyncMutPtr(tx_jobs.as_mut_ptr());
                let flat_baselines = self.state.flat_baselines.as_slice();

                self.interest_engine.par_for_each_with_writer(
                    tx_jobs.len(),
                    8,
                    |job_idx, writer| {
                        // SAFETY: `par_for_each_with_writer` partitions `0..tx_jobs.len()` into
                        // strictly disjoint indices, and every `tx_jobs[i].slot_idx` is strictly
                        // ascending and in-bounds of `self.state.clients`, so each worker gets
                        // exclusive access to its own `TxWorkItem` and `Option<ServerClient>`.
                        let (job, client_slot) = unsafe {
                            let job = &mut *jobs_ptr.add(job_idx);
                            let client_slot = &mut *clients_ptr.add(job.slot_idx);
                            (job, client_slot)
                        };
                        let Some(client) = client_slot.as_mut() else {
                            return;
                        };
                        job.debug_info = if log_heartbeat {
                            job.snap.as_ref().map(|s| {
                                (
                                    s.player_state.command_time,
                                    s.player_state.pm_type,
                                    s.player_state.pm_flags,
                                    s.player_state.stats[0],
                                    s.player_state.persistant[3],
                                    s.player_state.origin,
                                    s.entities.len(),
                                    client.last_raw_usercmd_time,
                                    client.netchan.outgoing_sequence,
                                    client.delta_message,
                                    client.reliable_sequence,
                                    client.reliable_acknowledge,
                                )
                            })
                        } else {
                            None
                        };
                        job.res = client.build_paced_outbound_datagram_into(
                            writer,
                            None,
                            job.dl_msg.as_ref(),
                            job.snap.take(),
                            flat_baselines,
                            now,
                            &mut job.tx_dgram,
                        );
                        job.has_more_fragments = client.has_unsent_fragments();
                        job.encoded = true;
                    },
                );

                for job in tx_jobs.drain(..) {
                    if !job.encoded {
                        self.recycle_tx_buf(job.tx_dgram);
                        continue;
                    }
                    match job.res {
                        Ok(()) => {
                            if let Some((
                                cmd_time,
                                pm_type,
                                pm_flags,
                                health,
                                team,
                                origin,
                                ents,
                                last_ucmd,
                                out_seq,
                                delta_msg,
                                rel_seq,
                                rel_ack,
                            )) = job.debug_info
                            {
                                tracing::debug!(
                                    client_num = job.slot_idx,
                                    level_time = self.state.level_time_ms,
                                    cmd_time,
                                    pm_type,
                                    pm_flags,
                                    health,
                                    team,
                                    origin = ?origin.to_array(),
                                    last_ucmd,
                                    out_seq,
                                    delta_msg,
                                    rel_seq,
                                    rel_ack,
                                    ents,
                                    fragmented = job.has_more_fragments,
                                    "snapshot heartbeat"
                                );
                            }
                            self.tx_batch.push((job.tx_dgram, job.addr));
                            if self.tx_batch.len() >= MAX_BATCH_SIZE {
                                self.flush_tx_batch();
                            }
                        }
                        Err(err) => {
                            self.recycle_tx_buf(job.tx_dgram);
                            tracing::warn!(
                                client_num = job.slot_idx,
                                addr = %job.addr,
                                %err,
                                "failed to build outbound snapshot datagram"
                            );
                        }
                    }
                }
            }
            self.tx_jobs_scratch = tx_jobs;
        }
        ready_clients.clear();
        snapshots.clear();
        self.ready_clients_scratch = ready_clients;
        self.snapshots_scratch = snapshots;

        // 5. Stream UDP `.pk3` blocks.
        self.pump_udp_downloads(now);

        self.flush_tx_batch();
    }

    /// `SV_SendDownloadMessages` rounds: sends one UDP `.pk3` block per downloading client per
    /// round, starting at a rotating slot, until every client's window
    /// ([`MAX_DOWNLOAD_WINDOW`]) is full or the shared `sv_dlRate` budget for this frame is spent.
    /// Each block travels in its own netchan message.
    fn pump_udp_downloads(&mut self, now: Instant) {
        self.download_rate.refill(now, self.state.config.sv_dl_rate);
        let client_slots = self.state.clients.len();
        if client_slots == 0 {
            return;
        }
        let start = self.download_cursor % client_slots;
        self.download_cursor = (start + 1) % client_slots;
        'rounds: for _ in 0..MAX_DOWNLOAD_WINDOW {
            let mut sent_any = false;
            for offset in 0..client_slots {
                if !self.download_rate.has_allowance() {
                    break 'rounds;
                }
                let slot_idx = (start + offset) % client_slots;
                let Some(msg) = self.state.clients[slot_idx].as_mut().and_then(|client| {
                    if client.is_bot
                        || !matches!(
                            client.state,
                            ClientSlotState::Primed | ClientSlotState::Active
                        )
                        || client.has_unsent_fragments()
                    {
                        return None;
                    }
                    client
                        .download
                        .as_mut()
                        .filter(|dl| dl.is_udp_streaming())?
                        .next_message_at(now)
                }) else {
                    continue;
                };
                let mut tx_dgram = self.pop_tx_buf();
                let Some(client) = self.state.clients[slot_idx].as_mut() else {
                    self.recycle_tx_buf(tx_dgram);
                    continue;
                };
                let addr = client.addr;
                match client.build_paced_outbound_datagram_into(
                    &mut self.msg_writer,
                    None,
                    Some(&msg),
                    None,
                    &self.state.flat_baselines,
                    now,
                    &mut tx_dgram,
                ) {
                    Ok(()) => {
                        self.download_rate.spend(tx_dgram.len());
                        sent_any = true;
                        self.tx_batch.push((tx_dgram, addr));
                        if self.tx_batch.len() >= MAX_BATCH_SIZE {
                            self.flush_tx_batch();
                        }
                    }
                    Err(err) => {
                        self.recycle_tx_buf(tx_dgram);
                        tracing::warn!(
                            client_num = slot_idx,
                            %addr,
                            %err,
                            "failed to build outbound download datagram"
                        );
                    }
                }
            }
            if !sent_any {
                break;
            }
        }
    }
}
/// Evaluate BSP leaf-cluster PVS and area-portal visibility across an entity's precomputed
/// `(cluster, area)` pairs, falling back to `in_pvs(view_origin, entity.pos.tr_base)` for point
/// entities or empty leaf lists.
fn entry_visible_in_pvs(
    world: &dyn CollisionWorld,
    view_origin: Vec3,
    view_cluster: i32,
    view_area: i32,
    entry: &SnapshotEntityEntry,
    cached: EntryPvsCache,
    leaves_scratch: &[(i32, i32)],
) -> bool {
    if cached.point_fallback {
        if world.num_clusters() == 0 && view_area < 0 {
            return true;
        }
        return world.in_pvs(view_origin, entry.entity.pos.tr_base);
    }
    let start = cached.start as usize;
    let end = start + cached.len as usize;
    let view_pvs = world.cluster_pvs(view_cluster);
    cluster_areas_visible_in_pvs(
        world,
        view_origin,
        view_area,
        view_pvs,
        entry.entity.pos.tr_base,
        &leaves_scratch[start..end],
    )
}

pub(super) fn team_from_player_state(ps: &PlayerState) -> EntityTeam {
    match ps.persistant[PERS_TEAM] {
        1 => EntityTeam::Axis,
        2 => EntityTeam::Allies,
        _ => EntityTeam::Neutral,
    }
}

/// Build the snapshot area-portal occlusion bitmask (`1` = closed, `0` = open) for an observer,
/// keeping any area open if it is connected to the player's primary eye or optional third-person
/// chase camera.
fn compute_observer_area_mask(
    world: &dyn CollisionWorld,
    ps_origin: Vec3,
    eye_origin: Vec3,
    chase_camera: Option<ObserverChaseCamera>,
) -> InlineAreaMask {
    let primary_area = {
        let eye_area = if eye_origin.is_finite() {
            world.leaf_area(world.point_leafnum(eye_origin))
        } else {
            -1
        };
        if eye_area >= 0 {
            eye_area
        } else {
            world.leaf_area(world.point_leafnum(ps_origin))
        }
    };

    InlineAreaMask::from_writer(|buf| {
        let mut len = world.write_area_bits(primary_area, buf).max(1);
        if let Some(chase) = chase_camera {
            for pt in [Some(chase.eye_origin), chase.pivot_origin]
                .into_iter()
                .flatten()
            {
                if !pt.is_finite() {
                    continue;
                }
                let extra_area = world.leaf_area(world.point_leafnum(pt));
                if extra_area >= 0 && extra_area != primary_area {
                    let mut extra_buf = [0u8; MAX_MAP_AREA_BYTES];
                    let extra_len = world.write_area_bits(extra_area, &mut extra_buf).max(1);
                    let merged_len = len.max(extra_len).min(MAX_MAP_AREA_BYTES);
                    if merged_len > len {
                        buf[len..merged_len].fill(0);
                    }
                    if merged_len > extra_len {
                        extra_buf[extra_len..merged_len].fill(0);
                    }
                    for (dst, &src) in buf[..merged_len].iter_mut().zip(&extra_buf[..merged_len]) {
                        *dst &= src;
                    }
                    len = merged_len;
                }
            }
        }
        len
    })
}
