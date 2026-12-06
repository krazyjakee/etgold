//! `.dm_84` demo playback (`CL_PlayDemo_f`, `CL_ReadDemoMessage`, `CL_DemoFastForward`,
//! `CL_RewindDemo`, `CL_DemoSeekMs` in `src/client/cl_demo.c`, `etlegacy/etlegacy@9a1318e`).
//!
//! [`DemoReader`] feeds the records written by [`crate::DemoWriter`] (or any ET / ET:Legacy
//! client) through [`parse_server_message`] and the engine-side [`ServerCommandFilter`],
//! producing the same [`ClientEvent`]s as [`crate::NetClient::poll`] does for live packets:
//! `Gamestate`, `ServerCommand` (with `bcs` reassembly and configstring tracking), `Snapshot`,
//! `Download` and `Disconnected`.
//!
//! Seeking follows ET:Legacy's rewind backups (`cl_maxRewindBackups`): the demo is scanned once
//! on open, keeping up to `max_keyframes` copies of the reader state (snapshot ring, current
//! configstrings, command sequence). A seek restores the last keyframe at least
//! [`REWIND_LEAD_MS`] before the target, or keeps reading when the target is ahead, then
//! fast-forwards until the newest snapshot passes the target, so the target is always inside
//! the interpolation window `[cl.snap, next snap)`.
//!
//! [`DemoReader::clip`] exports a time range as a new playable `.dm_84` (`democlip`): a
//! gamestate with the configstrings in effect at the start, the first message re-encoded with
//! an uncompressed snapshot, then the original messages (re-encoded when they delta from a
//! snapshot before the clip).

use std::path::Path;

use etgold_cvar::{CmdArgs, InfoString};

use crate::client::ClientEvent;
use crate::demo::{DemoWriter, read_demo_messages};
use crate::error::NetError;
use crate::msg::{MAX_MSGLEN, MsgReader, MsgWriter};
use crate::protocol::{EntityState, ProtocolProfile, SvcOp};
use crate::server_cmd::{ServerCommandAction, ServerCommandFilter};
use crate::snapshot::{
    DLTYPE_WWW, DownloadMessage, Gamestate, SharedServerEvent, SharedServerMessage, Snapshot,
    SnapshotHistory, parse_server_message_shared, resolve_systeminfo_profile, write_download_block,
    write_gamestate, write_snapshot_with_slice,
};
use crate::systeminfo::CS_SYSTEMINFO;

/// Default `cl_maxRewindBackups`.
pub const DEFAULT_MAX_REWIND_BACKUPS: usize = 12;
/// Upper bound for `cl_maxRewindBackups` (each keyframe holds a snapshot ring and gamestate).
pub const MAX_REWIND_BACKUPS: usize = 64;
/// Smallest spacing between rewind keyframes (doubles as the demo grows).
pub const MIN_KEYFRAME_INTERVAL_MS: i32 = 5_000;
/// A rewind restores a keyframe this far before the target, so snapshots before the target
/// are available for interpolation (`CL_RewindDemo`: "go back a second before wanted time").
pub const REWIND_LEAD_MS: i32 = 1_000;
/// Most `bcs0` / `bcs1` fragments of one big configstring carried into a `democlip`.
const MAX_PENDING_BCS: usize = 64;

/// Reader position and engine state (`clc` / `cl` subset needed to continue parsing).
#[derive(Debug, Clone)]
struct Cursor {
    /// Next record index.
    next: usize,
    /// Active wire dialect (tracks `CS_SYSTEMINFO` `etgold_profile` transitions across
    /// gamestates and configstring updates, matching [`crate::NetClient`]).
    profile: ProtocolProfile,
    history: SnapshotHistory,
    server_command_sequence: i32,
    filter: ServerCommandFilter,
    /// Gamestate with configstring updates applied (`cl.gameState`).
    gamestate: Option<Gamestate>,
    /// Server time of the newest valid snapshot (`cl.snap.serverTime`).
    snap_time: Option<i32>,
    /// Server time of the valid snapshot before it (interpolation start, `cl.oldFrame`).
    prev_snap_time: Option<i32>,
    /// Message number of the newest valid snapshot (`cl.snap.messageNum`).
    snap_message_num: i32,
    /// A `disconnect` / fatal command ended the demo.
    finished: bool,
}

impl Cursor {
    fn new(profile: ProtocolProfile) -> Self {
        Self::at(0, profile)
    }

    /// A fresh reader state positioned at record `next` (a segment's gamestate).
    fn at(next: usize, profile: ProtocolProfile) -> Self {
        Self {
            next,
            profile,
            history: SnapshotHistory::new(),
            server_command_sequence: 0,
            filter: ServerCommandFilter::new(),
            gamestate: None,
            snap_time: None,
            prev_snap_time: None,
            snap_message_num: 0,
            finished: false,
        }
    }

