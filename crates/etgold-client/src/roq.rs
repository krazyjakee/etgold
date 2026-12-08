//! Pure-Rust id Software RoQ video + square-table DPCM audio decoder, full-screen startup intro
//! cinematic player (`etmain/video/etintro.roq`, `com_introplayed`, `cinematic <file.roq>`), and
//! `videoMap` shader stage texture streaming (Issue #119).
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
//!   audio decoded into 16-bit PCM and resampled on demand via `bevy_seedling`.

mod audio;
mod decoder;
mod player;
#[cfg(test)]
mod tests;
mod video_map;

use std::path::Path;

use bevy::asset::RenderAssetUsages;
use bevy::image::{ImageAddressMode, ImageSampler, ImageSamplerDescriptor};
use bevy::prelude::*;
use bevy::render::render_resource::{Extent3d, TextureDimension, TextureFormat};
use bevy_egui::EguiPrimaryContextPass;
use etgold_cvar::CvarRegistry;
use etgold_vfs::Vfs;

use crate::cmd::CmdSystems;
use crate::ui::menu_backdrop::MenuFadeTrigger;
use decoder::RoqDecoder;
pub use player::{CinematicLaunchConfig, CinematicPlayerState};
use player::{
    handle_cinematic_commands_system, register_cinematic_commands_system,
    render_cinematic_overlay_system, startup_intro_cinematic_system,
    update_cinematic_playback_system,
};
use video_map::{VideoMapStreams, update_video_map_streams_system};

/// Bevy plugin wiring the RoQ startup intro (`etintro.roq`), `cinematic` console command,
/// full-screen video/audio player, and `videoMap` shader texture streaming.
#[derive(Debug, Default, Clone, Copy)]
pub struct EtCinematicPlugin;

impl Plugin for EtCinematicPlugin {
    fn build(&self, app: &mut App) {
        if !app.world().contains_resource::<CinematicLaunchConfig>() {
            app.init_resource::<CinematicLaunchConfig>();
        }
        app.init_resource::<CinematicPlayerState>()
            .init_resource::<VideoMapStreams>()
            .init_resource::<MenuFadeTrigger>()
            .add_systems(Startup, register_cinematic_commands_system)
            .add_systems(
                Update,
                (
                    handle_cinematic_commands_system.after(CmdSystems::Execute),
                    startup_intro_cinematic_system.after(handle_cinematic_commands_system),
                    update_cinematic_playback_system.after(startup_intro_cinematic_system),
                    update_video_map_streams_system,
                ),
            )
            .add_systems(EguiPrimaryContextPass, render_cinematic_overlay_system);
    }
}

/// Candidate VFS / filesystem relative paths for a `.roq` request (adds `.roq` and a `video/`
/// fallback).
fn resolve_roq_candidates(raw: &str) -> Vec<String> {
    let trimmed = raw.trim().replace('\\', "/");
    let clean = trimmed.trim_start_matches('/');
    if clean.is_empty() {
        return Vec::new();
    }
    let with_ext = if clean.to_ascii_lowercase().ends_with(".roq") {
        clean.to_owned()
    } else {
        format!("{clean}.roq")
    };
    let mut out = vec![with_ext.clone()];
    if !with_ext.to_ascii_lowercase().starts_with("video/") {
        out.push(format!("video/{with_ext}"));
    }
    out
}

/// Hard byte cap on `.roq` cinematic / `videoMap` files (64 MiB).
const MAX_ROQ_FILE_BYTES: u64 = 64 * 1024 * 1024;

fn read_bounded_roq_disk_file(path: &Path) -> Option<Vec<u8>> {
    use std::io::Read as _;
    let meta = std::fs::symlink_metadata(path).ok()?;
    if !meta.is_file() || meta.len() > MAX_ROQ_FILE_BYTES {
        return None;
    }
    let file = std::fs::File::open(path).ok()?;
    let cap = usize::try_from(meta.len().min(64 * 1024)).unwrap_or(0);
    let mut buf = Vec::with_capacity(cap);
    file.take(MAX_ROQ_FILE_BYTES + 1)
        .read_to_end(&mut buf)
        .ok()?;
    if (buf.len() as u64) > MAX_ROQ_FILE_BYTES {
        return None;
    }
    Some(buf)
}

