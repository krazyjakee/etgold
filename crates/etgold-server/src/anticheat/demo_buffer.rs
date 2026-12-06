//! Bounded rolling server demo buffer and incident evidence clips.

use std::collections::{HashMap, HashSet, VecDeque};
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread;

use etgold_net::{EntityState, PlayerState};
use serde::{Deserialize, Serialize};

/// Default rolling demo buffer capacity: 3 minutes at 20 Hz (`3600` frames).
pub const DEFAULT_DEMO_BUFFER_FRAMES: usize = 3600;
/// Default hard memory budget for [`RollingDemoBuffer`] (64 MiB).
pub const DEFAULT_DEMO_BUFFER_MAX_BYTES: usize = 64 * 1024 * 1024;
/// Default keyframe interval in [`RollingDemoBuffer`] (20 frames = 1 s at 20 Hz).
pub const DEFAULT_DEMO_KEYFRAME_INTERVAL: usize = 20;

const EVIDENCE_CLIP_MAGIC: &[u8; 4] = b"EGCL";
const EVIDENCE_CLIP_VERSION: u32 = 1;

/// Compact review-only player pose extracted from [`PlayerState`] (~52 B vs ~728 B).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct DemoPlayerPose {
    /// World origin in id Tech 3 Z-up coordinates.
    pub origin: [f32; 3],
    /// Linear velocity in id Tech 3 Z-up coordinates.
    pub velocity: [f32; 3],
    /// View angles `[pitch, yaw, roll]` in degrees.
    pub viewangles: [f32; 3],
    /// Movement flags (`PMF_*`).
    pub pm_flags: i32,
    /// Entity flags (`EF_*`).
    pub e_flags: i32,
    /// Client slot index.
    pub client_num: i16,
    /// Active weapon ID.
    pub weapon: i16,
    /// Weapon state (`WEAPON_*`).
    pub weaponstate: i16,
    /// Eye height above origin.
    pub viewheight: i16,
}

impl DemoPlayerPose {
    /// Extract a compact review pose from a full [`PlayerState`].
    #[must_use]
    pub fn from_player_state(ps: &PlayerState) -> Self {
        Self {
            origin: ps.origin.to_array(),
            velocity: ps.velocity.to_array(),
            viewangles: ps.viewangles.to_array(),
            pm_flags: ps.pm_flags,
            e_flags: ps.e_flags,
            client_num: clamp_i16(ps.client_num),
            weapon: clamp_i16(ps.weapon),
            weaponstate: clamp_i16(ps.weaponstate),
            viewheight: clamp_i16(ps.viewheight),
        }
    }
}

/// Compact review-only entity pose extracted from [`EntityState`] (~40 B vs ~296 B).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct DemoEntityPose {
    /// World position in id Tech 3 Z-up coordinates (`pos.tr_base`).
    pub origin: [f32; 3],
    /// World angles (`apos.tr_base`).
    pub angles: [f32; 3],
    /// Entity flags (`EF_*`).
    pub e_flags: i32,
    /// Entity slot number.
    pub number: i16,
    /// Entity type (`entityType_t`).
    pub e_type: i16,
    /// Active weapon ID.
    pub weapon: i16,
    /// Associated client number.
    pub client_num: i16,
    /// Single-shot entity event ID.
    pub event: i16,
}

impl DemoEntityPose {
    /// Extract a compact review pose from a full [`EntityState`].
    #[must_use]
    pub fn from_entity_state(es: &EntityState) -> Self {
        Self {
            origin: es.pos.tr_base.to_array(),
            angles: es.apos.tr_base.to_array(),
            e_flags: es.e_flags,
            number: clamp_i16(es.number),
            e_type: clamp_i16(es.e_type),
            weapon: clamp_i16(es.weapon),
            client_num: clamp_i16(es.client_num),
            event: clamp_i16(es.event),
        }
    }
}

/// Compact, immutable demo frame stored in [`RollingDemoBuffer`] and shared via [`Arc`] inside
/// [`EvidenceClip`].
///
/// Keyframes (`is_keyframe == true`) store all active poses; delta frames (`is_keyframe == false`)
/// store only poses that changed since the previous frame plus removed IDs.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ServerDemoFrame {
    /// Server simulation time (ms).
    pub server_time_ms: i32,
    /// `true` for full keyframes, `false` for delta frames against the previous tick.
    pub is_keyframe: bool,
    /// Active (keyframe) or changed (delta) player poses at this tick.
    pub players: Vec<DemoPlayerPose>,
    /// Player `client_num`s removed since the previous frame (delta frames only).
    pub removed_players: Vec<i16>,
    /// Active (keyframe) or changed (delta) entity poses at this tick.
    pub entities: Vec<DemoEntityPose>,
    /// Entity `number`s removed since the previous frame (delta frames only).
    pub removed_entities: Vec<i16>,
}

