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

use crate::client::ClientEvent;
use crate::demo::{DemoWriter, read_demo_messages};
use crate::error::NetError;
use crate::msg::{MAX_MSGLEN, MsgReader, MsgWriter};
use crate::protocol::{ProtocolProfile, SvcOp};
use crate::server_cmd::{ServerCommandAction, ServerCommandFilter};
use crate::snapshot::{
    Gamestate, ServerEvent, ServerMessage, Snapshot, SnapshotHistory, parse_server_message,
    write_snapshot,
};

/// Default `cl_maxRewindBackups`.
pub const DEFAULT_MAX_REWIND_BACKUPS: usize = 12;
/// Smallest spacing between rewind keyframes (doubles as the demo grows).
pub const MIN_KEYFRAME_INTERVAL_MS: i32 = 5_000;
/// A rewind restores a keyframe this far before the target, so snapshots before the target
/// are available for interpolation (`CL_RewindDemo`: "go back a second before wanted time").
pub const REWIND_LEAD_MS: i32 = 1_000;

/// Reader position and engine state (`clc` / `cl` subset needed to continue parsing).
#[derive(Debug, Clone)]
struct Cursor {
    /// Next record index.
    next: usize,
    history: SnapshotHistory,
    server_command_sequence: i32,
    filter: ServerCommandFilter,
    /// Gamestate with configstring updates applied (`cl.gameState`).
    gamestate: Option<Gamestate>,
    /// Server time of the newest valid snapshot (`cl.snap.serverTime`).
    snap_time: Option<i32>,
    /// Message number of the newest valid snapshot (`cl.snap.messageNum`).
    snap_message_num: i32,
    /// A `disconnect` / fatal command ended the demo.
    finished: bool,
}

impl Cursor {
    fn new() -> Self {
        Self {
            next: 0,
            history: SnapshotHistory::new(),
            server_command_sequence: 0,
            filter: ServerCommandFilter::new(),
            gamestate: None,
            snap_time: None,
            snap_message_num: 0,
            finished: false,
        }
    }

    fn parse(
        &mut self,
        sequence: i32,
        data: &[u8],
        profile: ProtocolProfile,
    ) -> Result<ServerMessage, NetError> {
        let mut reader = MsgReader::new(data);
        parse_server_message(
            &mut reader,
            sequence,
            &mut self.server_command_sequence,
            &mut self.history,
            profile,
        )
    }

    /// `CL_ParseServerMessage` → `CL_GetServerCommand` / `CL_GetSnapshot` routing, mirroring
    /// `NetClient::handle_datagram`.
    fn dispatch(&mut self, events: Vec<ServerEvent>) -> Vec<ClientEvent> {
        let mut out = Vec::with_capacity(events.len());
        for ev in events {
            match ev {
                ServerEvent::Gamestate(gs) => {
                    self.filter.reset(gs.server_command_sequence);
                    self.snap_time = None;
                    self.snap_message_num = 0;
                    self.gamestate = Some(gs.clone());
                    out.push(ClientEvent::Gamestate(gs));
                }
                ServerEvent::ServerCommand { sequence, command } => {
                    match self.filter.process(sequence, &command) {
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
                            if let Some(gs) = &mut self.gamestate {
                                gs.configstrings.insert(index, value);
                            }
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
                    }
                }
                ServerEvent::Download(dl) => out.push(ClientEvent::Download(dl)),
                ServerEvent::Snapshot(snap) => {
                    if snap.valid {
                        self.snap_time = Some(snap.server_time);
                        self.snap_message_num = snap.message_num;
                    }
                    out.push(ClientEvent::Snapshot(snap));
                }
            }
        }
        out
    }

