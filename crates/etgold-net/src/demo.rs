//! Client demo recording in the ET / ET:Legacy `.dm_84` format (`CL_Record`,
//! `CL_WriteDemoMessage`, `CL_StopRecord_f` in `src/client/cl_demo.c`, and the `cl_autorecord`
//! / `cg_autoAction` naming in `cl_parse.c` / `cgame/cg_main.c`, `etlegacy/etlegacy@9a1318e`).
//!
//! File layout (little-endian):
//!
//! ```text
//! repeat { i32 server message sequence; i32 length; [length] message bytes }
//! i32 -1; i32 -1                          // end marker
//! ```
//!
//! The first record is a synthesised `svc_gamestate` message stamped `sequence - 1`; every
//! later record is a server message exactly as received after Netchan reassembly and XOR
//! descrambling (still Huffman coded, without the 4-byte sequence header). Messages start with
//! the reliable acknowledge `long`, so each record parses with [`crate::parse_server_message`].

use std::fs::File;
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};

use crate::error::NetError;
use crate::msg::{MAX_MSGLEN, MsgWriter};
use crate::protocol::{PROTOCOL_VERSION, ProtocolProfile, SvcOp};
use crate::snapshot::{Gamestate, write_gamestate};

/// Demo file extension stem (`DEMOEXT`).
pub const DEMO_EXT: &str = "dm_";
/// Demo folder under `<fs_game>/`.
pub const DEMO_DIR: &str = "demos";
/// Highest numbered demo (`demo9999`).
pub const MAX_DEMO_NUMBER: u32 = 9999;
/// `cg_autoAction` bit: record a demo each round (`AA_DEMORECORD`).
pub const AA_DEMORECORD: i32 = 0x01;

/// `.dm_84`.
#[must_use]
pub fn demo_extension() -> String {
    format!("{DEMO_EXT}{PROTOCOL_VERSION}")
}

/// `CL_DemoFilename`: `demoNNNN` (`demo9999` when out of range).
#[must_use]
pub fn numbered_demo_name(number: u32) -> String {
    format!("demo{:04}", number.min(MAX_DEMO_NUMBER))
}

/// `CL_Record_f` without a name: the first `demoNNNN` whose `.dm_84` is not in `demo_dir`.
#[must_use]
pub fn next_free_demo_name(demo_dir: &Path) -> String {
    let ext = demo_extension();
    (0..=MAX_DEMO_NUMBER)
        .map(numbered_demo_name)
        .find(|name| !demo_dir.join(format!("{name}.{ext}")).exists())
        .unwrap_or_else(|| numbered_demo_name(MAX_DEMO_NUMBER))
}

/// Calendar date and time of `unix_secs` (UTC): `(year, month, day, hour, minute, second)`.
fn civil_time(unix_secs: u64) -> (i32, u32, u32, u64, u64, u64) {
    let days = i64::try_from(unix_secs / 86_400).unwrap_or(0);
    let secs = unix_secs % 86_400;
    let (y, m, d) = crate::etkey::civil_from_days(days);
    (y, m, d, secs / 3600, secs / 60 % 60, secs % 60)
}

/// `CG_generateFilename` (`cg_autoAction` / `autoRecord`): `[YYYY-MM/]YYYY-MM-DD-HHMMSS-<map>`.
#[must_use]
pub fn autorecord_name(map: &str, unix_secs: u64, auto_folders: bool) -> String {
    let (y, mo, d, h, mi, s) = civil_time(unix_secs);
    let prefix = if auto_folders {
        format!("{y}-{mo:02}/")
    } else {
        String::new()
    };
    format!("{prefix}{y}-{mo:02}-{d:02}-{h:02}{mi:02}{s:02}-{map}")
}

/// `cl_autorecord` (`CL_ParseSnapshot`): `YYYY-MM-DD-HHMMSS-<map>` where `map` is the
/// `maps/<name>.bsp` path reduced to `<name>`.
#[must_use]
pub fn cl_autorecord_name(map_path: &str, unix_secs: u64) -> String {
    let stem = map_path.split('.').next().unwrap_or_default();
    let map = stem.split_once('/').map_or(stem, |(_, rest)| rest);
    autorecord_name(map, unix_secs, false)
}