impl ServerDemoFrame {
    /// Estimated heap + inline byte footprint of this frame for hard budget enforcement.
    #[must_use]
    pub fn estimated_bytes(&self) -> usize {
        std::mem::size_of::<Self>()
            + self.players.capacity() * std::mem::size_of::<DemoPlayerPose>()
            + self.removed_players.capacity() * std::mem::size_of::<i16>()
            + self.entities.capacity() * std::mem::size_of::<DemoEntityPose>()
            + self.removed_entities.capacity() * std::mem::size_of::<i16>()
    }

    fn shrink_to_fit(&mut self) {
        self.players.shrink_to_fit();
        self.removed_players.shrink_to_fit();
        self.entities.shrink_to_fit();
        self.removed_entities.shrink_to_fit();
    }
}

mod arc_vec_serde {
    use std::sync::Arc;

    use serde::ser::SerializeSeq;
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    pub fn serialize<S, T>(items: &[Arc<T>], serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
        T: Serialize,
    {
        let mut seq = serializer.serialize_seq(Some(items.len()))?;
        for item in items {
            seq.serialize_element(item.as_ref())?;
        }
        seq.end()
    }

    pub fn deserialize<'de, D, T>(deserializer: D) -> Result<Vec<Arc<T>>, D::Error>
    where
        D: Deserializer<'de>,
        T: Deserialize<'de>,
    {
        let raw = Vec::<T>::deserialize(deserializer)?;
        Ok(raw.into_iter().map(Arc::new).collect())
    }
}

/// Immutable incident clip sliced out of [`RollingDemoBuffer`] on player report or admin flag.
///
/// Frames are shared via [`Arc`] so capturing or retaining clips never deep-clones frame payloads.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EvidenceClip {
    /// Monotonic clip identifier.
    pub clip_id: u64,
    /// Subject player slot number.
    pub subject_client: i32,
    /// Map name when the clip was captured.
    pub map_name: String,
    /// Human-readable reason (report text or suspicion summary).
    pub reason: String,
    /// First server timestamp in the clip.
    pub start_time_ms: i32,
    /// Last server timestamp in the clip.
    pub end_time_ms: i32,
    /// Shared immutable server frames covering the incident window (starting at a keyframe when
    /// available in the rolling buffer).
    #[serde(with = "arc_vec_serde")]
    pub frames: Vec<Arc<ServerDemoFrame>>,
}

impl EvidenceClip {
    /// Estimated byte footprint of the frames referenced by this clip.
    #[must_use]
    pub fn estimated_bytes(&self) -> usize {
        self.frames.iter().map(|f| f.estimated_bytes()).sum()
    }

    /// Reconstruct the complete player and entity pose sets at `frame_index` by applying keyframes
    /// and delta frames from the start of the clip.
    #[must_use]
    pub fn reconstruct_frame_at(
        &self,
        frame_index: usize,
    ) -> Option<(Vec<DemoPlayerPose>, Vec<DemoEntityPose>)> {
        if frame_index >= self.frames.len() {
            return None;
        }
        let mut players: HashMap<i16, DemoPlayerPose> = HashMap::new();
        let mut entities: HashMap<i16, DemoEntityPose> = HashMap::new();
        for frame in &self.frames[..=frame_index] {
            if frame.is_keyframe {
                players.clear();
                entities.clear();
            } else {
                for id in &frame.removed_players {
                    players.remove(id);
                }
                for id in &frame.removed_entities {
                    entities.remove(id);
                }
            }
            for &p in &frame.players {
                players.insert(p.client_num, p);
            }
            for &e in &frame.entities {
                entities.insert(e.number, e);
            }
        }
        let mut out_players: Vec<DemoPlayerPose> = players.into_values().collect();
        out_players.sort_by_key(|p| p.client_num);
        let mut out_entities: Vec<DemoEntityPose> = entities.into_values().collect();
        out_entities.sort_by_key(|e| e.number);
        Some((out_players, out_entities))
    }