    fn parse(&mut self, sequence: i32, data: &[u8]) -> Result<SharedServerMessage, NetError> {
        let mut reader = MsgReader::new(data);
        parse_server_message_shared(
            &mut reader,
            sequence,
            &mut self.server_command_sequence,
            &mut self.history,
            self.profile,
        )
    }

    fn on_gamestate(&mut self, gs: &Gamestate) {
        if gs.configstrings.contains_key(&CS_SYSTEMINFO) {
            self.profile = resolve_systeminfo_profile(self.profile, &gs.system_info());
        }
        self.filter.reset(gs.server_command_sequence);
        self.snap_time = None;
        self.prev_snap_time = None;
        self.snap_message_num = 0;
    }

    fn on_configstring(&mut self, index: u16, value: String) {
        if index == CS_SYSTEMINFO {
            let sys = InfoString::parse(&value);
            self.profile = resolve_systeminfo_profile(self.profile, &sys);
        }
        if let Some(gs) = &mut self.gamestate {
            gs.configstrings.insert(index, value);
        }
    }

    fn on_snapshot(&mut self, snap: &Snapshot) {
        if snap.valid {
            self.prev_snap_time = self.snap_time;
            self.snap_time = Some(snap.server_time);
            self.snap_message_num = snap.message_num;
        }
    }

    /// `CL_ParseServerMessage` → `CL_GetServerCommand` / `CL_GetSnapshot` routing, mirroring
    /// `NetClient::handle_datagram`.
    fn dispatch(&mut self, events: Vec<SharedServerEvent>) -> Vec<ClientEvent> {
        let mut out = Vec::with_capacity(events.len());
        for ev in events {
            match ev {
                SharedServerEvent::Gamestate(gs) => {
                    self.on_gamestate(&gs);
                    self.gamestate = Some(gs.clone());
                    out.push(ClientEvent::Gamestate(gs));
                }
                SharedServerEvent::ServerCommand {
                    sequence, command, ..
                } => match self.filter.process(sequence, &command) {
                    ServerCommandAction::Ignore => {}
                    ServerCommandAction::Forward { command }
                    | ServerCommandAction::MapRestart { command } => {
                        out.push(ClientEvent::ServerCommand { sequence, command });
                    }
                    ServerCommandAction::Configstring {
                        index,
                        value,
                        command,
                    } => {
                        self.on_configstring(index, value);
                        out.push(ClientEvent::ServerCommand { sequence, command });
                    }
                    ServerCommandAction::Disconnect(reason) => {
                        self.finished = true;
                        out.push(ClientEvent::Disconnected(reason));
                        break;
                    }
                    ServerCommandAction::Drop(reason) => {
                        self.finished = true;
                        out.push(ClientEvent::Disconnected(Some(reason)));
                        break;
                    }
                },
                SharedServerEvent::Download(dl) => out.push(ClientEvent::Download(dl)),
                SharedServerEvent::Snapshot(snap) => {
                    self.on_snapshot(&snap);
                    out.push(ClientEvent::Snapshot(snap));
                }
            }
        }
        out
    }

    /// Update cursor state from `events` without allocating a `Vec<ClientEvent>` (used during
    /// initial demo scan and `democlip`).
    fn advance_state(&mut self, events: Vec<SharedServerEvent>) {
        for ev in events {
            match ev {
                SharedServerEvent::Gamestate(gs) => {
                    self.on_gamestate(&gs);
                    self.gamestate = Some(gs);
                }
                SharedServerEvent::ServerCommand {
                    sequence, command, ..
                } => match self.filter.process(sequence, &command) {
                    ServerCommandAction::Ignore
                    | ServerCommandAction::Forward { .. }
                    | ServerCommandAction::MapRestart { .. } => {}
                    ServerCommandAction::Configstring { index, value, .. } => {
                        self.on_configstring(index, value);
                    }
                    ServerCommandAction::Disconnect(_) | ServerCommandAction::Drop(_) => {
                        self.finished = true;
                        break;
                    }
                },
                SharedServerEvent::Download(_) => {}
                SharedServerEvent::Snapshot(snap) => self.on_snapshot(&snap),
            }
        }
    }

    /// Events that rebuild the client from this keyframe: the gamestate with the current
    /// configstrings and the newest snapshot (`cl.snap`).
    fn restore_events(&self) -> Vec<ClientEvent> {
        let mut out = Vec::new();
        if let Some(gs) = &self.gamestate {
            let mut gs = gs.clone();
            gs.server_command_sequence = self.server_command_sequence;
            out.push(ClientEvent::Gamestate(gs));
        }
        if let Some(snap) = self.history.get_arc(self.snap_message_num) {
            out.push(ClientEvent::Snapshot(snap));
        }
        out
    }
}

/// Where a seek starts reading from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SeekPlan {
    /// Keep reading from the current position (`CL_DemoFastForward`).
    Forward,
    /// Restore keyframe `n`, then read forward (`CL_RewindDemo`).
    Keyframe(usize),
    /// Restart from the first record (of the current map).
    Restart,
}