/// Demo names (relative to `demo_dir`, `/`-separated, without the extension) of every
/// `.dm_84` below `demo_dir`, sorted (`CL_CompleteDemoName` / the demo browser).
#[must_use]
pub fn list_demos(demo_dir: &Path) -> Vec<String> {
    fn walk(root: &Path, dir: &Path, ext: &str, out: &mut Vec<String>, depth: u32) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                if depth < 8 {
                    walk(root, &path, ext, out, depth + 1);
                }
                continue;
            }
            let matches = path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case(ext));
            if !matches {
                continue;
            }
            if let Ok(rel) = path.with_extension("").strip_prefix(root) {
                let name: Vec<String> = rel
                    .components()
                    .map(|c| c.as_os_str().to_string_lossy().into_owned())
                    .collect();
                out.push(name.join("/"));
            }
        }
    }
    let mut out = Vec::new();
    walk(demo_dir, demo_dir, &demo_extension(), &mut out, 0);
    out.sort_by_key(|n| n.to_ascii_lowercase());
    out
}

/// Validates a user demo name (`record <name>`) as a relative path below `demos/`.
pub fn demo_relative_path(name: &str) -> Result<PathBuf, NetError> {
    let rel = format!("{DEMO_DIR}/{name}.{}", demo_extension());
    etgold_vfs::normalize_vfs_path(&rel)
        .map_err(|_| NetError::Command(format!("invalid demo name: {name}")))?;
    Ok(PathBuf::from(rel))
}

/// Builds the `CL_Record` header message: `long reliableSequence`, `svc_gamestate` from the
/// current configstrings / baselines, `svc_EOF`.
pub fn gamestate_message(
    gamestate: &Gamestate,
    reliable_sequence: i32,
    profile: ProtocolProfile,
) -> Result<Vec<u8>, NetError> {
    let mut gs = gamestate.clone();
    // `cl.gameState.stringOffsets[i] == 0` (unset or empty) configstrings are skipped.
    gs.configstrings.retain(|_, v| !v.is_empty());
    let mut writer = MsgWriter::new(MAX_MSGLEN);
    writer.set_bitstream();
    writer.set_strip_high_ascii(profile.strip_high_ascii());
    writer.write_long(reliable_sequence)?;
    write_gamestate(&mut writer, &gs, profile)?;
    writer.write_byte(SvcOp::Eof as u8)?;
    if writer.is_overflowed() {
        return Err(NetError::BufferOverflow { max: MAX_MSGLEN });
    }
    Ok(writer.into_bytes())
}

/// Streaming `.dm_84` writer.
#[derive(Debug)]
pub struct DemoWriter<W: Write> {
    out: W,
    bytes_written: u64,
}

impl<W: Write> DemoWriter<W> {
    /// Wraps `out`; nothing is written yet.
    pub fn new(out: W) -> Self {
        Self {
            out,
            bytes_written: 0,
        }
    }

    /// Appends one `(sequence, length, bytes)` record (`CL_WriteDemoMessage`).
    pub fn write_message(&mut self, sequence: i32, data: &[u8]) -> io::Result<()> {
        let len = i32::try_from(data.len())
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "demo message too large"))?;
        self.out.write_all(&sequence.to_le_bytes())?;
        self.out.write_all(&len.to_le_bytes())?;
        self.out.write_all(data)?;
        self.bytes_written += 8 + data.len() as u64;
        Ok(())
    }

    /// Writes the gamestate header stamped `server_message_sequence - 1` (`CL_Record`).
    pub fn write_header(
        &mut self,
        gamestate: &Gamestate,
        reliable_sequence: i32,
        server_message_sequence: i32,
        profile: ProtocolProfile,
    ) -> Result<(), NetError> {
        let msg = gamestate_message(gamestate, reliable_sequence, profile)?;
        self.write_message(server_message_sequence - 1, &msg)?;
        Ok(())
    }

    /// Bytes written so far (`cl_demooffset`).
    #[must_use]
    pub fn bytes_written(&self) -> u64 {
        self.bytes_written
    }

    /// Writes the `-1, -1` end marker and returns the sink (`CL_StopRecord_f`).
    pub fn finish(mut self) -> io::Result<W> {
        self.out.write_all(&(-1i32).to_le_bytes())?;
        self.out.write_all(&(-1i32).to_le_bytes())?;
        self.out.flush()?;
        Ok(self.out)
    }
}

