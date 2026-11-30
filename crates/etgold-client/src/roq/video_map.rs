//! `videoMap` shader stage texture streaming into dynamic Bevy [`Image`] assets.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use bevy::asset::RenderAssetUsages;
use bevy::image::{ImageAddressMode, ImageSampler, ImageSamplerDescriptor};
use bevy::prelude::*;
use bevy::render::render_resource::{Extent3d, TextureDimension, TextureFormat};
use etgold_cvar::CvarRegistry;
use etgold_vfs::Vfs;
use tracing::{debug, warn};

use super::decoder::RoqDecoder;
use super::player::load_roq_bytes;
use crate::render::{
    MapVfsResource, Q3EnhancedExtension, Q3EnhancedMaterial, Q3MaterialAnimations,
};
use crate::ui::CvarStore;

/// One looping `videoMap` RoQ texture stream shared across materials referencing the same path.
struct VideoMapStream {
    decoder: RoqDecoder,
    image: Handle<Image>,
    elapsed_secs: f32,
    next_frame_time: f32,
}

/// Normalized [`VideoMapStreams`] key of a `videoMap` path.
fn video_stream_key(path: &str) -> String {
    path.trim().replace('\\', "/").to_ascii_lowercase()
}

/// Registry of active `videoMap` shader stage streams updating dynamic Bevy [`Image`] assets.
#[derive(Resource, Default)]
pub struct VideoMapStreams {
    streams: HashMap<String, VideoMapStream>,
    missing: HashSet<String>,
    vfs_ptr: Option<usize>,
}

impl VideoMapStreams {
    /// Opens (or returns the cached) dynamic [`Handle<Image>`] streaming frames from `path`.
    pub fn get_or_open(
        &mut self,
        path: &str,
        vfs: Option<&Vfs>,
        cvars: &CvarRegistry,
        images: &mut Assets<Image>,
    ) -> Option<Handle<Image>> {
        let key = video_stream_key(path);
        if key.is_empty() {
            return None;
        }
        if let Some(stream) = self.streams.get(&key) {
            return Some(stream.image.clone());
        }
        if self.missing.contains(&key) {
            return None;
        }
        let (_, bytes) = match load_roq_bytes(path, vfs, cvars) {
            Some(found) => found,
            None => {
                debug!(path, "videoMap RoQ asset not found");
                self.missing.insert(key);
                return None;
            }
        };
        let mut decoder = match RoqDecoder::new(Arc::from(bytes)) {
            Ok(dec) => dec,
            Err(err) => {
                warn!(path, error = %err, "failed to open videoMap RoQ");
                self.missing.insert(key);
                return None;
            }
        };
        if !decoder.advance_to_next_video_frame() || decoder.width() == 0 || decoder.height() == 0 {
            self.missing.insert(key);
            return None;
        }
        let image_handle = create_roq_bevy_image(
            images,
            decoder.width() as u32,
            decoder.height() as u32,
            decoder.current_frame_rgba(),
            true,
        );
        let frame_step = 1.0 / f32::from(decoder.frame_rate().max(1));
        self.streams.insert(
            key,
            VideoMapStream {
                decoder,
                image: image_handle.clone(),
                elapsed_secs: 0.0,
                next_frame_time: frame_step,
            },
        );
        Some(image_handle)
    }

    /// Advances all active `videoMap` streams by `dt` seconds, uploading decoded frames in-place.
    pub fn tick_all(&mut self, dt: f32, images: &mut Assets<Image>) {
        if !dt.is_finite() || dt <= 0.0 {
            return;
        }
        let clamped_dt = dt.min(0.25);
        for stream in self.streams.values_mut() {
            stream.elapsed_secs += clamped_dt;
            let frame_step = 1.0 / f32::from(stream.decoder.frame_rate().max(1));
            let mut decoded_any = false;
            let mut catchup = 0u32;
            while stream.elapsed_secs >= stream.next_frame_time && catchup < 4 {
                if !stream.decoder.advance_to_next_video_frame() {
                    stream.decoder.reset();
                    if !stream.decoder.advance_to_next_video_frame() {
                        break;
                    }
                }
                stream.next_frame_time += frame_step;
                decoded_any = true;
                catchup += 1;
            }
            if catchup == 4 && stream.elapsed_secs > stream.next_frame_time {
                stream.next_frame_time = stream.elapsed_secs + frame_step;
            }
            if decoded_any {
                upload_roq_frame(
                    images,
                    &stream.image,
                    stream.decoder.width() as u32,
                    stream.decoder.height() as u32,
                    stream.decoder.current_frame_rgba(),
                );
            }
        }
    }

    /// Number of active streaming `videoMap` decoders.
    #[must_use]
    pub fn active_count(&self) -> usize {
        self.streams.len()
    }
}