/// Loads `.roq` bytes from the mounted VFS first, then `<fs_basepath>/<fs_game>/` and
/// `<fs_basepath>/etmain/`. `base_only` restricts both to base `etmain` layers so game mods
/// cannot override the file. Returns the resolved relative path with the bytes.
fn load_roq_bytes(
    raw: &str,
    vfs: Option<&Vfs>,
    cvars: &CvarRegistry,
    base_only: bool,
) -> Option<(String, Vec<u8>)> {
    let candidates = resolve_roq_candidates(raw);
    if candidates.is_empty() {
        return None;
    }

    if let Some(vfs) = vfs {
        for cand in &candidates {
            let read = if base_only {
                vfs.read_base_bytes(cand)
            } else {
                vfs.read_bytes(cand)
            };
            if let Ok(bytes) = read
                && (bytes.len() as u64) <= MAX_ROQ_FILE_BYTES
            {
                return Some((cand.clone(), bytes));
            }
        }
    }

    let base_path = cvars
        .get_str("fs_basepath")
        .map(str::trim)
        .filter(|p| !p.is_empty())?;
    let fs_game = if base_only {
        "etmain"
    } else {
        cvars
            .get_str("fs_game")
            .map(str::trim)
            .filter(|g| !g.is_empty())
            .unwrap_or("etmain")
    };

    let mut game_dirs = vec![fs_game];
    if !fs_game.eq_ignore_ascii_case("etmain") {
        game_dirs.push("etmain");
    }

    for cand in &candidates {
        if etgold_vfs::normalize_vfs_path(cand).is_err() {
            continue;
        }
        for game in &game_dirs {
            if etgold_vfs::normalize_vfs_path(game).is_err() {
                continue;
            }
            let disk_path = Path::new(base_path).join(game).join(cand);
            if let Some(bytes) = read_bounded_roq_disk_file(&disk_path) {
                return Some((cand.clone(), bytes));
            }
        }
    }

    None
}

/// Creates the dynamic RGBA8 image a RoQ stream is uploaded into. World `videoMap` textures
/// repeat; full-screen cinematics clamp.
fn create_roq_bevy_image(
    images: &mut Assets<Image>,
    width: u32,
    height: u32,
    rgba: &[u8],
    repeat: bool,
) -> Handle<Image> {
    let w = width.max(1);
    let h = height.max(1);
    let expected = (w * h * 4) as usize;
    let pixels = if rgba.len() == expected {
        rgba.to_vec()
    } else {
        vec![0u8; expected]
    };
    let mut image = Image::new(
        Extent3d {
            width: w,
            height: h,
            depth_or_array_layers: 1,
        },
        TextureDimension::D2,
        pixels,
        TextureFormat::Rgba8UnormSrgb,
        RenderAssetUsages::default(),
    );
    image.sampler = if repeat {
        let mut desc = ImageSamplerDescriptor::linear();
        desc.set_address_mode(ImageAddressMode::Repeat);
        ImageSampler::Descriptor(desc)
    } else {
        ImageSampler::linear()
    };
    images.add(image)
}

/// Copies the decoder's current frame into `handle`'s pixel data in place.
fn upload_roq_frame(images: &mut Assets<Image>, handle: &Handle<Image>, decoder: &RoqDecoder) {
    let Some(mut img) = images.get_mut(handle) else {
        return;
    };
    let rgba = decoder.current_frame_rgba();
    let w = (decoder.width() as u32).max(1);
    let h = (decoder.height() as u32).max(1);
    if rgba.len() != (w * h * 4) as usize {
        return;
    }
    let size = &mut img.texture_descriptor.size;
    if size.width != w || size.height != h {
        size.width = w;
        size.height = h;
        img.data = Some(rgba.to_vec());
    } else if let Some(buf) = img.data.as_mut()
        && buf.len() == rgba.len()
    {
        buf.copy_from_slice(rgba);
    } else {
        img.data = Some(rgba.to_vec());
    }
}
