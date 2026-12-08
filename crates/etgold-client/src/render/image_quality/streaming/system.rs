//! The per-frame streaming system: polls background mip decodes, applies the planner's
//! promote / demote decisions to `Assets<Image>` and rebinds only affected materials via the O(1)
//! reverse index.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;

use bevy::asset::RenderAssetUsages;
use bevy::ecs::message::MessageCursor;
use bevy::image::ImageSampler;
use bevy::prelude::*;
use bevy::render::render_resource::TextureFormat;
use bevy::tasks::AsyncComputeTaskPool;

use super::planner::StreamDecodeResult;
use super::*;
use crate::hardware_profile::{HardwareProfileState, HardwareTier};
use crate::render::bsp_loader::{
    LoadedMapAssets, MapVfsResource, TextureCache, decode_rgba, decode_rgba_from_vfs,
    read_vfs_texture_bytes,
};
use crate::render::coords::bevy_to_et_pos;
use crate::render::image_quality::{
    CACHED_TEX_FLAG_COMPRESSED_DDS, CachedTextureKind, MAX_COMPRESSED_DDS_BYTES, MAX_TEXTURE_DIM,
    MipFilterMode, RenderCvarState, TextureDiskCacheKey, TextureLoadFlags, TextureQuality,
    apply_picmip, build_downsampled_normal_mip_image, build_downsampled_orm_mip_image,
    build_downsampled_r8_mip_image, build_downsampled_rgba_mip_image,
    compress_normal_mip_image_bc5, compress_orm_mip_image_bc1, compress_rgba8_mip_image_bcn,
    effective_texture_vram_budget_mb, hash_file_metadata_sig, load_cached_texture,
    parse_compressed_dds, save_cached_texture_slice, streaming_base_dim_for_budget_mb,
    texture_disk_cache_dir,
};
use crate::render::material::Q3EnhancedMaterial;
use crate::render::multiview::MultiviewCamera;
use crate::render::presets::{RenderSettings, VisualPreset};
use crate::render::sky::SkyPortalCamera;

fn finish_streamed_image(mut image: Image, quality: TextureQuality, clamped: bool) -> Image {
    let has_mips = image.texture_descriptor.mip_level_count > 1;
    image.sampler = ImageSampler::Descriptor(quality.sampler_descriptor(clamped, has_mips));
    image.asset_usage = RenderAssetUsages::RENDER_WORLD;
    image
}

fn build_streamed_pbr_rgba_image(
    rgba: &image::RgbaImage,
    kind: SidecarMapKind,
    quality: TextureQuality,
    mip_filter: MipFilterMode,
    target_skip: u32,
    supports_bc: bool,
) -> Image {
    let image = match kind {
        SidecarMapKind::Normal => {
            let (img, _) = build_downsampled_normal_mip_image(rgba, mip_filter, target_skip);
            if supports_bc {
                compress_normal_mip_image_bc5(img)
            } else {
                img
            }
        }
        SidecarMapKind::Orm => {
            let img = build_downsampled_orm_mip_image(rgba, mip_filter, target_skip, None);
            if supports_bc {
                compress_orm_mip_image_bc1(img)
            } else {
                img
            }
        }
        SidecarMapKind::SingleChannelR8 => build_downsampled_r8_mip_image(rgba, target_skip),
    };
    finish_streamed_image(image, quality, false)
}

fn sidecar_kind_to_cache_kind(kind: SidecarMapKind) -> CachedTextureKind {
    match kind {
        SidecarMapKind::Normal => CachedTextureKind::Normal,
        SidecarMapKind::Orm => CachedTextureKind::Orm,
        SidecarMapKind::SingleChannelR8 => CachedTextureKind::Height,
    }
}

