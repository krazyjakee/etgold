//! Pure-Rust id Software RoQ video + square-table DPCM audio decoder, full-screen startup intro
//! cinematic player (`etmain/video/etintro.roq`, `com_introplayed`, `cinematic <file.roq>`), and
//! `videoMap` shader stage texture streaming.
//!
//! Format reference: id Tech 3 / ET:Legacy `src/client/cl_cin.c`:
//! - `0x1084` (`ROQ_FILE`): 8-byte file signature header (`chunk_arg` = frame rate in fps).
//! - `0x1001` (`ROQ_INFO`): frame dimensions (`width`, `height`, macroblock sizes).
//! - `0x1002` (`ROQ_QUAD_CODEBOOK`): 2×2 YCbCr VQ codebook (`nv1` × 6 bytes) and 4×4 quad
//!   codebook (`nv2` × 4 bytes), converted via exact BT.601 YCbCr -> RGBA8.
//! - `0x1011` (`ROQ_QUAD_VQ`): 16×16 superblocks subdivided into 8×8 / 4×4 / 2×2 blocks with
//!   `MOT` (skip), `FCC` (motion-compensated copy), `SLD` (codebook blit / 2× upscale), and
//!   `CCC` (subdivide) 2-bit codes over a previous/current frame double buffer.
//! - `0x1020` (`ROQ_SOUND_MONO`) and `0x1021` (`ROQ_SOUND_STEREO`): 22050 Hz square-table DPCM
//!   audio decoded into 16-bit PCM and resampled on demand via `bevy_seedling`'s
//!   `SampleResource`.

mod decoder;
mod player;
mod video_map;

#[cfg(test)]
mod tests;

pub use decoder::{
    ROQ_AUDIO_SAMPLE_RATE, ROQ_DEFAULT_FPS, ROQ_FILE, ROQ_INFO, ROQ_QUAD_CODEBOOK, ROQ_QUAD_VQ,
    ROQ_SOUND_MONO, ROQ_SOUND_STEREO, RoqAudioChunk, RoqDecoder, RoqError, RoqStep,
    decode_dpcm_mono, decode_dpcm_stereo, extract_roq_audio, ycbcr_to_rgba,
};
pub use player::{
    CinematicLaunchConfig, CinematicPlayerState, DEFAULT_INTRO_CINEMATIC, EtCinematicPlugin,
    RoqPcmAudio, cinematic_display_aspect, fit_aspect_rect, load_roq_bytes, resolve_roq_candidates,
    should_play_startup_intro, should_skip_cinematic,
};
pub use video_map::VideoMapStreams;
