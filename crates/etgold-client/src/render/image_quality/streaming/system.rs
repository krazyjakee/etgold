//! The per-frame streaming system: polls background mip decodes, applies the planner's
//! promote / demote decisions to `Assets<Image>` and rebinds the affected materials (#18).

use super::*;

/// Decodes `vfs_path` from `vfs` at `target_skip` mip levels for
/// [`update_texture_streaming_system`] (runs off-thread on [`AsyncComputeTaskPool`] whenever
/// available, `#18`).
#[allow(clippy::too_many_arguments)]
fn build_streamed_mip_image(
    vfs: &etgold_vfs::Vfs,
    vfs_path: &str,
    quality: TextureQuality,
    flags: TextureLoadFlags,
    clamped: bool,
    mip_filter: MipFilterMode,
    compressed_dds: bool,
    target_skip: u32,
) -> Option<Image> {
    let picmip = flags.picmip_levels(&quality);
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
    let rgba = apply_picmip(rgba, picmip);
    let full_img = build_texture_image_with_filter(
        &rgba,
        TextureFormat::Rgba8UnormSrgb,
        flags.mipmaps,
        clamped,
        mip_filter,
    );
    let full_w = full_img.texture_descriptor.size.width;
    let full_h = full_img.texture_descriptor.size.height;
    let full_data = full_img.data?;
    let (w, h, mip_count, sliced) = if target_skip == 0 {
        (
            full_w,
            full_h,
            full_img.texture_descriptor.mip_level_count,
            full_data,
        )
    } else {
        slice_uncompressed_mip_chain(full_w, full_h, 4, &full_data, target_skip)?
    };
    let mut image = Image::new_uninit(
        Extent3d {
            width: w,
            height: h,
            depth_or_array_layers: 1,
        },
        TextureDimension::D2,
        TextureFormat::Rgba8UnormSrgb,
        RenderAssetUsages::RENDER_WORLD,
    );
    image.texture_descriptor.mip_level_count = mip_count;
    image.sampler = ImageSampler::Descriptor(quality.sampler_descriptor(clamped, mip_count > 1));
    image.data = Some(sliced);
    Some(image)
}

/// Marks every [`Q3EnhancedMaterial`] and [`StandardMaterial`] referencing an
/// image in `mutated_images` as modified so Bevy 0.20 rebuilds its GPU bind group with the
/// promoted/demoted `wgpu::TextureView` (#18).
///
/// Bevy's `PreparedMaterial` only re-prepares material bind groups on `AssetEvent::Modified` for
/// the material itself (not `AssetEvent<Image>`), so mutating `Assets<Image>` alone leaves world
/// surfaces pinned to the initial reduced base-mip texture view.
fn rebind_materials_for_images(
    mutated_images: &HashSet<AssetId<Image>>,
    q3_materials: Option<&mut Assets<Q3EnhancedMaterial>>,
    std_materials: Option<&mut Assets<StandardMaterial>>,
) {
    if mutated_images.is_empty() {
        return;
    }
    if let Some(q3_mats) = q3_materials {
        let dirty: Vec<AssetId<Q3EnhancedMaterial>> = q3_mats
            .iter()
            .filter_map(|(id, mat)| {
                let hits = [
                    mat.base.base_color_texture.as_ref(),
                    mat.extension.layer0_texture.as_ref(),
                    mat.extension.layer1_texture.as_ref(),
                    mat.extension.layer2_texture.as_ref(),
                ]
                .into_iter()
                .flatten()
                .any(|h| mutated_images.contains(&h.id()));
                hits.then_some(id)
            })
            .collect();
        for id in dirty {
            let _ = q3_mats.get_mut(id);
        }
    }
    if let Some(std_mats) = std_materials {
        let dirty: Vec<AssetId<StandardMaterial>> = std_mats
            .iter()
            .filter_map(|(id, mat)| {
                mat.base_color_texture
                    .as_ref()
                    .is_some_and(|h| mutated_images.contains(&h.id()))
                    .then_some(id)
            })
            .collect();
        for id in dirty {
            let _ = std_mats.get_mut(id);
        }
    }
}