/// Chooses how to reach `target` from the newest snapshot `current` given ascending keyframe
/// times: the last keyframe at or before `target - lead`, unless reading on from the current
/// position is at least as close.
#[must_use]
pub fn plan_seek(current: Option<i32>, keyframes: &[i32], target: i32, lead: i32) -> SeekPlan {
    let best = keyframes
        .iter()
        .rposition(|&t| t <= target.saturating_sub(lead));
    match current {
        Some(cur) if cur <= target => match best {
            Some(i) if keyframes[i] > cur => SeekPlan::Keyframe(i),
            _ => SeekPlan::Forward,
        },
        _ => best.map_or(SeekPlan::Restart, SeekPlan::Keyframe),
    }
}

/// Summary of an opened demo (`demoInfo_t`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DemoInfo {
    /// Server time of the first valid snapshot of the first map (`di.firstServerTime`).
    pub first_server_time: i32,
    /// Latest server time of a valid snapshot of the first map (`di.lastServerTime`); never
    /// below `first_server_time`.
    pub last_server_time: i32,
    /// Playable records (a corrupt tail or records after a `disconnect` are cut off).
    pub messages: usize,
    /// Valid snapshots.
    pub snapshots: usize,
    /// `mapname` from `CS_SERVERINFO` of the first map.
    pub map: String,
    /// Recording client slot.
    pub client_num: i32,
    /// `sv_fps` from `CS_SYSTEMINFO`.
    pub sv_fps: i32,
    /// Timeline segments: one per gamestate (map / `map_restart`) followed by snapshots. Each
    /// segment has its own server time range; see [`DemoReader::current_range`].
    pub segments: usize,
}

impl DemoInfo {
    /// Demo length in milliseconds (of the first map).
    #[must_use]
    pub fn duration_ms(&self) -> i32 {
        span_ms(self.first_server_time, self.last_server_time)
    }
}

/// `last - first` in milliseconds without overflow, clamped to `0..=i32::MAX`.
fn span_ms(first: i32, last: i32) -> i32 {
    i32::try_from((i64::from(last) - i64::from(first)).max(0)).unwrap_or(i32::MAX)
}

/// One gamestate's stretch of the demo (server time restarts at every map change).
#[derive(Debug, Clone, Copy)]
struct Segment {
    /// Record holding the segment's gamestate (`0` for the first segment).
    start_record: usize,
    /// Active wire dialect entering `start_record`.
    start_profile: ProtocolProfile,
    /// Lowest valid snapshot server time.
    first_server_time: i32,
    /// Highest valid snapshot server time.
    last_server_time: i32,
}

/// A rewind backup: the reader state just before a record, at snapshot time `time`.
#[derive(Debug, Clone)]
struct Keyframe {
    segment: usize,
    time: i32,
    cursor: Cursor,
}

/// `.dm_84` demo player state (`clc.demo` + rewind backups).
#[derive(Debug)]
pub struct DemoReader {
    records: Vec<(i32, Vec<u8>)>,
    initial_profile: ProtocolProfile,
    cursor: Cursor,
    keyframes: Vec<Keyframe>,
    segments: Vec<Segment>,
    info: DemoInfo,
}

impl DemoReader {
    /// Reads and scans `path`.
    pub fn open(path: &Path, profile: ProtocolProfile) -> Result<Self, NetError> {
        let bytes = std::fs::read(path)?;
        Self::from_bytes(&bytes, profile)
    }

    /// Scans demo file bytes with [`DEFAULT_MAX_REWIND_BACKUPS`] keyframes.
    pub fn from_bytes(bytes: &[u8], profile: ProtocolProfile) -> Result<Self, NetError> {
        Self::from_records(
            read_demo_messages(bytes),
            profile,
            DEFAULT_MAX_REWIND_BACKUPS,
        )
    }

    /// Wire dialect of the recording server, from the first gamestate's `CS_SERVERINFO`
    /// (`version`, where vanilla 2.60b strips high-ASCII text) and `CS_SYSTEMINFO`
    /// (`etgold_profile=native` selects [`ProtocolProfile::EtGoldNative`]). Defaults to
    /// [`ProtocolProfile::EtLegacy`] when the demo has no readable gamestate.
    #[must_use]
    pub fn detect_profile(records: &[(i32, Vec<u8>)]) -> ProtocolProfile {
        let mut cursor = Cursor::new(ProtocolProfile::EtLegacy);
        for (seq, data) in records.iter().take(8) {
            let Ok(msg) = cursor.parse(*seq, data) else {
                break;
            };
            for ev in &msg.events {
                if let SharedServerEvent::Gamestate(gs) = ev {
                    let server_info = gs.server_info();
                    let base = ProtocolProfile::from_server_version(server_info.get("version"));
                    return if gs.configstrings.contains_key(&CS_SYSTEMINFO) {
                        resolve_systeminfo_profile(base, &gs.system_info())
                    } else {
                        base
                    };
                }
            }
            cursor.advance_state(msg.events);
        }
        ProtocolProfile::default()
    }