    /// Atomically serialize this evidence clip to `path` using a compact binary format.
    pub fn write_to_path(&self, path: &Path) -> io::Result<()> {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)?;
        }
        let mut bytes = Vec::with_capacity(256 + self.frames.len() * 64);
        bytes.extend_from_slice(EVIDENCE_CLIP_MAGIC);
        bytes.extend_from_slice(&EVIDENCE_CLIP_VERSION.to_le_bytes());
        bytes.extend_from_slice(&self.clip_id.to_le_bytes());
        bytes.extend_from_slice(&self.subject_client.to_le_bytes());
        bytes.extend_from_slice(&self.start_time_ms.to_le_bytes());
        bytes.extend_from_slice(&self.end_time_ms.to_le_bytes());
        write_len_str(&mut bytes, &self.map_name);
        write_len_str(&mut bytes, &self.reason);
        bytes.extend_from_slice(&(self.frames.len() as u32).to_le_bytes());
        for frame in &self.frames {
            encode_demo_frame(&mut bytes, frame);
        }

        let tmp_path = temp_sibling_path(path);
        let write_result = (|| -> io::Result<()> {
            let mut file = fs::File::create(&tmp_path)?;
            file.write_all(&bytes)?;
            file.sync_all()?;
            fs::rename(&tmp_path, path)?;
            Ok(())
        })();
        if write_result.is_err() {
            let _ = fs::remove_file(&tmp_path);
        }
        write_result
    }

    /// Spawn a background worker thread that flushes this clip to `path` without blocking the
    /// server simulation tick. Only the lightweight [`Arc`] handles are cloned.
    #[must_use]
    pub fn flush_to_path_async(&self, path: PathBuf) -> thread::JoinHandle<io::Result<()>> {
        let clip_handle = self.clone();
        thread::spawn(move || clip_handle.write_to_path(&path))
    }
}

fn encode_demo_frame(bytes: &mut Vec<u8>, frame: &ServerDemoFrame) {
    bytes.extend_from_slice(&frame.server_time_ms.to_le_bytes());
    bytes.push(u8::from(frame.is_keyframe));
    bytes.extend_from_slice(&(frame.players.len() as u32).to_le_bytes());
    for p in &frame.players {
        write_f32_3(bytes, p.origin);
        write_f32_3(bytes, p.velocity);
        write_f32_3(bytes, p.viewangles);
        bytes.extend_from_slice(&p.pm_flags.to_le_bytes());
        bytes.extend_from_slice(&p.e_flags.to_le_bytes());
        bytes.extend_from_slice(&p.client_num.to_le_bytes());
        bytes.extend_from_slice(&p.weapon.to_le_bytes());
        bytes.extend_from_slice(&p.weaponstate.to_le_bytes());
        bytes.extend_from_slice(&p.viewheight.to_le_bytes());
    }
    bytes.extend_from_slice(&(frame.removed_players.len() as u32).to_le_bytes());
    for &id in &frame.removed_players {
        bytes.extend_from_slice(&id.to_le_bytes());
    }
    bytes.extend_from_slice(&(frame.entities.len() as u32).to_le_bytes());
    for e in &frame.entities {
        write_f32_3(bytes, e.origin);
        write_f32_3(bytes, e.angles);
        bytes.extend_from_slice(&e.e_flags.to_le_bytes());
        bytes.extend_from_slice(&e.number.to_le_bytes());
        bytes.extend_from_slice(&e.e_type.to_le_bytes());
        bytes.extend_from_slice(&e.weapon.to_le_bytes());
        bytes.extend_from_slice(&e.client_num.to_le_bytes());
        bytes.extend_from_slice(&e.event.to_le_bytes());
    }
    bytes.extend_from_slice(&(frame.removed_entities.len() as u32).to_le_bytes());
    for &id in &frame.removed_entities {
        bytes.extend_from_slice(&id.to_le_bytes());
    }
}

/// Bounded rolling server demo buffer retaining compact keyframe + delta-compressed frames under a
/// hard byte budget.
#[derive(Debug)]
pub struct RollingDemoBuffer {
    frames: VecDeque<Arc<ServerDemoFrame>>,
    max_frames: usize,
    max_bytes: usize,
    current_bytes: usize,
    keyframe_interval: usize,
    frames_since_keyframe: usize,
    last_players: HashMap<i16, DemoPlayerPose>,
    last_entities: HashMap<i16, DemoEntityPose>,
    seen_players: HashSet<i16>,
    seen_entities: HashSet<i16>,
    enabled: bool,
    next_clip_id: u64,
}

impl Default for RollingDemoBuffer {
    fn default() -> Self {
        Self::new(DEFAULT_DEMO_BUFFER_FRAMES)
    }
}

impl RollingDemoBuffer {
    /// Create a new bounded [`RollingDemoBuffer`] with the default 64 MiB byte budget.
    #[must_use]
    pub fn new(max_frames: usize) -> Self {
        Self::with_limits(max_frames, DEFAULT_DEMO_BUFFER_MAX_BYTES)
    }

