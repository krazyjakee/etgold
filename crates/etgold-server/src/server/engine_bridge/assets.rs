//! Tag file (`G_REGISTERTAG` / `G_GETTAG`) and sound asset (`G_REGISTERSOUND` /
//! `G_GET_SOUND_LENGTH`) registration helpers on [`super::ServerState`].

use std::fs;

use super::ServerState;
use crate::server::MAX_REGISTERED_SOUNDS;
use crate::server::io_helpers::{
    LoadedTagFile, MAX_TAG_FILES, RegisteredSound, parse_tag_file, parse_wav_duration_ms,
};

impl ServerState {
    pub(super) fn register_tag_asset(&mut self, filename: &str) -> i32 {
        let trimmed = filename.trim();
        if trimmed.is_empty() {
            return 0;
        }
        if let Some(pos) = self
            .tag_files
            .iter()
            .position(|tf| tf.filename.eq_ignore_ascii_case(trimmed))
        {
            return (pos + 1) as i32;
        }
        if self.tag_files.len() >= MAX_TAG_FILES {
            tracing::warn!(filename = trimmed, "MAX_TAG_FILES reached");
            return 0;
        }
        let Ok(bytes) = self.vfs.read_bytes(trimmed) else {
            tracing::debug!(
                filename = trimmed,
                "G_REGISTERTAG: .tag file not found in VFS"
            );
            return 0;
        };
        let Some(tags) = parse_tag_file(&bytes) else {
            tracing::warn!(filename = trimmed, "G_REGISTERTAG: invalid TAG3 file");
            return 0;
        };
        self.tag_files.push(LoadedTagFile {
            filename: trimmed.to_owned(),
            tags,
        });
        self.tag_files.len() as i32
    }

    pub(super) fn get_tag_asset(
        &self,
        tag_file_num: i32,
        tag_name: &str,
    ) -> Option<([f32; 3], [[f32; 3]; 3])> {
        let idx = usize::try_from(tag_file_num.checked_sub(1)?).ok()?;
        let tf = self.tag_files.get(idx)?;
        tf.tags
            .iter()
            .find(|t| t.name.eq_ignore_ascii_case(tag_name))
            .map(|t| (t.origin, t.axis))
    }

    pub(super) fn register_sound_asset(&mut self, sample: &str) -> i32 {
        let trimmed = sample.trim();
        if trimmed.is_empty() {
            return 0;
        }
        if let Some(pos) = self
            .sounds
            .iter()
            .position(|s| s.name.eq_ignore_ascii_case(trimmed))
        {
            return (pos + 1) as i32;
        }
        if self.sounds.len() >= MAX_REGISTERED_SOUNDS {
            tracing::warn!(sample = trimmed, "MAX_REGISTERED_SOUNDS reached");
            return 0;
        }

        let read_sound = |path: &str| -> Option<Vec<u8>> {
            self.resolve_home_file_path(path)
                .filter(|p| p.is_file())
                .and_then(|p| fs::read(p).ok())
                .or_else(|| self.vfs.read_bytes(path).ok())
                .or_else(|| self.vfs.read_discoverable_bytes(path).ok())
        };
        let bytes = read_sound(trimmed).or_else(|| {
            if trimmed.to_ascii_lowercase().ends_with(".wav") {
                None
            } else {
                read_sound(&format!("{trimmed}.wav"))
            }
        });
        let length_ms = bytes
            .as_deref()
            .and_then(parse_wav_duration_ms)
            .unwrap_or(0);
        self.sounds.push(RegisteredSound {
            name: trimmed.to_owned(),
            length_ms,
        });
        self.sounds.len() as i32
    }

    pub(super) fn get_sound_length_asset(&self, sfx_handle: i32) -> i32 {
        let Some(idx) = sfx_handle
            .checked_sub(1)
            .and_then(|v| usize::try_from(v).ok())
        else {
            return 0;
        };
        self.sounds.get(idx).map_or(0, |s| s.length_ms)
    }
}