    /// Scans `(sequence, message)` records once, collecting [`DemoInfo`], the per-map
    /// timeline segments and up to `max_keyframes` (clamped to `2..=`[`MAX_REWIND_BACKUPS`])
    /// rewind keyframes, then rewinds to the start.
    pub fn from_records(
        mut records: Vec<(i32, Vec<u8>)>,
        profile: ProtocolProfile,
        max_keyframes: usize,
    ) -> Result<Self, NetError> {
        let max_keyframes = max_keyframes.clamp(2, MAX_REWIND_BACKUPS);
        let mut cursor = Cursor::new(profile);
        let mut info = DemoInfo::default();
        let mut keyframes: Vec<Keyframe> = Vec::new();
        let mut segments: Vec<Segment> = Vec::new();
        let mut interval = MIN_KEYFRAME_INTERVAL_MS;
        // `i64` so a snapshot at `i32::MAX` cannot saturate the threshold and capture a
        // keyframe on every record.
        let mut next_keyframe: Option<i64> = None;
        // Gamestate record (and entering wire dialect) that starts the next segment once a
        // valid snapshot follows.
        let mut pending_start: Option<(usize, ProtocolProfile)> = Some((0, profile));

        while cursor.next < records.len() && !cursor.finished {
            // `cursor.snap_time` is only set after a snapshot of the newest segment.
            if let Some(t) = cursor.snap_time
                && cursor.gamestate.is_some()
                && let Some(segment) = segments.len().checked_sub(1)
                && next_keyframe.is_none_or(|n| i64::from(t) >= n)
            {
                keyframes.push(Keyframe {
                    segment,
                    time: t,
                    cursor: cursor.clone(),
                });
                if keyframes.len() > max_keyframes {
                    // Thin out: keep every other keyframe and double the spacing.
                    let mut i = 0;
                    keyframes.retain(|_| {
                        i += 1;
                        i % 2 == 1
                    });
                    interval = interval.saturating_mul(2);
                }
                next_keyframe = Some(i64::from(t) + i64::from(interval));
            }
            let index = cursor.next;
            let profile_before = cursor.profile;
            let (seq, data) = &records[index];
            cursor.next += 1;
            let msg = match cursor.parse(*seq, data) {
                Ok(msg) => msg,
                Err(err) if info.snapshots == 0 => return Err(err),
                Err(err) => {
                    tracing::warn!(%err, record = index, "demo: corrupt message, ending demo here");
                    records.truncate(index);
                    break;
                }
            };
            for ev in &msg.events {
                match ev {
                    SharedServerEvent::Gamestate(gs) => {
                        if segments.is_empty() {
                            info.map = gs
                                .server_info()
                                .get("mapname")
                                .unwrap_or_default()
                                .to_owned();
                            info.client_num = gs.client_num;
                            info.sv_fps = gs.sv_fps();
                        }
                        // A mid-demo gamestate (map change, `map_restart`) restarts the
                        // server time: new segment, fresh keyframe spacing.
                        pending_start = Some(if segments.is_empty() {
                            (0, profile)
                        } else {
                            (index, profile_before)
                        });
                        next_keyframe = None;
                    }
                    SharedServerEvent::Snapshot(snap) if snap.valid => {
                        info.snapshots += 1;
                        let t = snap.server_time;
                        if let Some((start_record, start_profile)) = pending_start.take() {
                            segments.push(Segment {
                                start_record,
                                start_profile,
                                first_server_time: t,
                                last_server_time: t,
                            });
                        } else if let Some(seg) = segments.last_mut() {
                            seg.first_server_time = seg.first_server_time.min(t);
                            seg.last_server_time = seg.last_server_time.max(t);
                        }
                    }
                    _ => {}
                }
            }
            cursor.advance_state(msg.events);
        }
        if cursor.finished {
            // Records after a `disconnect` are never played.
            records.truncate(cursor.next);
        }

        let Some(first) = segments.first() else {
            return Err(NetError::Protocol("demo has no valid snapshot".to_owned()));
        };
        info.first_server_time = first.first_server_time;
        info.last_server_time = first.last_server_time;
        info.messages = records.len();
        info.segments = segments.len();
        Ok(Self {
            records,
            initial_profile: profile,
            cursor: Cursor::new(profile),
            keyframes,
            segments,
            info,
        })
    }

    /// Demo summary.
    #[must_use]
    pub fn info(&self) -> &DemoInfo {
        &self.info
    }

    /// Active wire dialect used for parsing at the current cursor position.
    #[must_use]
    pub fn profile(&self) -> ProtocolProfile {
        self.cursor.profile
    }

    /// Timeline segment (map) the reader is in: `0` until the second gamestate is read.
    #[must_use]
    pub fn current_segment(&self) -> usize {
        self.segments
            .iter()
            .rposition(|s| s.start_record < self.cursor.next)
            .unwrap_or(0)
    }