    /// Create a new bounded [`RollingDemoBuffer`] with explicit frame and byte limits.
    #[must_use]
    pub fn with_limits(max_frames: usize, max_bytes: usize) -> Self {
        let cap = max_frames.clamp(1, 14_400);
        let byte_cap = max_bytes.max(1024);
        Self {
            frames: VecDeque::with_capacity(cap.min(256)),
            max_frames: cap,
            max_bytes: byte_cap,
            current_bytes: 0,
            keyframe_interval: DEFAULT_DEMO_KEYFRAME_INTERVAL,
            frames_since_keyframe: 0,
            last_players: HashMap::new(),
            last_entities: HashMap::new(),
            seen_players: HashSet::new(),
            seen_entities: HashSet::new(),
            enabled: true,
            next_clip_id: 1,
        }
    }

    /// Enable or pause rolling demo recording (e.g. from a server cvar).
    pub fn set_enabled(&mut self, enabled: bool) {
        self.enabled = enabled;
    }

    /// Returns `true` if rolling demo recording is currently enabled.
    #[must_use]
    pub const fn is_enabled(&self) -> bool {
        self.enabled
    }

    /// Configured hard byte budget for buffered frames.
    #[must_use]
    pub const fn max_bytes(&self) -> usize {
        self.max_bytes
    }

    /// Current estimated bytes retained in the rolling ring buffer.
    #[must_use]
    pub const fn current_bytes(&self) -> usize {
        self.current_bytes
    }

    /// Adjust the hard byte budget at runtime, immediately evicting oldest frames if over budget.
    pub fn set_max_bytes(&mut self, max_bytes: usize) {
        self.max_bytes = max_bytes.max(1024);
        while self.current_bytes > self.max_bytes {
            if let Some(evicted) = self.frames.pop_front() {
                self.current_bytes = self.current_bytes.saturating_sub(evicted.estimated_bytes());
            } else {
                self.current_bytes = 0;
                break;
            }
        }
    }

    /// Clear all buffered frames and delta baselines (call on map change to prevent cross-map clip
    /// contamination). Preserves monotonic clip IDs.
    pub fn clear(&mut self) {
        self.frames.clear();
        self.current_bytes = 0;
        self.frames_since_keyframe = 0;
        self.last_players.clear();
        self.last_entities.clear();
        self.seen_players.clear();
        self.seen_entities.clear();
    }

    /// Record a tick directly from borrowed [`PlayerState`] and [`EntityState`] slices without
    /// cloning raw network structs.
    pub fn record_snapshot(
        &mut self,
        server_time_ms: i32,
        players: &[PlayerState],
        entities: &[EntityState],
    ) {
        self.record_snapshot_iter(server_time_ms, players.iter(), entities.iter());
    }

    /// Record a tick from arbitrary borrowed [`PlayerState`] and [`EntityState`] iterators.
    pub fn record_snapshot_iter<'a, P, E>(&mut self, server_time_ms: i32, players: P, entities: E)
    where
        P: IntoIterator<Item = &'a PlayerState>,
        E: IntoIterator<Item = &'a EntityState>,
    {
        if !self.enabled {
            return;
        }
        let is_keyframe =
            self.frames.is_empty() || self.frames_since_keyframe >= self.keyframe_interval;

        if is_keyframe {
            self.last_players.clear();
            self.last_entities.clear();
            let mut kf_players = Vec::new();
            for ps in players {
                let pose = DemoPlayerPose::from_player_state(ps);
                self.last_players.insert(pose.client_num, pose);
                kf_players.push(pose);
            }
            let mut kf_entities = Vec::new();
            for es in entities {
                let pose = DemoEntityPose::from_entity_state(es);
                self.last_entities.insert(pose.number, pose);
                kf_entities.push(pose);
            }
            self.frames_since_keyframe = 1;
            self.push_frame_internal(ServerDemoFrame {
                server_time_ms,
                is_keyframe: true,
                players: kf_players,
                removed_players: Vec::new(),
                entities: kf_entities,
                removed_entities: Vec::new(),
            });
            return;
        }

        self.seen_players.clear();
        let mut delta_players = Vec::new();
        for ps in players {
            let pose = DemoPlayerPose::from_player_state(ps);
            self.seen_players.insert(pose.client_num);
            if self.last_players.get(&pose.client_num) != Some(&pose) {
                self.last_players.insert(pose.client_num, pose);
                delta_players.push(pose);
            }
        }
        let mut removed_players = Vec::new();
        let seen_players = &self.seen_players;
        self.last_players.retain(|&id, _| {
            if seen_players.contains(&id) {
                true
            } else {
                removed_players.push(id);
                false
            }
        });

        self.seen_entities.clear();
        let mut delta_entities = Vec::new();
        for es in entities {
            let pose = DemoEntityPose::from_entity_state(es);
            self.seen_entities.insert(pose.number);
            if self.last_entities.get(&pose.number) != Some(&pose) {
                self.last_entities.insert(pose.number, pose);
                delta_entities.push(pose);
            }
        }
        let mut removed_entities = Vec::new();
        let seen_entities = &self.seen_entities;
        self.last_entities.retain(|&id, _| {
            if seen_entities.contains(&id) {
                true
            } else {
                removed_entities.push(id);
                false
            }
        });

        self.frames_since_keyframe = self.frames_since_keyframe.saturating_add(1);
        self.push_frame_internal(ServerDemoFrame {
            server_time_ms,
            is_keyframe: false,
            players: delta_players,
            removed_players,
            entities: delta_entities,
            removed_entities,
        });
    }