/// Decodes `vfs_path` (or a PBR sidecar [`StreamReloadSource`]) at `target_skip` mip levels for
/// [`update_texture_streaming_system`] (runs off-thread on [`AsyncComputeTaskPool`] whenever
/// available). Uses the persistent processed-texture disk cache when configured.
#[allow(clippy::too_many_arguments)]
fn build_streamed_mip_image(
    vfs: Option<&etgold_vfs::Vfs>,
    vfs_path: &str,
    reload_source: Option<&StreamReloadSource>,
    quality: TextureQuality,
    flags: TextureLoadFlags,
    clamped: bool,
    mip_filter: MipFilterMode,
    compressed_dds: bool,
    supports_bc: bool,
    target_skip: u32,
    full_width: u32,
    full_height: u32,
    disk_cache_dir: Option<&std::path::Path>,
    vfs_sig: u64,
    sidecar_packs_sig: u64,
) -> Option<Image> {
    let picmip = flags.picmip_levels(&quality);
    let promo_cache_key = disk_cache_dir.and_then(|_| {
        let (kind, entry_path, source_checksum) = match reload_source {
            Some(StreamReloadSource::SidecarFile { path, kind }) => (
                sidecar_kind_to_cache_kind(*kind),
                path.to_string_lossy().into_owned(),
                hash_file_metadata_sig(path),
            ),
            Some(StreamReloadSource::SidecarPack {
                base_key,
                suffix,
                kind,
                ..
            }) => (
                sidecar_kind_to_cache_kind(*kind),
                format!("{base_key}{suffix}"),
                sidecar_packs_sig,
            ),
            Some(StreamReloadSource::VfsPbr {
                vfs_path: pbr_path,
                kind,
            }) => (sidecar_kind_to_cache_kind(*kind), pbr_path.clone(), vfs_sig),
            None => (CachedTextureKind::Diffuse, vfs_path.to_owned(), vfs_sig),
        };
        (source_checksum != 0).then_some(TextureDiskCacheKey {
            source_checksum,
            entry_path,
            kind,
            picmip,
            mip_filter,
            mipmaps: flags.mipmaps,
            clamped,
            base_dim: 0,
            target_skip,
            supports_bc: compressed_dds || supports_bc,
            pbr_params_hash: 0,
        })
    });

    if let (Some(cache_dir), Some(key)) = (disk_cache_dir, promo_cache_key.as_ref())
        && let Some(cached) = load_cached_texture(cache_dir, key)
    {
        let sampler = quality.sampler_descriptor(clamped, cached.mip_level_count > 1);
        return Some(cached.into_bevy_image(sampler));
    }

    let built = build_streamed_mip_image_uncached(
        vfs,
        vfs_path,
        reload_source,
        quality,
        flags,
        clamped,
        mip_filter,
        compressed_dds,
        supports_bc,
        target_skip,
        picmip,
    )?;

    if let (Some(cache_dir), Some(key), Some(data)) = (
        disk_cache_dir,
        promo_cache_key.as_ref(),
        built.data.as_deref(),
    ) {
        let cache_flags = if compressed_dds {
            CACHED_TEX_FLAG_COMPRESSED_DDS
        } else {
            0
        };
        let _ = save_cached_texture_slice(
            cache_dir,
            key,
            built.texture_descriptor.format,
            built.texture_descriptor.size.width,
            built.texture_descriptor.size.height,
            built.texture_descriptor.mip_level_count,
            full_width.max(1),
            full_height.max(1),
            target_skip,
            cache_flags,
            data,
        );
    }

    Some(built)
}