    /// `(first, last)` valid snapshot server times of `segment` (`first <= last`).
    #[must_use]
    pub fn segment_range(&self, segment: usize) -> Option<(i32, i32)> {
        self.segments.get(segment).map(|s| {
            (
                s.first_server_time,
                s.last_server_time.max(s.first_server_time),
            )
        })
    }

    /// Server time range of the current segment, which [`Self::seek`] clamps to.
    #[must_use]
    pub fn current_range(&self) -> (i32, i32) {
        self.segment_range(self.current_segment()).unwrap_or((
            self.info.first_server_time,
            self.info.last_server_time.max(self.info.first_server_time),
        ))
    }

    /// Server times of the rewind keyframes of the current segment (ascending).
    #[must_use]
    pub fn keyframe_times(&self) -> Vec<i32> {
        let segment = self.current_segment();
        self.keyframes
            .iter()
            .filter(|k| k.segment == segment)
            .map(|k| k.time)
            .collect()
    }

    /// Server time of the newest snapshot read (`cl.snap.serverTime`).
    #[must_use]
    pub fn snap_server_time(&self) -> Option<i32> {
        self.cursor.snap_time
    }

    /// Current gamestate with configstring updates applied.
    #[must_use]
    pub fn gamestate(&self) -> Option<&Gamestate> {
        self.cursor.gamestate.as_ref()
    }

    /// Index of the next record.
    #[must_use]
    pub fn position(&self) -> usize {
        self.cursor.next
    }

    /// All records were read, or the demo ended with a `disconnect`.
    #[must_use]
    pub fn is_finished(&self) -> bool {
        self.cursor.finished || self.cursor.next >= self.records.len()
    }

    /// Back to the first record (`demo` restart).
    pub fn restart(&mut self) {
        self.cursor = Cursor::new(self.initial_profile);
    }

    /// `CL_ReadDemoMessage`: parses one record. `None` at the end of the demo.
    pub fn read_message(&mut self) -> Result<Option<Vec<ClientEvent>>, NetError> {
        if self.is_finished() {
            return Ok(None);
        }
        let (seq, data) = &self.records[self.cursor.next];
        self.cursor.next += 1;
        let msg = self.cursor.parse(*seq, data)?;
        Ok(Some(self.cursor.dispatch(msg.events)))
    }

    /// `CL_DemoRun`: reads until a snapshot newer than `server_time` is buffered (the next
    /// interpolation target), or the demo ends. A mid-demo gamestate (map change) stops the
    /// read at the new segment's first snapshot, because its server time restarted: the
    /// caller should then restart its clock at [`Self::snap_server_time`].
    pub fn read_until(&mut self, server_time: i32) -> Result<Vec<ClientEvent>, NetError> {
        let mut out = Vec::new();
        let mut new_segment = false;
        loop {
            if let Some(t) = self.cursor.snap_time
                && (new_segment || t > server_time)
            {
                break;
            }
            let had_gamestate = self.cursor.gamestate.is_some();
            let Some(events) = self.read_message()? else {
                break;
            };
            if had_gamestate
                && events
                    .iter()
                    .any(|e| matches!(e, ClientEvent::Gamestate(_)))
            {
                new_segment = true;
            }
            out.extend(events);
        }
        Ok(out)
    }

    /// `CL_DemoSeekMs`: moves to `server_time` (clamped to the current segment), returning the
    /// events to apply. A rewind starts with a [`ClientEvent::Gamestate`] (reset the cgame) and
    /// the keyframe's snapshot. Afterwards `snap_server_time() > server_time` unless the demo
    /// or the segment ended (see [`Self::read_until`]). A target inside the current
    /// interpolation window `[previous snapshot, newest snapshot)` reads nothing.
    pub fn seek(&mut self, server_time: i32) -> Result<Vec<ClientEvent>, NetError> {
        let segment = self.current_segment();
        let (first, last) = self.current_range();
        let target = server_time.clamp(first, last);
        let live = self.cursor.gamestate.is_some() && !self.cursor.finished;
        let current = self.cursor.snap_time.filter(|_| live);
        let in_window = live
            && matches!(
                (self.cursor.prev_snap_time, self.cursor.snap_time),
                (Some(prev), Some(snap)) if prev <= target && target < snap
            );
        let (indices, times): (Vec<usize>, Vec<i32>) = self
            .keyframes
            .iter()
            .enumerate()
            .filter(|(_, k)| k.segment == segment)
            .map(|(i, k)| (i, k.time))
            .unzip();
        let plan = if in_window {
            SeekPlan::Forward
        } else {
            plan_seek(current, &times, target, REWIND_LEAD_MS)
        };
        let mut out = Vec::new();
        match plan {
            SeekPlan::Forward => {}
            SeekPlan::Keyframe(i) => {
                self.cursor = self.keyframes[indices[i]].cursor.clone();
                // Only the newest snapshot is restored into the cgame.
                self.cursor.prev_snap_time = None;
                out.extend(self.cursor.restore_events());
            }
            SeekPlan::Restart => {
                let (start, start_profile) = match self.segments.get(segment) {
                    Some(s) => (s.start_record, s.start_profile),
                    None => (0, self.initial_profile),
                };
                self.cursor = Cursor::at(start, start_profile);
            }
        }
        out.extend(self.read_until(target)?);
        Ok(out)
    }