/// Splits a `.dm_84` file into `(sequence, message)` records, stopping at the end marker
/// (`CL_ReadDemoMessage`). A truncated trailing record ends the list like a demo end.
#[must_use]
pub fn read_demo_messages(bytes: &[u8]) -> Vec<(i32, Vec<u8>)> {
    let mut out = Vec::new();
    let mut pos = 0usize;
    let read_i32 = |p: usize| -> Option<i32> {
        bytes
            .get(p..p + 4)
            .map(|b| i32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    };
    while let (Some(seq), Some(len)) = (read_i32(pos), read_i32(pos + 4)) {
        if len == -1 {
            break;
        }
        let Ok(len) = usize::try_from(len) else {
            break;
        };
        if len > MAX_MSGLEN {
            break;
        }
        let Some(data) = bytes.get(pos + 8..pos + 8 + len) else {
            break;
        };
        out.push((seq, data.to_vec()));
        pos += 8 + len;
    }
    out
}

/// Status of an active recording (`cl_demorecording` / `cl_demofilename` / `cl_demooffset`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DemoStatus {
    /// Demo name as given to `record` (`cl_demofilename`).
    pub name: String,
    /// Full file path.
    pub path: PathBuf,
    /// Bytes written (`cl_demooffset`).
    pub bytes_written: u64,
    /// Still waiting for an uncompressed snapshot before saving messages.
    pub waiting: bool,
}

/// An open recording driven by [`crate::NetClient`].
#[derive(Debug)]
pub(crate) struct DemoRecorder {
    pub(crate) writer: DemoWriter<BufWriter<File>>,
    pub(crate) name: String,
    pub(crate) path: PathBuf,
    /// `clc.demo.waiting`: messages are saved only after a non-delta snapshot.
    pub(crate) waiting: bool,
}