#[allow(clippy::too_many_arguments)]
fn build_streamed_mip_image_uncached(
    vfs: Option<&etgold_vfs::Vfs>,
    vfs_path: &str,
    reload_source: Option<&StreamReloadSource>,
    quality: TextureQuality,
    flags: TextureLoadFlags,
    clamped: bool,
    mip_filter: MipFilterMode,
    compressed_dds: bool,
    supports_bc: bool,
    target_skip: u32,
    picmip: u32,
) -> Option<Image> {
    match reload_source {
        Some(StreamReloadSource::SidecarFile { path, kind }) => {
            let meta = std::fs::metadata(path).ok()?;
            if !meta.is_file() || meta.len() == 0 || meta.len() as usize > MAX_COMPRESSED_DDS_BYTES
            {
                return None;
            }
            let bytes = std::fs::read(path).ok()?;
            if compressed_dds
                && let Some(dds) = parse_compressed_dds(&bytes, false, MAX_TEXTURE_DIM)
            {
                let total_skip = picmip.saturating_add(target_skip);
                let has_mips = dds.mip_level_count.saturating_sub(total_skip) > 1;
                let sampler = quality.sampler_descriptor(false, has_mips);
                if let Some(img) =
                    dds.to_bevy_image(total_skip, sampler, RenderAssetUsages::RENDER_WORLD)
                {
                    return Some(img);
                }
            }
            let path_hint = path.to_string_lossy();
            let rgba = decode_rgba(&bytes, &path_hint)?;
            let rgba = apply_picmip(rgba, picmip);
            return Some(build_streamed_pbr_rgba_image(
                &rgba,
                *kind,
                quality,
                mip_filter,
                target_skip,
                supports_bc,
            ));
        }
        Some(StreamReloadSource::SidecarPack {
            packs,
            base_key,
            suffix,
            kind,
        }) => {
            let rgba = packs.resolve(base_key, suffix)?;
            let rgba = apply_picmip(rgba, picmip);
            return Some(build_streamed_pbr_rgba_image(
                &rgba,
                *kind,
                quality,
                mip_filter,
                target_skip,
                supports_bc,
            ));
        }
        Some(StreamReloadSource::VfsPbr {
            vfs_path: pbr_path,
            kind,
        }) => {
            let vfs = vfs?;
            if compressed_dds
                && let Some((resolved, bytes)) = read_vfs_texture_bytes(vfs, pbr_path)
                && resolved.to_ascii_lowercase().ends_with(".dds")
                && let Some(dds) = parse_compressed_dds(&bytes, false, MAX_TEXTURE_DIM)
            {
                let total_skip = picmip.saturating_add(target_skip);
                let has_mips = dds.mip_level_count.saturating_sub(total_skip) > 1;
                let sampler = quality.sampler_descriptor(false, has_mips);
                if let Some(img) =
                    dds.to_bevy_image(total_skip, sampler, RenderAssetUsages::RENDER_WORLD)
                {
                    return Some(img);
                }
            }
            let rgba = decode_rgba_from_vfs(vfs, pbr_path)?;
            let rgba = apply_picmip(rgba, picmip);
            return Some(build_streamed_pbr_rgba_image(
                &rgba,
                *kind,
                quality,
                mip_filter,
                target_skip,
                supports_bc,
            ));
        }
        None => {}
    }

    let vfs = vfs?;
    if compressed_dds
        && let Some((resolved, bytes)) = read_vfs_texture_bytes(vfs, vfs_path)
        && resolved.to_ascii_lowercase().ends_with(".dds")
        && let Some(dds) = parse_compressed_dds(&bytes, true, MAX_TEXTURE_DIM)
    {
        let total_skip = picmip.saturating_add(target_skip);
        let has_mips = dds.mip_level_count.saturating_sub(total_skip) > 1;
        let sampler = quality.sampler_descriptor(clamped, has_mips);
        if let Some(img) = dds.to_bevy_image(total_skip, sampler, RenderAssetUsages::RENDER_WORLD) {
            return Some(img);
        }
    }

    let rgba = decode_rgba_from_vfs(vfs, vfs_path)?;
    let has_alpha = rgba.pixels().any(|p| p.0[3] < 255);
    let rgba = apply_picmip(rgba, picmip);
    let image = build_downsampled_rgba_mip_image(
        &rgba,
        TextureFormat::Rgba8UnormSrgb,
        flags.mipmaps,
        clamped,
        mip_filter,
        target_skip,
    );
    let image = if supports_bc {
        compress_rgba8_mip_image_bcn(image, has_alpha)
    } else {
        image
    };
    Some(finish_streamed_image(image, quality, clamped))
}