    /// `democlip`: a new `.dm_84` holding server times `start..=end` of the first map
    /// (clamped to it).
    pub fn clip(&self, start: i32, end: i32) -> Result<Vec<u8>, NetError> {
        let start = start.max(self.info.first_server_time);
        if end < start || start > self.info.last_server_time {
            return Err(NetError::Command(format!(
                "democlip: range {start}..{end} is outside the demo"
            )));
        }
        let mut cursor = self
            .keyframes
            .iter()
            .rev()
            // Not inside a `bcs` sequence, so every fragment to replay is seen below.
            .find(|k| k.segment == 0 && k.time < start && !k.cursor.filter.in_big_configstring())
            .map_or_else(|| Cursor::new(self.initial_profile), |k| k.cursor.clone());
        let mut writer = DemoWriter::new(Vec::new());
        let mut first_seq: Option<i32> = None;
        // `bcs0` / `bcs1` fragments of a big configstring still incomplete before the clip;
        // they are replayed in the first clip message so a later `bcs1` / `bcs2` completes.
        let mut pending_bcs: Vec<(i32, String)> = Vec::new();

        while cursor.next < self.records.len() && !cursor.finished {
            let (seq, data) = &self.records[cursor.next];
            cursor.next += 1;
            let had_gamestate = cursor.gamestate.is_some();
            let commands_before = cursor.server_command_sequence;
            let msg_profile = cursor.profile;
            let msg = cursor.parse(*seq, data)?;
            if had_gamestate
                && msg
                    .events
                    .iter()
                    .any(|ev| matches!(ev, SharedServerEvent::Gamestate(_)))
            {
                // The first map ends here; later server times belong to another timeline.
                break;
            }
            let snap_time = msg.events.iter().find_map(|ev| match ev {
                SharedServerEvent::Snapshot(s) if s.valid => Some(s.server_time),
                _ => None,
            });

            match first_seq {
                None => {
                    if snap_time.is_none_or(|t| t < start) {
                        track_bcs(&mut pending_bcs, &msg.events);
                        cursor.advance_state(msg.events);
                        continue;
                    }
                    // Configstrings in effect before this message: its own commands are
                    // re-sent in `encoded` and must not be applied twice.
                    let header_gs = cursor.gamestate.clone();
                    let encoded = encode_uncompressed(
                        &msg,
                        &pending_bcs,
                        cursor.history.baselines(),
                        msg_profile,
                    )?;
                    let ack = msg.reliable_acknowledge;
                    cursor.advance_state(msg.events);
                    let mut gs = header_gs
                        .or_else(|| cursor.gamestate.clone())
                        .ok_or_else(|| NetError::Protocol("democlip: no gamestate".to_owned()))?;
                    // Replayed `bcs` fragments precede the commands already executed.
                    gs.server_command_sequence = match pending_bcs.first() {
                        Some((first_bcs, _)) => commands_before.min(first_bcs.saturating_sub(1)),
                        None => commands_before,
                    };
                    let header_profile = if gs.configstrings.contains_key(&CS_SYSTEMINFO) {
                        resolve_systeminfo_profile(msg_profile, &gs.system_info())
                    } else {
                        msg_profile
                    };
                    writer.write_header(&gs, ack, *seq, header_profile)?;
                    writer.write_message(*seq, &encoded)?;
                    first_seq = Some(*seq);
                }
                Some(first) => {
                    let stale_delta = msg.events.iter().any(|ev| {
                        matches!(
                            ev,
                            SharedServerEvent::Snapshot(s)
                                if s.delta_num > 0 && s.delta_num < first
                        )
                    });
                    if stale_delta {
                        let encoded = encode_uncompressed(
                            &msg,
                            &[],
                            cursor.history.baselines(),
                            msg_profile,
                        )?;
                        writer.write_message(*seq, &encoded)?;
                    } else {
                        writer.write_message(*seq, data)?;
                    }
                    cursor.advance_state(msg.events);
                }
            }
            if snap_time.is_some_and(|t| t >= end) {
                break;
            }
        }

        if first_seq.is_none() {
            return Err(NetError::Command(
                "democlip: no snapshot in range".to_owned(),
            ));
        }
        Ok(writer.finish()?)
    }
}