pub(super) fn create_roq_bevy_image(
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

pub(super) fn upload_roq_frame(
    images: &mut Assets<Image>,
    handle: &Handle<Image>,
    width: u32,
    height: u32,
    rgba: &[u8],
) {
    let Some(mut img) = images.get_mut(handle) else {
        return;
    };
    let w = width.max(1);
    let h = height.max(1);
    let expected = (w * h * 4) as usize;
    if rgba.len() != expected {
        return;
    }
    if img.texture_descriptor.size.width != w || img.texture_descriptor.size.height != h {
        img.texture_descriptor.size.width = w;
        img.texture_descriptor.size.height = h;
        img.data = Some(rgba.to_vec());
    } else if let Some(buf) = img.data.as_mut()
        && buf.len() == expected
    {
        buf.copy_from_slice(rgba);
    } else {
        img.data = Some(rgba.to_vec());
    }
}

fn layer_texture(ext: &Q3EnhancedExtension, index: usize) -> Option<&Option<Handle<Image>>> {
    match index {
        0 => Some(&ext.layer0_texture),
        1 => Some(&ext.layer1_texture),
        2 => Some(&ext.layer2_texture),
        _ => None,
    }
}

/// Streams decoded RoQ frames into dynamic Bevy [`Image`] handles for every `Q3EnhancedMaterial`
/// stage declaring `MapSource::VideoMap`.
#[allow(clippy::too_many_arguments)]
pub(super) fn update_video_map_streams_system(
    time: Res<Time>,
    vfs: Option<Res<MapVfsResource>>,
    cvars: Res<CvarStore>,
    mut streams: ResMut<VideoMapStreams>,
    mut images: ResMut<Assets<Image>>,
    animations: Option<Res<Q3MaterialAnimations>>,
    mut materials: Option<ResMut<Assets<Q3EnhancedMaterial>>>,
    mut scanned_once: Local<bool>,
) {
    let vfs_ptr = vfs.as_ref().map(|v| Arc::as_ptr(&v.vfs) as usize);
    let vfs_changed = vfs_ptr != streams.vfs_ptr;
    let should_scan = animations
        .as_ref()
        .is_some_and(|a| !*scanned_once || a.is_changed() || vfs_changed);

    if !vfs_changed && !should_scan && streams.streams.is_empty() {
        return;
    }

    if vfs_changed {
        streams.vfs_ptr = vfs_ptr;
        streams.missing.clear();
        // Streams decoded from the previous mount are stale.
        streams.streams.clear();
    }

    if should_scan
        && let (Some(anims), Some(mats)) = (animations.as_deref(), materials.as_deref_mut())
    {
        *scanned_once = true;
        let vfs_ref = vfs.as_deref().map(|v| v.vfs.as_ref());
        // Streams still referenced by a live material; the rest (previous map, unload) are
        // dropped below instead of decoding and uploading frames forever.
        let mut referenced: HashSet<String> = HashSet::new();
        for (&id, anim) in &anims.entries {
            let has_base = anim.base.video_map.is_some();
            let has_layers = anim.layers.iter().any(|l| l.video_map.is_some());
            if !has_base && !has_layers {
                continue;
            }
            if mats.get(id).is_none() {
                continue;
            }
            referenced.extend(
                anim.base
                    .video_map
                    .iter()
                    .chain(anim.layers.iter().filter_map(|l| l.video_map.as_ref()))
                    .map(|path| video_stream_key(path)),
            );
            let base_handle = anim
                .base
                .video_map
                .as_deref()
                .and_then(|path| streams.get_or_open(path, vfs_ref, &cvars.0, &mut images));
            let mut layer_handles: [Option<Handle<Image>>; 3] = [None, None, None];
            for (idx, layer) in anim.layers.iter().enumerate().take(3) {
                if let Some(path) = layer.video_map.as_deref() {
                    layer_handles[idx] = streams.get_or_open(path, vfs_ref, &cvars.0, &mut images);
                }
            }

            // Inspect immutably first so `Assets<Q3EnhancedMaterial>` is not marked modified
            // unless a texture slot actually changes.
            let needs_update = mats.get(id).is_some_and(|mat| {
                let base_dirty = base_handle.as_ref().is_some_and(|h| {
                    mat.base.base_color_texture.as_ref() != Some(h)
                        || (mat.base.emissive_texture.is_some()
                            && mat.base.emissive_texture.as_ref() != Some(h))
                });
                let layer_dirty = layer_handles.iter().enumerate().any(|(idx, handle)| {
                    handle.as_ref().is_some_and(|h| {
                        layer_texture(&mat.extension, idx).and_then(Option::as_ref) != Some(h)
                    })
                });
                base_dirty || layer_dirty
            });
            if !needs_update {
                continue;
            }
            let Some(mut mat) = mats.get_mut(id) else {
                continue;
            };
            if let Some(handle) = base_handle {
                if mat.base.base_color_texture.as_ref() != Some(&handle) {
                    mat.base.base_color_texture = Some(handle.clone());
                }
                if mat.base.emissive_texture.is_some()
                    && mat.base.emissive_texture.as_ref() != Some(&handle)
                {
                    mat.base.emissive_texture = Some(handle);
                }
            }
            for (idx, handle) in layer_handles.into_iter().enumerate() {
                if let Some(handle) = handle
                    && let Some(slot) = mat.extension.layer_texture_mut(idx)
                    && slot.as_ref() != Some(&handle)
                {
                    *slot = Some(handle);
                }
            }
        }
        if streams.streams.keys().any(|key| !referenced.contains(key)) {
            streams.streams.retain(|key, _| referenced.contains(key));
        }
    }

    if !streams.streams.is_empty() {
        streams.tick_all(time.delta_secs(), &mut images);
    }
}