/// Per-frame distance-based HD texture mip streaming system (#18).
///
/// Runs in `PostUpdate` after `TransformSystems::Propagate`:
/// - Polls completed background mip decode tasks and swaps promoted/demoted textures into
///   `Assets<Image>`.
/// - Evaluates camera distance & BSP PVS visibility to promote close HD textures within the
///   hardware-tier/user VRAM budget (`r_textureVramBudgetMb`) and demote distant/off-PVS textures.
/// - Re-marks referencing materials as modified whenever an image or its sampler changes so Bevy
///   rebinds the updated GPU texture view and sampler.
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
) {
    let streaming = &mut *streaming;

    // 0. Drain any late-loaded world/shader HD textures registered after initial map commit so
    // they can never stay orphaned at their reduced base mip.
    if let Some(cache) = texture_cache.as_deref_mut() {
        let late = cache.take_pending_stream_entries();
        if !late.is_empty() {
            let empty_bounds = HashMap::new();
            streaming.register_pending(late, &empty_bounds);
        }
    }

    // Rebind materials for images mutated on the previous frame now that Bevy's
    // `prepare_assets::<GpuImage>` is guaranteed to have installed the new `wgpu::TextureView`
    // and sampler (`ErasedRenderAssetPlugin::<MeshMaterial3d<M>>` has no PrepareAssets ordering
    // dependency on `GpuImage`, so same-frame material re-prepares can race it).
    let prev_rebinds = std::mem::take(&mut streaming.pending_rebind_images);
    if !prev_rebinds.is_empty() {
        rebind_materials_for_images(
            &prev_rebinds,
            q3_materials.as_deref_mut(),
            std_materials.as_deref_mut(),
        );
    }

    if streaming.entries.is_empty() && streaming.in_flight.is_empty() {
        return;
    }

    let mut mutated_images: HashSet<AssetId<Image>> = HashSet::new();

    // 1. Poll completed background decode tasks.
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

    // 2. Prune entries whose image assets were evicted on map switch / unload.
    let mut removed_tail_bytes = 0usize;
    streaming.entries.retain(|_, entry| {
        let alive = images.get(&entry.handle).is_some();
        if !alive && let Some(ref tail) = entry.demoted_tail {
            removed_tail_bytes = removed_tail_bytes.saturating_add(tail.data.len());
        }
        alive
    });
    streaming.cold_tail_bytes = streaming.cold_tail_bytes.saturating_sub(removed_tail_bytes);
    if streaming.entries.is_empty() {
        let budget_bytes = streaming.stats.budget_bytes;
        streaming.refresh_stats(budget_bytes);
        if !mutated_images.is_empty() {
            rebind_materials_for_images(
                &mutated_images,
                q3_materials.as_deref_mut(),
                std_materials.as_deref_mut(),
            );
            streaming.pending_rebind_images.extend(mutated_images);
        }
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

        let actions = streaming.plan_frame_actions(cam_pos, dt, budget_bytes, enabled, pvs_check);
        if !actions.is_empty() {
            let vfs = vfs_res.as_deref().map(|r| Arc::clone(&r.vfs));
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
                    // Fast zero-I/O path when we hold the compact reduced base-mip tail.
                    let fast_img = streaming.entries.get(&asset_id).and_then(|entry| {
                        let tail = entry.demoted_tail.as_ref()?;
                        (tail.mip_skip == target_skip).then(|| {
                            let sampler =
                                quality.sampler_descriptor(entry.clamped, tail.mip_level_count > 1);
                            (entry.handle.clone(), tail.to_bevy_image(sampler))
                        })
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
                let Some(ref vfs_arc) = vfs else {
                    continue;
                };
                let (vfs_path, flags, clamped, mip_filter, compressed_dds) = {
                    let Some(entry) = streaming.entries.get_mut(&asset_id) else {
                        continue;
                    };
                    entry.in_flight_target_skip = Some(target_skip);
                    (
                        entry.vfs_path.clone(),
                        entry.flags,
                        entry.clamped,
                        entry.mip_filter,
                        entry.compressed_dds,
                    )
                };
                let vfs_clone = Arc::clone(vfs_arc);
                let decode = move || {
                    build_streamed_mip_image(
                        &vfs_clone,
                        &vfs_path,
                        quality,
                        flags,
                        clamped,
                        mip_filter,
                        compressed_dds,
                        target_skip,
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

    if !mutated_images.is_empty() {
        rebind_materials_for_images(
            &mutated_images,
            q3_materials.as_deref_mut(),
            std_materials.as_deref_mut(),
        );
        streaming.pending_rebind_images.extend(mutated_images);
    }
}