/// Follows the raw fragments of the big configstring being reassembled (`bcs0` starts,
/// `bcs1` extends, `bcs2` completes; a gamestate resets), as [`ServerCommandFilter`] does.
fn track_bcs(pending: &mut Vec<(i32, String)>, events: &[SharedServerEvent]) {
    for ev in events {
        match ev {
            SharedServerEvent::Gamestate(_) => pending.clear(),
            SharedServerEvent::ServerCommand {
                sequence, command, ..
            } => {
                match CmdArgs::tokenize(command).argv(0) {
                    "bcs0" => {
                        pending.clear();
                        pending.push((*sequence, command.clone()));
                    }
                    "bcs1" if !pending.is_empty() => pending.push((*sequence, command.clone())),
                    "bcs2" => pending.clear(),
                    _ => {}
                }
                if pending.len() > MAX_PENDING_BCS {
                    pending.clear();
                }
            }
            SharedServerEvent::Download(_) | SharedServerEvent::Snapshot(_) => {}
        }
    }
}

/// Re-encodes `msg` with `prefix` server commands, its own server commands, gamestate and
/// download blocks, and an uncompressed copy of its snapshot.
fn encode_uncompressed(
    msg: &SharedServerMessage,
    prefix: &[(i32, String)],
    baselines: &[EntityState],
    profile: ProtocolProfile,
) -> Result<Vec<u8>, NetError> {
    let mut active_profile = profile;
    let mut w = MsgWriter::new(MAX_MSGLEN);
    w.set_bitstream();
    w.set_strip_high_ascii(active_profile.strip_high_ascii());
    w.write_long(msg.reliable_acknowledge)?;
    for (sequence, command) in prefix {
        w.write_byte(SvcOp::ServerCommand as u8)?;
        w.write_long(*sequence)?;
        w.write_string(command)?;
    }
    for ev in &msg.events {
        match ev {
            SharedServerEvent::ServerCommand {
                sequence, command, ..
            } => {
                w.write_byte(SvcOp::ServerCommand as u8)?;
                w.write_long(*sequence)?;
                w.write_string(command)?;
            }
            SharedServerEvent::Gamestate(gs) => {
                if gs.configstrings.contains_key(&CS_SYSTEMINFO) {
                    active_profile = resolve_systeminfo_profile(active_profile, &gs.system_info());
                    w.set_strip_high_ascii(active_profile.strip_high_ascii());
                }
                write_gamestate(&mut w, gs, active_profile)?;
            }
            SharedServerEvent::Download(dl) => write_download(&mut w, dl)?,
            SharedServerEvent::Snapshot(snap) if snap.valid => {
                let mut full: Snapshot = (**snap).clone();
                full.delta_num = -1;
                write_snapshot_with_slice(&mut w, &full, None, baselines, active_profile)?;
            }
            // An unresolvable delta snapshot cannot be re-encoded; the next one is complete.
            SharedServerEvent::Snapshot(_) => {}
        }
    }
    w.write_byte(SvcOp::Eof as u8)?;
    if w.is_overflowed() {
        return Err(NetError::BufferOverflow { max: MAX_MSGLEN });
    }
    Ok(w.into_bytes())
}