impl DemoRecorder {
    /// Creates `path` (and its parent folders) and writes the gamestate header.
    pub(crate) fn create(
        path: &Path,
        name: &str,
        gamestate: &Gamestate,
        reliable_sequence: i32,
        server_message_sequence: i32,
        profile: ProtocolProfile,
    ) -> Result<Self, NetError> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let mut writer = DemoWriter::new(BufWriter::new(File::create(path)?));
        writer.write_header(
            gamestate,
            reliable_sequence,
            server_message_sequence,
            profile,
        )?;
        Ok(Self {
            writer,
            name: name.to_owned(),
            path: path.to_path_buf(),
            waiting: true,
        })
    }

    pub(crate) fn status(&self) -> DemoStatus {
        DemoStatus {
            name: self.name.clone(),
            path: self.path.clone(),
            bytes_written: self.writer.bytes_written(),
            waiting: self.waiting,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;
    use crate::msg::MsgReader;
    use crate::protocol::EntityState;
    use crate::snapshot::{
        ServerEvent, Snapshot, SnapshotHistory, parse_server_message, write_snapshot,
    };

    fn sample_gamestate() -> Gamestate {
        let mut configstrings = BTreeMap::new();
        configstrings.insert(0, r"\mapname\oasis\sv_hostname\Gold".to_owned());
        configstrings.insert(1, r"\sv_serverid\77\sv_cheats\0".to_owned());
        configstrings.insert(5, String::new());
        let mut baselines = BTreeMap::new();
        baselines.insert(
            12,
            EntityState {
                number: 12,
                e_type: 3,
                ..EntityState::default()
            },
        );
        Gamestate {
            server_command_sequence: 9,
            configstrings,
            baselines,
            client_num: 3,
            checksum_feed: 0x1234,
        }
    }

    fn snapshot_message(
        reliable_ack: i32,
        snap: &Snapshot,
        baselines: &BTreeMap<u16, EntityState>,
    ) -> Vec<u8> {
        let profile = ProtocolProfile::EtLegacy;
        let mut w = MsgWriter::new(MAX_MSGLEN);
        w.set_bitstream();
        w.write_long(reliable_ack).unwrap();
        write_snapshot(&mut w, snap, None, baselines, profile).unwrap();
        w.write_byte(SvcOp::Eof as u8).unwrap();
        w.into_bytes()
    }

    #[test]
    fn demo_framing_round_trips_through_parse_server_message() {
        let profile = ProtocolProfile::EtLegacy;
        let gs = sample_gamestate();
        let snap = Snapshot {
            server_time: 5000,
            message_num: 101,
            delta_num: -1,
            area_mask: vec![0xff],
            entities: vec![EntityState {
                number: 12,
                e_type: 3,
                ..EntityState::default()
            }],
            valid: true,
            ..Snapshot::default()
        };
        let snap_msg = snapshot_message(4, &snap, &gs.baselines);

        let mut writer = DemoWriter::new(Vec::new());
        writer.write_header(&gs, 4, 101, profile).unwrap();
        writer.write_message(101, &snap_msg).unwrap();
        let header_len = writer.bytes_written();
        assert!(header_len > 16);
        let bytes = writer.finish().unwrap();
        assert_eq!(&bytes[bytes.len() - 8..], &[0xff; 8], "end marker");

        let records = read_demo_messages(&bytes);
        assert_eq!(records.len(), 2);
        assert_eq!(records[0].0, 100, "gamestate is stamped sequence - 1");
        assert_eq!(records[1], (101, snap_msg));

        // Play the demo back like `CL_ReadDemoMessage` + `CL_ParseServerMessage`.
        let mut history = SnapshotHistory::new();
        let mut cmd_seq = 0;
        let mut reader = MsgReader::new(&records[0].1);
        let msg = parse_server_message(
            &mut reader,
            records[0].0,
            &mut cmd_seq,
            &mut history,
            profile,
        )
        .unwrap();
        assert_eq!(msg.reliable_acknowledge, 4);
        let [ServerEvent::Gamestate(parsed)] = msg.events.as_slice() else {
            panic!("expected a gamestate, got {:?}", msg.events);
        };
        assert_eq!(parsed.client_num, 3);
        assert_eq!(parsed.checksum_feed, 0x1234);
        assert_eq!(parsed.server_command_sequence, 9);
        assert_eq!(
            parsed.configstrings.len(),
            2,
            "empty configstrings are skipped"
        );
        assert_eq!(parsed.configstrings[&0], gs.configstrings[&0]);
        assert_eq!(parsed.baselines[&12].e_type, 3);

        let mut reader = MsgReader::new(&records[1].1);
        let msg = parse_server_message(
            &mut reader,
            records[1].0,
            &mut cmd_seq,
            &mut history,
            profile,
        )
        .unwrap();
        let [ServerEvent::Snapshot(parsed)] = msg.events.as_slice() else {
            panic!("expected a snapshot, got {:?}", msg.events);
        };
        assert!(parsed.valid);
        assert_eq!(parsed.server_time, 5000);
        assert_eq!(parsed.entities.len(), 1);
        assert_eq!(parsed.entities[0].e_type, 3);
    }

    #[test]
    fn truncated_demo_stops_reading() {
        let mut writer = DemoWriter::new(Vec::new());
        writer.write_message(7, &[1, 2, 3]).unwrap();
        let mut bytes = writer.finish().unwrap();
        bytes.truncate(10);
        assert!(read_demo_messages(&bytes).is_empty());
        assert!(read_demo_messages(&[]).is_empty());
    }

    #[test]
    fn numbered_demo_names_skip_existing_files() {
        assert_eq!(demo_extension(), "dm_84");
        assert_eq!(numbered_demo_name(7), "demo0007");
        assert_eq!(numbered_demo_name(123_456), "demo9999");

        let dir = std::env::temp_dir().join(format!("etgold-demo-names-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        assert_eq!(next_free_demo_name(&dir), "demo0000");
        std::fs::write(dir.join("demo0000.dm_84"), b"x").unwrap();
        std::fs::write(dir.join("demo0001.dm_84"), b"x").unwrap();
        std::fs::write(dir.join("demo0002.dm_83"), b"x").unwrap();
        assert_eq!(next_free_demo_name(&dir), "demo0002");
        let _ = std::fs::remove_dir_all(&dir);

        assert_eq!(
            demo_relative_path("demo0002").unwrap(),
            PathBuf::from("demos/demo0002.dm_84")
        );
        assert!(demo_relative_path("../../etkey").is_err());
    }

    #[test]
    fn autorecord_names_follow_the_etlegacy_scheme() {
        // 2026-11-25 13:04:05 UTC.
        let t = 1_795_611_845;
        assert_eq!(
            autorecord_name("oasis", t, false),
            "2026-11-25-130405-oasis"
        );
        assert_eq!(
            autorecord_name("goldrush", t, true),
            "2026-11/2026-11-25-130405-goldrush"
        );
        assert_eq!(
            cl_autorecord_name("maps/fueldump.bsp", t),
            "2026-11-25-130405-fueldump"
        );
    }
}