    /// Update cursor state from `events` without allocating a `Vec<ClientEvent>` (used during
    /// initial demo scan and `democlip`).
    fn advance_state(&mut self, events: Vec<ServerEvent>) {
        for ev in events {
            match ev {
                ServerEvent::Gamestate(gs) => {
                    self.filter.reset(gs.server_command_sequence);
                    self.snap_time = None;
                    self.snap_message_num = 0;
                    self.gamestate = Some(gs);
                }
                ServerEvent::ServerCommand { sequence, command } => {
                    match self.filter.process(sequence, &command) {
                        ServerCommandAction::Ignore
                        | ServerCommandAction::Forward { .. }
                        | ServerCommandAction::MapRestart { .. } => {}
                        ServerCommandAction::Configstring { index, value, .. } => {
                            if let Some(gs) = &mut self.gamestate {
                                gs.configstrings.insert(index, value);
                            }
                        }
                        ServerCommandAction::Disconnect(_) | ServerCommandAction::Drop(_) => {
                            self.finished = true;
                            break;
                        }
                    }
                }
                ServerEvent::Download(_) => {}
                ServerEvent::Snapshot(snap) => {
                    if snap.valid {
                        self.snap_time = Some(snap.server_time);
                        self.snap_message_num = snap.message_num;
                    }
                }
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
        if let Some(snap) = self.history.get(self.snap_message_num) {
            out.push(ClientEvent::Snapshot(snap.clone()));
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
    /// Restart from the first record.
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
    /// Server time of the first valid snapshot (`di.firstServerTime`).
    pub first_server_time: i32,
    /// Server time of the last valid snapshot (`di.lastServerTime`).
    pub last_server_time: i32,
    /// Playable records (a corrupt tail is cut off).
    pub messages: usize,
    /// Valid snapshots.
    pub snapshots: usize,
    /// `mapname` from `CS_SERVERINFO`.
    pub map: String,
    /// Recording client slot.
    pub client_num: i32,
    /// `sv_fps` from `CS_SYSTEMINFO`.
    pub sv_fps: i32,
}

impl DemoInfo {
    /// Demo length in milliseconds.
    #[must_use]
    pub fn duration_ms(&self) -> i32 {
        (self.last_server_time - self.first_server_time).max(0)
    }
}

/// `.dm_84` demo player state (`clc.demo` + rewind backups).
#[derive(Debug)]
pub struct DemoReader {
    records: Vec<(i32, Vec<u8>)>,
    profile: ProtocolProfile,
    cursor: Cursor,
    keyframes: Vec<(i32, Cursor)>,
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

    /// Scans `(sequence, message)` records once, collecting [`DemoInfo`] and up to
    /// `max_keyframes` rewind keyframes, then rewinds to the start.
    pub fn from_records(
        mut records: Vec<(i32, Vec<u8>)>,
        profile: ProtocolProfile,
        max_keyframes: usize,
    ) -> Result<Self, NetError> {
        let max_keyframes = max_keyframes.max(2);
        let mut cursor = Cursor::new();
        let mut info = DemoInfo::default();
        let mut keyframes: Vec<(i32, Cursor)> = Vec::new();
        let mut interval = MIN_KEYFRAME_INTERVAL_MS;
        let mut next_keyframe: Option<i32> = None;
        let mut first = None;

        while cursor.next < records.len() && !cursor.finished {
            if let Some(t) = cursor.snap_time
                && cursor.gamestate.is_some()
                && next_keyframe.is_none_or(|n| t >= n)
            {
                keyframes.push((t, cursor.clone()));
                if keyframes.len() > max_keyframes {
                    // Thin out: keep every other keyframe and double the spacing.
                    let mut i = 0;
                    keyframes.retain(|_| {
                        i += 1;
                        i % 2 == 1
                    });
                    interval = interval.saturating_mul(2);
                }
                next_keyframe = keyframes.last().map(|(kt, _)| kt.saturating_add(interval));
            }
            let index = cursor.next;
            let (seq, data) = &records[index];
            cursor.next += 1;
            let msg = match cursor.parse(*seq, data, profile) {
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
                    ServerEvent::Gamestate(gs) => {
                        info.map = gs
                            .server_info()
                            .get("mapname")
                            .unwrap_or_default()
                            .to_owned();
                        info.client_num = gs.client_num;
                        info.sv_fps = gs.sv_fps();
                    }
                    ServerEvent::Snapshot(snap) if snap.valid => {
                        info.snapshots += 1;
                        first.get_or_insert(snap.server_time);
                        info.last_server_time = snap.server_time;
                    }
                    _ => {}
                }
            }
            cursor.advance_state(msg.events);
        }

        let Some(first) = first else {
            return Err(NetError::Protocol("demo has no valid snapshot".to_owned()));
        };
        info.first_server_time = first;
        info.messages = records.len();
        Ok(Self {
            records,
            profile,
            cursor: Cursor::new(),
            keyframes,
            info,
        })
    }

    /// Demo summary.
    #[must_use]
    pub fn info(&self) -> &DemoInfo {
        &self.info
    }

    /// Wire dialect used for parsing.
    #[must_use]
    pub fn profile(&self) -> ProtocolProfile {
        self.profile
    }

    /// Server times of the rewind keyframes.
    #[must_use]
    pub fn keyframe_times(&self) -> Vec<i32> {
        self.keyframes.iter().map(|(t, _)| *t).collect()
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
        self.cursor = Cursor::new();
    }

    /// `CL_ReadDemoMessage`: parses one record. `None` at the end of the demo.
    pub fn read_message(&mut self) -> Result<Option<Vec<ClientEvent>>, NetError> {
        if self.is_finished() {
            return Ok(None);
        }
        let (seq, data) = &self.records[self.cursor.next];
        self.cursor.next += 1;
        let msg = self.cursor.parse(*seq, data, self.profile)?;
        Ok(Some(self.cursor.dispatch(msg.events)))
    }

    /// `CL_DemoRun`: reads until a snapshot newer than `server_time` is buffered (the next
    /// interpolation target), or the demo ends.
    pub fn read_until(&mut self, server_time: i32) -> Result<Vec<ClientEvent>, NetError> {
        let mut out = Vec::new();
        while self.cursor.snap_time.is_none_or(|t| t <= server_time) {
            match self.read_message()? {
                Some(events) => out.extend(events),
                None => break,
            }
        }
        Ok(out)
    }

    /// `CL_DemoSeekMs`: moves to `server_time` (clamped to the demo), returning the events to
    /// apply. A rewind starts with a [`ClientEvent::Gamestate`] (reset the cgame) and the
    /// keyframe's snapshot. Afterwards `snap_server_time() > server_time` unless the demo ended.
    pub fn seek(&mut self, server_time: i32) -> Result<Vec<ClientEvent>, NetError> {
        let target = server_time.clamp(self.info.first_server_time, self.info.last_server_time);
        let current = self
            .cursor
            .gamestate
            .as_ref()
            .and(self.cursor.snap_time)
            .filter(|_| !self.cursor.finished);
        let times = self.keyframe_times();
        let mut out = Vec::new();
        match plan_seek(current, &times, target, REWIND_LEAD_MS) {
            SeekPlan::Forward => {}
            SeekPlan::Keyframe(i) => {
                self.cursor = self.keyframes[i].1.clone();
                out.extend(self.cursor.restore_events());
            }
            SeekPlan::Restart => self.cursor = Cursor::new(),
        }
        out.extend(self.read_until(target)?);
        Ok(out)
    }

    /// `democlip`: a new `.dm_84` holding server times `start..=end` (clamped to the demo).
    pub fn clip(&self, start: i32, end: i32) -> Result<Vec<u8>, NetError> {
        let start = start.max(self.info.first_server_time);
        if end < start || start > self.info.last_server_time {
            return Err(NetError::Command(format!(
                "democlip: range {start}..{end} is outside the demo"
            )));
        }
        let profile = self.profile;
        let mut cursor = self
            .keyframes
            .iter()
            .rev()
            .find(|(t, _)| *t < start)
            .map_or_else(Cursor::new, |(_, c)| c.clone());
        let mut writer = DemoWriter::new(Vec::new());
        let mut first_seq: Option<i32> = None;

        while cursor.next < self.records.len() && !cursor.finished {
            let (seq, data) = &self.records[cursor.next];
            cursor.next += 1;
            let commands_before = cursor.server_command_sequence;
            let msg = cursor.parse(*seq, data, profile)?;
            let snap_time = msg.events.iter().find_map(|ev| match ev {
                ServerEvent::Snapshot(s) if s.valid => Some(s.server_time),
                _ => None,
            });

            match first_seq {
                None => {
                    if snap_time.is_none_or(|t| t < start) {
                        cursor.advance_state(msg.events);
                        continue;
                    }
                    let encoded = encode_uncompressed(&msg, cursor.history.baselines(), profile)?;
                    let ack = msg.reliable_acknowledge;
                    cursor.advance_state(msg.events);
                    let mut gs = cursor
                        .gamestate
                        .clone()
                        .ok_or_else(|| NetError::Protocol("democlip: no gamestate".to_owned()))?;
                    gs.server_command_sequence = commands_before;
                    writer.write_header(&gs, ack, *seq, profile)?;
                    writer.write_message(*seq, &encoded)?;
                    first_seq = Some(*seq);
                }
                Some(first) => {
                    let stale_delta = msg.events.iter().any(|ev| {
                        matches!(ev, ServerEvent::Snapshot(s) if s.delta_num > 0 && s.delta_num < first)
                    });
                    if stale_delta {
                        let encoded =
                            encode_uncompressed(&msg, cursor.history.baselines(), profile)?;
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

/// Re-encodes `msg` with its fresh server commands and an uncompressed copy of its snapshot.
fn encode_uncompressed(
    msg: &ServerMessage,
    baselines: &std::collections::BTreeMap<u16, crate::protocol::EntityState>,
    profile: ProtocolProfile,
) -> Result<Vec<u8>, NetError> {
    let mut w = MsgWriter::new(MAX_MSGLEN);
    w.set_bitstream();
    w.set_strip_high_ascii(profile.strip_high_ascii());
    w.write_long(msg.reliable_acknowledge)?;
    for ev in &msg.events {
        match ev {
            ServerEvent::ServerCommand { sequence, command } => {
                w.write_byte(SvcOp::ServerCommand as u8)?;
                w.write_long(*sequence)?;
                w.write_string(command)?;
            }
            ServerEvent::Snapshot(snap) if snap.valid => {
                let mut full: Snapshot = snap.clone();
                full.delta_num = -1;
                write_snapshot(&mut w, &full, None, baselines, profile)?;
            }
            _ => {}
        }
    }
    w.write_byte(SvcOp::Eof as u8)?;
    if w.is_overflowed() {
        return Err(NetError::BufferOverflow { max: MAX_MSGLEN });
    }
    Ok(w.into_bytes())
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
}