    /// Append a pre-built compact [`ServerDemoFrame`], evicting oldest frames when over frame or
    /// byte budget.
    pub fn push_frame(&mut self, frame: ServerDemoFrame) {
        if !self.enabled {
            return;
        }
        if frame.is_keyframe {
            self.frames_since_keyframe = 1;
        } else {
            self.frames_since_keyframe = self.frames_since_keyframe.saturating_add(1);
        }
        self.push_frame_internal(frame);
    }

    fn push_frame_internal(&mut self, mut frame: ServerDemoFrame) {
        frame.shrink_to_fit();
        let frame_bytes = frame.estimated_bytes();
        if frame_bytes > self.max_bytes {
            return;
        }
        while self.frames.len() >= self.max_frames
            || self.current_bytes.saturating_add(frame_bytes) > self.max_bytes
        {
            if let Some(evicted) = self.frames.pop_front() {
                self.current_bytes = self.current_bytes.saturating_sub(evicted.estimated_bytes());
            } else {
                self.current_bytes = 0;
                break;
            }
        }
        self.current_bytes = self.current_bytes.saturating_add(frame_bytes);
        self.frames.push_back(Arc::new(frame));
    }

    /// Number of buffered frames currently retained.
    #[must_use]
    pub fn len(&self) -> usize {
        self.frames.len()
    }

    /// Returns `true` if no frames are currently buffered.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.frames.is_empty()
    }

    /// Slice an immutable [`Arc`]-backed [`EvidenceClip`] covering the last `window_ms` of buffered
    /// frames (expanding back to the nearest preceding keyframe so delta frames remain decodable).
    #[must_use]
    pub fn capture_clip(
        &mut self,
        subject_client: i32,
        map_name: impl Into<String>,
        reason: impl Into<String>,
        window_ms: i32,
    ) -> EvidenceClip {
        let end_time = self.frames.back().map_or(0, |f| f.server_time_ms);
        let cutoff = end_time.saturating_sub(window_ms.max(0));

        let first_in_window = self
            .frames
            .iter()
            .position(|f| f.server_time_ms >= cutoff)
            .unwrap_or(self.frames.len());
        let start_idx = if first_in_window < self.frames.len() {
            (0..=first_in_window)
                .rev()
                .find(|&idx| self.frames[idx].is_keyframe)
                .unwrap_or(first_in_window)
        } else {
            self.frames.len()
        };

        let frames: Vec<Arc<ServerDemoFrame>> =
            self.frames.iter().skip(start_idx).map(Arc::clone).collect();
        let start_time = frames.first().map_or(end_time, |f| f.server_time_ms);
        let clip_id = self.next_clip_id;
        self.next_clip_id = self.next_clip_id.wrapping_add(1);

        EvidenceClip {
            clip_id,
            subject_client,
            map_name: map_name.into(),
            reason: reason.into(),
            start_time_ms: start_time,
            end_time_ms: end_time,
            frames,
        }
    }
}

fn clamp_i16(v: i32) -> i16 {
    v.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16
}

fn write_len_str(out: &mut Vec<u8>, s: &str) {
    let mut end = s.len().min(u16::MAX as usize);
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    let bytes = &s.as_bytes()[..end];
    let len = bytes.len() as u16;
    out.extend_from_slice(&len.to_le_bytes());
    out.extend_from_slice(bytes);
}

fn write_f32_3(out: &mut Vec<u8>, v: [f32; 3]) {
    for c in v {
        out.extend_from_slice(&c.to_le_bytes());
    }
}

fn temp_sibling_path(path: &Path) -> PathBuf {
    let file_name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "clip".to_owned());
    let pid = std::process::id();
    path.with_file_name(format!("{file_name}.tmp.{pid}"))
}