/// Per-frame distance-based HD texture mip streaming system.
///
/// Runs in `PostUpdate` after `TransformSystems::Propagate`:
/// - Incrementally updates the O(1) image→material reverse index from `AssetEvent`s and executes
///   a single deferred rebind pass for images mutated on the previous frame (after
///   `prepare_assets::<GpuImage>` has installed the new GPU texture view and sampler).
/// - Polls completed background mip decode tasks and swaps promoted/demoted textures into
///   `Assets<Image>`.
/// - Throttles residency planning (~10 Hz cadence, or immediately on camera cluster change, >64u
///   camera move, or budget/settings change) with per-cell PVS visibility cached by camera cluster.
/// - Completely bypassed in `VisualPreset::Classic` (and never touches `nomipmaps`/`nopicmip`).
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
pub fn update_texture_streaming_system(
    time: Res<Time>,
    settings: Res<RenderSettings>,
    cvars: Res<RenderCvarState>,
    hardware_profile: Option<Res<HardwareProfileState>>,
    loaded_map: Option<Res<LoadedMapAssets>>,
    vfs_res: Option<Res<MapVfsResource>>,
    mut texture_cache: Option<ResMut<TextureCache>>,
    camera_query: Query<
        (&GlobalTransform, &Camera),
        (
            With<Camera3d>,
            Without<SkyPortalCamera>,
            Without<MultiviewCamera>,
        ),
    >,
    mut streaming: ResMut<TextureStreamingState>,
    mut images: ResMut<Assets<Image>>,
    mut q3_materials: Option<ResMut<Assets<Q3EnhancedMaterial>>>,
    mut std_materials: Option<ResMut<Assets<StandardMaterial>>>,
    (image_events, q3_events, std_events): (
        Option<Res<Messages<AssetEvent<Image>>>>,
        Option<Res<Messages<AssetEvent<Q3EnhancedMaterial>>>>,
        Option<Res<Messages<AssetEvent<StandardMaterial>>>>,
    ),
    (mut image_cursor, mut q3_cursor, mut std_cursor): (
        Local<MessageCursor<AssetEvent<Image>>>,
        Local<MessageCursor<AssetEvent<Q3EnhancedMaterial>>>,
        Local<MessageCursor<AssetEvent<StandardMaterial>>>,
    ),
) {
    // Fast path when no textures are registered for streaming (e.g. Classic mode or stock-only
    // maps without HD pack): avoid deref-muting `ResMut<TextureStreamingState>` every frame while
    // keeping asset-event cursors drained so events never pile up.
    let has_late_entries = texture_cache
        .as_deref()
        .is_some_and(|c| c.has_pending_stream_entries());
    if streaming.entries.is_empty()
        && streaming.in_flight.is_empty()
        && streaming.pending_rebind_images.is_empty()
        && !has_late_entries
    {
        if let Some(ev_msgs) = image_events.as_deref() {
            let _ = image_cursor.read(ev_msgs).count();
        }
        if let Some(q3_mats) = q3_materials.as_deref()
            && q3_events
                .as_deref()
                .is_some_and(|evs| !q3_cursor.is_empty(evs))
        {
            streaming
                .material_index
                .sync_q3(q3_mats, q3_events.as_deref(), &mut q3_cursor);
        }
        if let Some(std_mats) = std_materials.as_deref()
            && std_events
                .as_deref()
                .is_some_and(|evs| !std_cursor.is_empty(evs))
        {
            streaming
                .material_index
                .sync_std(std_mats, std_events.as_deref(), &mut std_cursor);
        }
        return;
    }

    let streaming = &mut *streaming;

    // 0a. Keep the O(1) image->material reverse index incrementally synced every frame so
    // double-buffered `AssetEvent` messages are never missed.
    if let Some(q3_mats) = q3_materials.as_deref() {
        streaming
            .material_index
            .sync_q3(q3_mats, q3_events.as_deref(), &mut q3_cursor);
    }
    if let Some(std_mats) = std_materials.as_deref() {
        streaming
            .material_index
            .sync_std(std_mats, std_events.as_deref(), &mut std_cursor);
    }

    // 0b. Drain any late-loaded world/shader HD textures and sync non-streamed PBR VRAM usage
    // against `r_textureVramBudgetMb`.
    if let Some(cache) = texture_cache.as_deref_mut() {
        let late = cache.take_pending_stream_entries();
        if !late.is_empty() {
            let empty_bounds = HashMap::new();
            streaming.register_pending(late, &empty_bounds);
        }
        streaming.set_fixed_pbr_vram_bytes(cache.fixed_pbr_vram_bytes());
    }

    // 0c. Single deferred rebind pass for images mutated on the previous frame now that Bevy's
    // `prepare_assets::<GpuImage>` is guaranteed to have installed the new `wgpu::TextureView`
    // and sampler (`ErasedRenderAssetPlugin::<MeshMaterial3d<M>>` has no PrepareAssets ordering
    // dependency on `GpuImage`, so same-frame rebinds raced and caused double re-preparation).
    let prev_rebinds = std::mem::take(&mut streaming.pending_rebind_images);
    if !prev_rebinds.is_empty() {
        streaming.material_index.rebind_for_images(
            &prev_rebinds,
            q3_materials.as_deref_mut(),
            std_materials.as_deref_mut(),
        );
    }

    if streaming.entries.is_empty() && streaming.in_flight.is_empty() {
        if let Some(ev_msgs) = image_events.as_deref() {
            let _ = image_cursor.read(ev_msgs).count();
        }
        return;
    }

    let mut mutated_images: HashSet<AssetId<Image>> = HashSet::new();

    // 1. Poll completed background decode tasks.
    if !streaming.in_flight.is_empty() {
        let mut still_running = Vec::with_capacity(streaming.in_flight.len());
        let tasks = std::mem::take(&mut streaming.in_flight);
        for mut task in tasks {
            if let Some(done) = bevy::tasks::futures::check_ready(&mut task) {
                let handle = streaming
                    .entries
                    .get(&done.asset_id)
                    .map(|e| e.handle.clone());
                if let Some(new_image) = done.image
                    && let Some(handle) = handle
                    && let Some(mut slot) = images.get_mut(&handle)
                {
                    *slot = new_image;
                    mutated_images.insert(done.asset_id);
                    streaming.mark_transition_complete(done.asset_id, done.target_skip);
                } else if let Some(entry) = streaming.entries.get_mut(&done.asset_id) {
                    entry.in_flight_target_skip = None;
                }
            } else {
                still_running.push(task);
            }
        }
        streaming.in_flight = still_running;
    }

    // 2. Prune entries whose image assets were evicted (event-driven O(evicted) when `AssetEvent`
    // messages are available, avoiding an O(N) `entries.retain` walk every frame).
    let mut pruned_any = false;
    if let Some(ev_msgs) = image_events.as_deref() {
        for ev in image_cursor.read(ev_msgs) {
            if let AssetEvent::Removed { id } | AssetEvent::Unused { id } = *ev
                && streaming.remove_entry(id)
            {
                pruned_any = true;
            }
        }
    } else {
        let mut removed_tail_bytes = 0usize;
        let entries = &mut streaming.entries;
        let reload_sources = &mut streaming.reload_sources;
        let cell_pvs_cache = &mut streaming.cell_pvs_cache;
        entries.retain(|id, entry| {
            let alive = images.get(&entry.handle).is_some();
            if !alive {
                if let Some(ref tail) = entry.demoted_tail {
                    removed_tail_bytes = removed_tail_bytes.saturating_add(tail.memory_bytes());
                }
                reload_sources.remove(id);
                cell_pvs_cache.remove(id);
                pruned_any = true;
            }
            alive
        });
        streaming.cold_tail_bytes = streaming.cold_tail_bytes.saturating_sub(removed_tail_bytes);
        if pruned_any {
            streaming.plan_dirty = true;
        }
    }
    if streaming.entries.is_empty() {
        if pruned_any {
            let budget_bytes = streaming.stats.budget_bytes;
            streaming.refresh_stats(budget_bytes);
        }
        streaming.pending_rebind_images.extend(mutated_images);
        return;
    }

    let dt = time.delta_secs().clamp(0.0, 0.25);
    let quality = cvars.texture;

    let active_cam_tf = camera_query
        .iter()
        .find_map(|(tf, cam)| cam.is_active.then_some(tf))
        .or_else(|| camera_query.iter().next().map(|(tf, _)| tf));
    if let Some(cam_tf) = active_cam_tf {
        let cam_pos = cam_tf.translation();
        let tier = hardware_profile
            .as_deref()
            .map_or(HardwareTier::High, |hp| hp.recommendation.tier);
        let budget_mb = effective_texture_vram_budget_mb(cvars.texture_vram_budget_mb, tier);
        let budget_bytes = (budget_mb as u64) * 1024 * 1024;
        let enabled = cvars.texture_streaming && settings.preset != VisualPreset::Classic;
        if enabled {
            streaming.sync_base_dim(streaming_base_dim_for_budget_mb(budget_mb));
        }

        let bsp = loaded_map.as_deref().and_then(|m| m.bsp.as_deref());
        let cam_cluster = bsp.map_or(-1, |b| b.point_cluster(bevy_to_et_pos(cam_pos)));
        let pvs_check = |clusters: &[i32]| -> bool {
            let Some(bsp) = bsp else {
                return true;
            };
            if cam_cluster < 0 || clusters.is_empty() {
                return true;
            }
            clusters
                .iter()
                .any(|&c| bsp.is_cluster_visible(cam_cluster, c))
        };

        let actions = streaming.plan_frame_actions_throttled(
            cam_pos,
            cam_cluster,
            dt,
            budget_bytes,
            enabled,
            pvs_check,
        );
        if !actions.is_empty() {
            let vfs = vfs_res.as_deref().map(|r| Arc::clone(&r.vfs));
            let disk_cache_dir = texture_cache
                .as_deref()
                .and_then(|c| c.disk_cache_dir().map(PathBuf::from))
                .or_else(|| {
                    vfs.as_deref()
                        .and_then(|v| texture_disk_cache_dir(&v.config().home_path))
                });
            let vfs_sig = texture_cache
                .as_deref()
                .and_then(|c| vfs.as_deref().map(|v| c.effective_vfs_sig(v)))
                .unwrap_or(0);
            let sidecar_packs_sig = texture_cache
                .as_deref()
                .map_or(0, TextureCache::sidecar_packs_hash);
            for action in actions {
                let (StreamAction::Demote {
                    asset_id,
                    target_skip,
                }
                | StreamAction::Promote {
                    asset_id,
                    target_skip,
                }) = action;
                if matches!(action, StreamAction::Demote { .. }) {
                    // Fast zero-decode path when we hold a shared or disk-cached base-mip tail.
                    let fast_img = streaming.entries.get(&asset_id).and_then(|entry| {
                        let tail = entry.demoted_tail.as_ref()?;
                        if tail.mip_skip != target_skip {
                            return None;
                        }
                        let sampler =
                            quality.sampler_descriptor(entry.clamped, tail.mip_level_count > 1);
                        let img = tail.to_bevy_image(sampler)?;
                        Some((entry.handle.clone(), img))
                    });
                    if let Some((handle, demoted_img)) = fast_img {
                        if let Some(mut slot) = images.get_mut(&handle) {
                            *slot = demoted_img;
                            mutated_images.insert(asset_id);
                        }
                        streaming.mark_transition_complete(asset_id, target_skip);
                        continue;
                    }
                }
                let reload_source = streaming.reload_sources.get(&asset_id).cloned();
                let needs_vfs = matches!(
                    reload_source,
                    None | Some(StreamReloadSource::VfsPbr { .. })
                );
                if needs_vfs && vfs.is_none() {
                    continue;
                }
                let (
                    vfs_path,
                    flags,
                    clamped,
                    mip_filter,
                    compressed_dds,
                    supports_bc,
                    full_w,
                    full_h,
                ) = {
                    let Some(entry) = streaming.entries.get_mut(&asset_id) else {
                        continue;
                    };
                    entry.in_flight_target_skip = Some(target_skip);
                    let supports_bc = matches!(
                        entry.format,
                        TextureFormat::Bc1RgbaUnorm
                            | TextureFormat::Bc1RgbaUnormSrgb
                            | TextureFormat::Bc3RgbaUnorm
                            | TextureFormat::Bc3RgbaUnormSrgb
                            | TextureFormat::Bc5RgUnorm
                            | TextureFormat::Bc7RgbaUnorm
                            | TextureFormat::Bc7RgbaUnormSrgb
                    );
                    (
                        entry.vfs_path.clone(),
                        entry.flags,
                        entry.clamped,
                        entry.mip_filter,
                        entry.compressed_dds,
                        supports_bc,
                        entry.full_width,
                        entry.full_height,
                    )
                };
                let vfs_clone = vfs.clone();
                let cache_dir_clone = disk_cache_dir.clone();
                let decode = move || {
                    build_streamed_mip_image(
                        vfs_clone.as_deref(),
                        &vfs_path,
                        reload_source.as_ref(),
                        quality,
                        flags,
                        clamped,
                        mip_filter,
                        compressed_dds,
                        supports_bc,
                        target_skip,
                        full_w,
                        full_h,
                        cache_dir_clone.as_deref(),
                        vfs_sig,
                        sidecar_packs_sig,
                    )
                };
                if let Some(pool) = AsyncComputeTaskPool::try_get() {
                    streaming.in_flight.push(pool.spawn(async move {
                        StreamDecodeResult {
                            asset_id,
                            target_skip,
                            image: decode(),
                        }
                    }));
                } else if let Some(img) = decode() {
                    if let Some(handle) = streaming.entries.get(&asset_id).map(|e| e.handle.clone())
                        && let Some(mut slot) = images.get_mut(&handle)
                    {
                        *slot = img;
                        mutated_images.insert(asset_id);
                    }
                    streaming.mark_transition_complete(asset_id, target_skip);
                } else if let Some(entry) = streaming.entries.get_mut(&asset_id) {
                    entry.in_flight_target_skip = None;
                }
            }
        }
    }

    // Queue mutated images for the single deferred rebind pass on the next frame (after
    // `prepare_assets::<GpuImage>` finishes installing the updated GPU texture views).
    streaming.pending_rebind_images.extend(mutated_images);
}