/// Writes an `svc_download` message (`SV_WriteDownloadToClient` layouts).
fn write_download(w: &mut MsgWriter, dl: &DownloadMessage) -> Result<(), NetError> {
    match dl {
        DownloadMessage::Block(block) => write_download_block(w, block),
        DownloadMessage::WwwRedirect { url, size, flags } => {
            w.write_byte(SvcOp::Download as u8)?;
            w.write_short(DLTYPE_WWW)?;
            w.write_string(url)?;
            w.write_long(*size)?;
            w.write_long(*flags)
        }
        DownloadMessage::Error(message) => {
            w.write_byte(SvcOp::Download as u8)?;
            w.write_short(0)?;
            w.write_long(-1)?;
            w.write_string(message)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seek_plan_prefers_the_closest_start() {
        let kf = [10_000, 20_000, 30_000];
        // Ahead of the current snapshot with no closer keyframe: keep reading.
        assert_eq!(
            plan_seek(Some(12_000), &kf, 15_000, 1_000),
            SeekPlan::Forward
        );
        // Far ahead: jump to the keyframe past the current position.
        assert_eq!(
            plan_seek(Some(12_000), &kf, 35_000, 1_000),
            SeekPlan::Keyframe(2)
        );
        // Behind: rewind to the last keyframe a second before the target.
        assert_eq!(
            plan_seek(Some(32_000), &kf, 20_500, 1_000),
            SeekPlan::Keyframe(0)
        );
        assert_eq!(
            plan_seek(Some(32_000), &kf, 21_000, 1_000),
            SeekPlan::Keyframe(1)
        );
        // Before every keyframe, or nothing read yet without a keyframe: restart.
        assert_eq!(
            plan_seek(Some(32_000), &kf, 9_500, 1_000),
            SeekPlan::Restart
        );
        assert_eq!(plan_seek(None, &[], 5_000, 1_000), SeekPlan::Restart);
        assert_eq!(plan_seek(None, &kf, 25_000, 1_000), SeekPlan::Keyframe(1));
    }

    #[test]
    fn empty_demo_is_rejected() {
        assert!(DemoReader::from_bytes(&[], ProtocolProfile::EtLegacy).is_err());
        // A gamestate without any snapshot.
        let mut w = DemoWriter::new(Vec::new());
        w.write_header(&Gamestate::default(), 0, 1, ProtocolProfile::EtLegacy)
            .unwrap();
        let bytes = w.finish().unwrap();
        assert!(DemoReader::from_bytes(&bytes, ProtocolProfile::EtLegacy).is_err());
    }

    #[test]
    fn duration_never_overflows() {
        let info = DemoInfo {
            first_server_time: i32::MIN,
            last_server_time: i32::MAX,
            ..DemoInfo::default()
        };
        assert_eq!(info.duration_ms(), i32::MAX);
        let info = DemoInfo {
            first_server_time: 10,
            last_server_time: 5,
            ..DemoInfo::default()
        };
        assert_eq!(info.duration_ms(), 0);
    }

    #[test]
    fn uncompressed_reencoding_keeps_gamestate_and_downloads() {
        let profile = ProtocolProfile::EtLegacy;
        let mut gs = Gamestate::default();
        gs.configstrings
            .insert(0, r"\mapname\oasis\version\ET Legacy v2.83.2".to_owned());
        let msg = SharedServerMessage {
            reliable_acknowledge: 7,
            events: vec![
                SharedServerEvent::Gamestate(gs.clone()),
                SharedServerEvent::Download(DownloadMessage::WwwRedirect {
                    url: "x.pk3".to_owned(),
                    size: 3,
                    flags: 0,
                }),
                SharedServerEvent::Download(DownloadMessage::Error("nope".to_owned())),
            ],
        };
        let prefix = [(gs.server_command_sequence + 1, "bcs0 5 \"ab\"".to_owned())];
        let bytes = encode_uncompressed(&msg, &prefix, &[], profile).unwrap();
        let mut cursor = Cursor::new(profile);
        let parsed = cursor.parse(1, &bytes).unwrap();
        assert_eq!(parsed.reliable_acknowledge, 7);
        assert!(matches!(
            parsed.events.as_slice(),
            [
                SharedServerEvent::ServerCommand { .. },
                SharedServerEvent::Gamestate(_),
                SharedServerEvent::Download(DownloadMessage::WwwRedirect { .. }),
                SharedServerEvent::Download(DownloadMessage::Error(_)),
            ]
        ));
        assert_eq!(
            DemoReader::detect_profile(&[(1, bytes)]),
            ProtocolProfile::EtLegacy
        );
    }

    #[test]
    fn detect_profile_recognizes_etgold_native_from_systeminfo() {
        let mut gs = Gamestate::default();
        gs.configstrings
            .insert(0, r"\mapname\ironvalley\version\ETGold 0.1.0".to_owned());
        gs.configstrings.insert(
            CS_SYSTEMINFO,
            r"\sv_serverid\9\sv_fps\20\etgold_profile\native".to_owned(),
        );
        gs.baselines.insert(
            5000,
            EntityState {
                number: 5000,
                e_type: 1,
                ..EntityState::default()
            },
        );
        let mut w = DemoWriter::new(Vec::new());
        w.write_header(&gs, 0, 10, ProtocolProfile::EtGoldNative)
            .unwrap();
        let records = read_demo_messages(&w.finish().unwrap());
        assert_eq!(
            DemoReader::detect_profile(&records),
            ProtocolProfile::EtGoldNative
        );
    }

    #[test]
    fn bcs_fragments_are_tracked_until_complete() {
        let cmd = |sequence: i32, command: &str| SharedServerEvent::ServerCommand {
            sequence,
            command: command.to_owned(),
            raw: command.as_bytes().to_vec(),
        };
        let mut pending = Vec::new();
        track_bcs(&mut pending, &[cmd(1, "bcs1 3 \"orphan\"")]);
        assert!(pending.is_empty(), "bcs1 without bcs0 is not tracked");
        track_bcs(
            &mut pending,
            &[
                cmd(2, "bcs0 3 \"a\""),
                cmd(3, "print x"),
                cmd(4, "bcs1 3 \"b\""),
            ],
        );
        assert_eq!(
            pending.iter().map(|(s, _)| *s).collect::<Vec<_>>(),
            vec![2, 4]
        );
        track_bcs(&mut pending, &[cmd(5, "bcs2 3 \"c\"")]);
        assert!(pending.is_empty());
        let flood: Vec<SharedServerEvent> = std::iter::once(cmd(6, "bcs0 3 \"a\""))
            .chain((7..200).map(|s| cmd(s, "bcs1 3 \"\"")))
            .collect();
        track_bcs(&mut pending, &flood);
        assert!(pending.len() <= MAX_PENDING_BCS);
    }
}
