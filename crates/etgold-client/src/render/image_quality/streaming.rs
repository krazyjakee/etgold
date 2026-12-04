//! Distance / PVS driven HD texture mip streaming within the VRAM budget (#18).

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;

use bevy::asset::RenderAssetUsages;
use bevy::ecs::message::MessageCursor;
use bevy::image::{ImageSampler, ImageSamplerDescriptor};
use bevy::render::render_resource::{Extent3d, TextureDimension, TextureFormat};
use bevy::tasks::{AsyncComputeTaskPool, Task};

use crate::hardware_profile::{HardwareProfileState, HardwareTier};
use crate::render::bsp_loader::{
    LoadedMapAssets, MapVfsResource, TextureCache, decode_rgba, decode_rgba_from_vfs,
    read_vfs_texture_bytes,
};
use crate::render::coords::bevy_to_et_pos;
use crate::render::material::Q3EnhancedMaterial;
use crate::render::multiview::MultiviewCamera;
use crate::render::presets::{RenderSettings, VisualPreset};
use crate::render::sky::SkyPortalCamera;
use crate::render::visual_lab::assets::CosmeticSidecarPacks;

use super::*;

mod system;

pub use system::update_texture_streaming_system;

/// World-space bounding sphere and BSP PVS clusters of a surface group referencing a streamed HD
/// texture (#18).
#[derive(Debug, Clone)]
pub struct StreamSurfaceBound {
    /// Bounding sphere center in Bevy world space.
    pub center: Vec3,
    /// Bounding sphere radius in Bevy/Quake units.
    pub radius: f32,
    /// Sorted unique BSP PVS clusters touching this surface group (empty = always visible).
    pub clusters: Vec<i32>,
}

/// Backing storage for a compact reduced base-mip tail used for fast demotion (#18, #112).
#[derive(Debug, Clone)]
pub enum StreamedMipTailData {
    /// Single flat shared byte buffer (`Arc<[u8]>`), avoiding `Arc<Vec<u8>>` double-indirection
    /// and spare capacity while sharing one allocation across cache and streaming entries.
    Shared(Arc<[u8]>),
    /// Pre-built `.etx` file already persisted in the on-disk texture cache: zero extra RAM copy
    /// at map load; demotion reads the verified mip chain directly from disk (#112).
    DiskCached { path: PathBuf, key_digest: [u8; 16] },
}

/// Compact reduced base-mip tail retained (within [`STREAMING_COLD_TAIL_BUDGET_BYTES`], or backed
/// by an on-disk `.etx` cache file) so demoting a texture back down to its distant base mip needs
/// zero VFS decoding or mip generation (#18, #112).
#[derive(Debug, Clone)]
pub struct StreamedMipTail {
    /// Width of the reduced base mip level.
    pub width: u32,
    /// Height of the reduced base mip level.
    pub height: u32,
    /// Number of mip levels in [`Self::data`].
    pub mip_level_count: u32,
    /// GPU texture format.
    pub format: TextureFormat,
    /// Top mip levels skipped relative to full resolution.
    pub mip_skip: u32,
    /// Shared byte slice or on-disk `.etx` reference.
    pub data: StreamedMipTailData,
}

impl StreamedMipTail {
    /// Wraps an already-shared flat byte slice (`Arc<[u8]>`) without cloning its bytes (#112).
    #[must_use]
    pub const fn from_shared_bytes(
        width: u32,
        height: u32,
        mip_level_count: u32,
        format: TextureFormat,
        mip_skip: u32,
        data: Arc<[u8]>,
    ) -> Self {
        Self {
            width,
            height,
            mip_level_count,
            format,
            mip_skip,
            data: StreamedMipTailData::Shared(data),
        }
    }

    /// Creates a zero-RAM-copy tail backed by an already-persisted `.etx` cache file (#112).
    #[must_use]
    pub const fn from_disk_cache(
        width: u32,
        height: u32,
        mip_level_count: u32,
        format: TextureFormat,
        mip_skip: u32,
        path: PathBuf,
        key_digest: [u8; 16],
    ) -> Self {
        Self {
            width,
            height,
            mip_level_count,
            format,
            mip_skip,
            data: StreamedMipTailData::DiskCached { path, key_digest },
        }
    }

    /// Resident CPU RAM bytes retained by this tail (`0` for [`StreamedMipTailData::DiskCached`]).
    #[must_use]
    pub fn memory_bytes(&self) -> usize {
        match &self.data {
            StreamedMipTailData::Shared(bytes) => bytes.len(),
            StreamedMipTailData::DiskCached { .. } => 0,
        }
    }

    /// Returns the shared byte slice when this tail is RAM-backed (`None` when disk-cached).
    #[must_use]
    pub fn shared_bytes(&self) -> Option<&Arc<[u8]>> {
        match &self.data {
            StreamedMipTailData::Shared(bytes) => Some(bytes),
            StreamedMipTailData::DiskCached { .. } => None,
        }
    }

    /// Builds a GPU-only Bevy [`Image`] from this reduced mip tail (returns `None` when a
    /// disk-cached `.etx` file was removed or corrupted externally so callers fall back to VFS).
    #[must_use]
    pub fn to_bevy_image(&self, sampler: ImageSamplerDescriptor) -> Option<Image> {
        let bytes = match &self.data {
            StreamedMipTailData::Shared(shared) => shared.to_vec(),
            StreamedMipTailData::DiskCached { path, key_digest } => {
                let cached = load_cached_texture_at_path(path, *key_digest)?;
                if cached.width != self.width
                    || cached.height != self.height
                    || cached.mip_level_count != self.mip_level_count
                    || cached.format != self.format
                {
                    return None;
                }
                cached.data
            }
        };
        let mut image = Image::new_uninit(
            Extent3d {
                width: self.width,
                height: self.height,
                depth_or_array_layers: 1,
            },
            TextureDimension::D2,
            self.format,
            RenderAssetUsages::RENDER_WORLD,
        );
        image.texture_descriptor.mip_level_count = self.mip_level_count;
        image.sampler = ImageSampler::Descriptor(sampler);
        image.data = Some(bytes);
        Some(image)
    }
}

/// Channel / mip-generation semantics for a streamed PBR sidecar map (#120).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SidecarMapKind {
    /// Tangent-space linear normal map (`Rgba8Unorm` renormalized mips or BC5/BC7 `.dds`).
    Normal,
    /// Linear glTF ORM / metallic-roughness map (`Rgba8Unorm` or BC7/BC3/BC1 `.dds`).
    Orm,
    /// Single-channel linear height or occlusion map (`R8Unorm` or BC `.dds`).
    SingleChannelR8,
}

/// Reload source for promoting a streamed PBR sidecar map when it is not a standard VFS sRGB
/// diffuse texture (#120).
#[derive(Debug, Clone)]
pub enum StreamReloadSource {
    /// VFS linear PBR override (`<base>_n` or `<base>_r`).
    VfsPbr {
        vfs_path: String,
        kind: SidecarMapKind,
    },
    /// Loose cosmetic PBR sidecar file on disk (`<homepath>/etgold_pbr/...`).
    SidecarFile { path: PathBuf, kind: SidecarMapKind },
    /// Cosmetic PBR sidecar packaged inside indexed `.pk3` packs.
    SidecarPack {
        packs: Arc<CosmeticSidecarPacks>,
        base_key: String,
        suffix: &'static str,
        kind: SidecarMapKind,
    },
}

/// Deferred registration emitted during off-thread map texture decoding and adopted into
/// [`TextureStreamingState`] when the map commits on the main thread (#18).
#[derive(Debug, Clone)]
pub struct PendingStreamRegistration {
    /// Image asset handle shared with world/model materials.
    pub handle: Handle<Image>,
    /// Original VFS texture path for on-demand mip-0 promotion.
    pub vfs_path: String,
    /// Normalized shader/texture stem used to bind spatial world surface bounds.
    pub normalized_key: String,
    /// Full (post-`r_picmip`) width at mip 0.
    pub full_width: u32,
    /// Full (post-`r_picmip`) height at mip 0.
    pub full_height: u32,
    /// GPU texture format (`Rgba8UnormSrgb`, `Bc7RgbaUnormSrgb`, ...).
    pub format: TextureFormat,
    /// Address mode (`ClampToEdge` vs `Repeat`).
    pub clamped: bool,
    /// Per-shader `nopicmip` / `nomipmaps` flags.
    pub flags: TextureLoadFlags,
    /// Mipmap filter used when decoding mip 0 on demand.
    pub mip_filter: MipFilterMode,
    /// `true` when the VFS source is a GPU block-compressed `.dds`.
    pub compressed_dds: bool,
    /// Initial mip skip currently uploaded on the GPU.
    pub current_mip_skip: u32,
    /// Target distant base mip skip.
    pub base_mip_skip: u32,
    /// Optional reduced base-mip backup for instant demotion.
    pub demoted_tail: Option<StreamedMipTail>,
    /// Optional non-diffuse reload source for streamed PBR sidecar maps (#120).
    pub reload_source: Option<StreamReloadSource>,
}

/// Live streaming residency record for one HD texture (`max(w, h) > base_dim`, `#18`).
#[derive(Debug, Clone)]
pub struct TextureStreamEntry {
    /// Handle to the live Bevy [`Image`] asset.
    pub handle: Handle<Image>,
    /// Original VFS texture path for async promotion decodes.
    pub vfs_path: String,
    /// Full (post-`r_picmip`) width at mip 0.
    pub full_width: u32,
    /// Full (post-`r_picmip`) height at mip 0.
    pub full_height: u32,
    /// GPU texture format.
    pub format: TextureFormat,
    /// Address mode (`ClampToEdge` vs `Repeat`).
    pub clamped: bool,
    /// Per-shader mip policy (`allow_picmip && mipmaps` for all streamed textures).
    pub flags: TextureLoadFlags,
    /// Mipmap filter used during on-demand promotion.
    pub mip_filter: MipFilterMode,
    /// Whether the source texture is a GPU block-compressed `.dds`.
    pub compressed_dds: bool,
    /// Currently resident GPU mip skip (`0` = full resolution, `>= 1` = reduced base mip).
    pub current_mip_skip: u32,
    /// Distant base mip skip under the active VRAM budget tier.
    pub base_mip_skip: u32,
    /// World-space surface bounding spheres and PVS clusters referencing this texture.
    pub bounds: Vec<StreamSurfaceBound>,
    /// Last evaluated distance from the active camera to the nearest visible surface bound.
    pub last_distance: f32,
    /// Whether any surface referencing this texture was in the active camera PVS last frame.
    pub last_in_pvs: bool,
    /// Remaining anti-thrash cooldown seconds before an opposite transition may fire.
    pub cooldown_remaining: f32,
    /// Optional reduced base-mip backup for instant demotion.
    pub demoted_tail: Option<StreamedMipTail>,
    /// Target mip skip of an in-flight async decode task, if any.
    pub in_flight_target_skip: Option<u32>,
}

impl TextureStreamEntry {
    /// Estimated GPU VRAM bytes occupied at mip skip `skip`.
    #[must_use]
    pub fn vram_bytes_at_skip(&self, skip: u32) -> u64 {
        estimate_texture_vram_bytes(
            self.full_width,
            self.full_height,
            self.format,
            self.flags.mipmaps,
            skip,
        )
    }

    /// Estimated GPU VRAM bytes currently resident on the GPU.
    #[must_use]
    pub fn resident_vram_bytes(&self) -> u64 {
        self.vram_bytes_at_skip(self.current_mip_skip)
    }

    /// Evaluates `(nearest_distance, in_pvs)` relative to `cam_pos` and a PVS visibility predicate.
    #[must_use]
    pub fn evaluate_visibility(
        &self,
        cam_pos: Vec3,
        pvs_visible: &impl Fn(&[i32]) -> bool,
    ) -> (f32, bool) {
        if self.bounds.is_empty() {
            // Dynamic/unbounded textures (e.g. props/models) stay eligible near the camera.
            return (256.0, true);
        }
        let mut best_vis_dist = f32::INFINITY;
        let mut any_in_pvs = false;
        let mut best_any_dist = f32::INFINITY;
        for b in &self.bounds {
            let d = (cam_pos.distance(b.center) - b.radius).max(0.0);
            if d < best_any_dist {
                best_any_dist = d;
            }
            if b.clusters.is_empty() || pvs_visible(&b.clusters) {
                any_in_pvs = true;
                if d < best_vis_dist {
                    best_vis_dist = d;
                }
            }
        }
        if any_in_pvs {
            (best_vis_dist, true)
        } else {
            (best_any_dist, false)
        }
    }

    /// Computes desired mip skip for `(distance, in_pvs)` with a wide distance hysteresis band so
    /// camera motion across a threshold never causes promotion/demotion thrashing (#18).
    #[must_use]
    pub fn desired_mip_skip(distance: f32, in_pvs: bool, current_skip: u32, base_skip: u32) -> u32 {
        if base_skip == 0 {
            return 0;
        }
        if !in_pvs {
            return base_skip;
        }
        if base_skip == 1 {
            // 1K -> 512px (or 512px -> 256px): 320-unit hysteresis band [1024, 1344].
            const PROMOTE_0: f32 = 1024.0;
            const DEMOTE_0: f32 = 1344.0;
            return if current_skip == 0 {
                if distance >= DEMOTE_0 { 1 } else { 0 }
            } else if distance <= PROMOTE_0 {
                0
            } else {
                1
            };
        }

        // Multi-step streaming (e.g. 2K -> 1K -> 512px/256px) with per-tier hysteresis bands:
        // mip 0: promote <= 640u,  demote >= 896u  (256u hysteresis)
        // mip 1: promote <= 1408u, demote >= 1792u (384u hysteresis)
        // mip 2: promote <= 2304u, demote >= 2816u (512u hysteresis)
        const PROMOTE: [f32; 3] = [640.0, 1408.0, 2304.0];
        const DEMOTE: [f32; 3] = [896.0, 1792.0, 2816.0];

        let mut target = current_skip.min(base_skip);
        // Check promotions toward finer mips.
        while target > 0 {
            let next = target - 1;
            let thresh = PROMOTE.get(next as usize).copied().unwrap_or(2304.0);
            if distance <= thresh {
                target = next;
            } else {
                break;
            }
        }
        // Check demotions toward coarser mips (only if we didn't just promote).
        if target == current_skip.min(base_skip) {
            while target < base_skip {
                let thresh = DEMOTE.get(target as usize).copied().unwrap_or(2816.0);
                if distance >= thresh {
                    target += 1;
                } else {
                    break;
                }
            }
        }
        target
    }
}

/// Planned per-frame streaming action produced by [`TextureStreamingState::plan_frame_actions`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StreamAction {
    /// Promote `asset_id` to a finer mip skip (`target_skip < current_mip_skip`).
    Promote {
        asset_id: AssetId<Image>,
        target_skip: u32,
    },
    /// Demote `asset_id` to a coarser mip skip (`target_skip > current_mip_skip`).
    Demote {
        asset_id: AssetId<Image>,
        target_skip: u32,
    },
}

/// Runtime telemetry snapshot for [`TextureStreamingState`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TextureStreamingStats {
    /// Total estimated GPU VRAM bytes currently occupied by tracked HD textures.
    pub resident_vram_bytes: u64,
    /// Active VRAM budget in bytes.
    pub budget_bytes: u64,
    /// Number of tracked HD textures.
    pub tracked_textures: usize,
    /// Number of HD textures currently promoted above their distant base mip.
    pub promoted_textures: usize,
    /// Cumulative promotions applied.
    pub promotions_total: u64,
    /// Cumulative demotions applied.
    pub demotions_total: u64,
}

struct StreamDecodeResult {
    asset_id: AssetId<Image>,
    target_skip: u32,
    image: Option<Image>,
}

/// Evaluates `(nearest_distance, in_pvs)` from pre-cached per-bound PVS visibility flags (#99).
fn evaluate_visibility_cached(
    bounds: &[StreamSurfaceBound],
    vis_flags: &[bool],
    cam_pos: Vec3,
) -> (f32, bool) {
    let mut best_vis_dist = f32::INFINITY;
    let mut any_in_pvs = false;
    let mut best_any_dist = f32::INFINITY;
    for (b, in_pvs) in bounds.iter().zip(vis_flags.iter().copied()) {
        let d = (cam_pos.distance(b.center) - b.radius).max(0.0);
        if d < best_any_dist {
            best_any_dist = d;
        }
        if in_pvs {
            any_in_pvs = true;
            if d < best_vis_dist {
                best_vis_dist = d;
            }
        }
    }
    if any_in_pvs {
        (best_vis_dist, true)
    } else {
        (best_any_dist, false)
    }
}

/// Reusable scratch buffers for [`TextureStreamingState::plan_frame_actions_inner`] so planning
/// never allocates fresh candidate or deduplication buffers (#99, #120).
#[derive(Default)]
struct PlannerScratch {
    restore: Vec<(AssetId<Image>, f32)>,
    evict: Vec<(AssetId<Image>, bool, f32, u64, u32)>,
    demote: Vec<(AssetId<Image>, bool, f32, u32)>,
    promote: Vec<(AssetId<Image>, f32, bool, u32)>,
    planned_ids: HashSet<AssetId<Image>>,
}

impl PlannerScratch {
    fn clear_all(&mut self) {
        self.restore.clear();
        self.evict.clear();
        self.demote.clear();
        self.promote.clear();
        self.planned_ids.clear();
    }
}

fn collect_q3_images(mat: &Q3EnhancedMaterial) -> ([AssetId<Image>; 8], usize) {
    let raw = [
        mat.base.base_color_texture.as_ref().map(Handle::id),
        mat.base.normal_map_texture.as_ref().map(Handle::id),
        mat.base.metallic_roughness_texture.as_ref().map(Handle::id),
        mat.base.occlusion_texture.as_ref().map(Handle::id),
        mat.extension.layer0_texture.as_ref().map(Handle::id),
        mat.extension.layer1_texture.as_ref().map(Handle::id),
        mat.extension.layer2_texture.as_ref().map(Handle::id),
        mat.extension.height_texture.as_ref().map(Handle::id),
    ];
    let mut out = [AssetId::default(); 8];
    let mut len = 0usize;
    for id in raw.into_iter().flatten() {
        if !out[..len].contains(&id) {
            out[len] = id;
            len += 1;
        }
    }
    (out, len)
}

fn collect_std_images(mat: &StandardMaterial) -> ([AssetId<Image>; 4], usize) {
    let raw = [
        mat.base_color_texture.as_ref().map(Handle::id),
        mat.normal_map_texture.as_ref().map(Handle::id),
        mat.metallic_roughness_texture.as_ref().map(Handle::id),
        mat.occlusion_texture.as_ref().map(Handle::id),
    ];
    let mut out = [AssetId::default(); 4];
    let mut len = 0usize;
    for id in raw.into_iter().flatten() {
        if !out[..len].contains(&id) {
            out[len] = id;
            len += 1;
        }
    }
    (out, len)
}

/// O(1) reverse index mapping `AssetId<Image>` -> referencing [`Q3EnhancedMaterial`] and
/// [`StandardMaterial`] asset IDs, kept incrementally in sync via [`AssetEvent`]s (#99, #120).
#[derive(Default)]
pub(super) struct ImageMaterialIndex {
    q3_initialized: bool,
    std_initialized: bool,
    image_to_q3: HashMap<AssetId<Image>, Vec<AssetId<Q3EnhancedMaterial>>>,
    q3_to_images: HashMap<AssetId<Q3EnhancedMaterial>, Vec<AssetId<Image>>>,
    image_to_std: HashMap<AssetId<Image>, Vec<AssetId<StandardMaterial>>>,
    std_to_images: HashMap<AssetId<StandardMaterial>, Vec<AssetId<Image>>>,
    dirty_q3: Vec<AssetId<Q3EnhancedMaterial>>,
    dirty_std: Vec<AssetId<StandardMaterial>>,
    seen_q3: HashSet<AssetId<Q3EnhancedMaterial>>,
    seen_std: HashSet<AssetId<StandardMaterial>>,
}

impl ImageMaterialIndex {
    fn upsert_q3(&mut self, mat_id: AssetId<Q3EnhancedMaterial>, mat: &Q3EnhancedMaterial) {
        let (buf, len) = collect_q3_images(mat);
        let new_slice = &buf[..len];
        if let Some(existing) = self.q3_to_images.get(&mat_id)
            && existing.as_slice() == new_slice
        {
            return;
        }
        self.remove_q3(mat_id);
        for &img_id in new_slice {
            self.image_to_q3.entry(img_id).or_default().push(mat_id);
        }
        self.q3_to_images.insert(mat_id, new_slice.to_vec());
    }

    fn remove_q3(&mut self, mat_id: AssetId<Q3EnhancedMaterial>) {
        let Some(old_imgs) = self.q3_to_images.remove(&mat_id) else {
            return;
        };
        for img_id in old_imgs {
            if let Some(mats) = self.image_to_q3.get_mut(&img_id) {
                if let Some(pos) = mats.iter().position(|&m| m == mat_id) {
                    mats.swap_remove(pos);
                }
                if mats.is_empty() {
                    self.image_to_q3.remove(&img_id);
                }
            }
        }
    }

    fn upsert_std(&mut self, mat_id: AssetId<StandardMaterial>, mat: &StandardMaterial) {
        let (buf, len) = collect_std_images(mat);
        let new_slice = &buf[..len];
        if let Some(existing) = self.std_to_images.get(&mat_id)
            && existing.as_slice() == new_slice
        {
            return;
        }
        self.remove_std(mat_id);
        for &img_id in new_slice {
            self.image_to_std.entry(img_id).or_default().push(mat_id);
        }
        self.std_to_images.insert(mat_id, new_slice.to_vec());
    }

    fn remove_std(&mut self, mat_id: AssetId<StandardMaterial>) {
        let Some(old_imgs) = self.std_to_images.remove(&mat_id) else {
            return;
        };
        for img_id in old_imgs {
            if let Some(mats) = self.image_to_std.get_mut(&img_id) {
                if let Some(pos) = mats.iter().position(|&m| m == mat_id) {
                    mats.swap_remove(pos);
                }
                if mats.is_empty() {
                    self.image_to_std.remove(&img_id);
                }
            }
        }
    }

    /// Incrementally updates the Q3 material reverse index from `AssetEvent<Q3EnhancedMaterial>`
    /// (falling back to a count-change rescan only when `AssetEvent` messages are absent).
    pub(super) fn sync_q3(
        &mut self,
        q3_mats: &Assets<Q3EnhancedMaterial>,
        events: Option<&Messages<AssetEvent<Q3EnhancedMaterial>>>,
        cursor: &mut MessageCursor<AssetEvent<Q3EnhancedMaterial>>,
    ) {
        if !self.q3_initialized {
            for (id, mat) in q3_mats.iter() {
                self.upsert_q3(id, mat);
            }
            if let Some(msgs) = events {
                let _ = cursor.read(msgs).count();
            }
            self.q3_initialized = true;
            return;
        }
        if let Some(msgs) = events {
            for ev in cursor.read(msgs) {
                match *ev {
                    AssetEvent::Added { id }
                    | AssetEvent::Modified { id }
                    | AssetEvent::LoadedWithDependencies { id } => {
                        if let Some(mat) = q3_mats.get(id) {
                            self.upsert_q3(id, mat);
                        } else {
                            self.remove_q3(id);
                        }
                    }
                    AssetEvent::Removed { id } | AssetEvent::Unused { id } => {
                        self.remove_q3(id);
                    }
                }
            }
        } else if q3_mats.len() != self.q3_to_images.len() {
            self.image_to_q3.clear();
            self.q3_to_images.clear();
            for (id, mat) in q3_mats.iter() {
                self.upsert_q3(id, mat);
            }
        }
    }

    /// Incrementally updates the standard material reverse index from
    /// `AssetEvent<StandardMaterial>` (falling back to a count-change rescan when absent).
    pub(super) fn sync_std(
        &mut self,
        std_mats: &Assets<StandardMaterial>,
        events: Option<&Messages<AssetEvent<StandardMaterial>>>,
        cursor: &mut MessageCursor<AssetEvent<StandardMaterial>>,
    ) {
        if !self.std_initialized {
            for (id, mat) in std_mats.iter() {
                self.upsert_std(id, mat);
            }
            if let Some(msgs) = events {
                let _ = cursor.read(msgs).count();
            }
            self.std_initialized = true;
            return;
        }
        if let Some(msgs) = events {
            for ev in cursor.read(msgs) {
                match *ev {
                    AssetEvent::Added { id }
                    | AssetEvent::Modified { id }
                    | AssetEvent::LoadedWithDependencies { id } => {
                        if let Some(mat) = std_mats.get(id) {
                            self.upsert_std(id, mat);
                        } else {
                            self.remove_std(id);
                        }
                    }
                    AssetEvent::Removed { id } | AssetEvent::Unused { id } => {
                        self.remove_std(id);
                    }
                }
            }
        } else if std_mats.len() != self.std_to_images.len() {
            self.image_to_std.clear();
            self.std_to_images.clear();
            for (id, mat) in std_mats.iter() {
                self.upsert_std(id, mat);
            }
        }
    }

    /// Marks only materials referencing an image in `mutated_images` as modified (`O(affected)`),
    /// deduplicating materials that reference multiple mutated images on one frame (#99, #120).
    pub(super) fn rebind_for_images(
        &mut self,
        mutated_images: &HashSet<AssetId<Image>>,
        q3_materials: Option<&mut Assets<Q3EnhancedMaterial>>,
        std_materials: Option<&mut Assets<StandardMaterial>>,
    ) -> usize {
        if mutated_images.is_empty() {
            return 0;
        }
        let mut rebound = 0usize;
        if let Some(q3_mats) = q3_materials {
            self.dirty_q3.clear();
            self.seen_q3.clear();
            for img_id in mutated_images {
                if let Some(mat_ids) = self.image_to_q3.get(img_id) {
                    for &mat_id in mat_ids {
                        if self.seen_q3.insert(mat_id) {
                            self.dirty_q3.push(mat_id);
                        }
                    }
                }
            }
            for &mat_id in &self.dirty_q3 {
                if let Some(mat) = q3_mats.get_mut(mat_id) {
                    let _ = mat.into_inner();
                    rebound += 1;
                }
            }
        }
        if let Some(std_mats) = std_materials {
            self.dirty_std.clear();
            self.seen_std.clear();
            for img_id in mutated_images {
                if let Some(mat_ids) = self.image_to_std.get(img_id) {
                    for &mat_id in mat_ids {
                        if self.seen_std.insert(mat_id) {
                            self.dirty_std.push(mat_id);
                        }
                    }
                }
            }
            for &mat_id in &self.dirty_std {
                if let Some(mat) = std_mats.get_mut(mat_id) {
                    let _ = mat.into_inner();
                    rebound += 1;
                }
            }
        }
        rebound
    }
}

/// Per-frame distance-based HD texture LOD / mip streaming & VRAM residency manager (#18, #99,
/// #120).
#[derive(Resource, Default)]
pub struct TextureStreamingState {
    entries: HashMap<AssetId<Image>, TextureStreamEntry>,
    /// Optional non-diffuse reload source for streamed PBR sidecar entries (#120).
    reload_sources: HashMap<AssetId<Image>, StreamReloadSource>,
    in_flight: Vec<Task<StreamDecodeResult>>,
    /// Image IDs mutated on the previous frame whose referencing materials must be re-marked
    /// modified on this frame so Bevy 0.20 rebuilds material bind groups strictly *after*
    /// `prepare_assets::<GpuImage>` has installed the new GPU texture view and sampler (`#18`).
    pending_rebind_images: HashSet<AssetId<Image>>,
    /// O(1) reverse index mapping `AssetId<Image>` -> referencing materials (#99, #120).
    material_index: ImageMaterialIndex,
    /// Per-entry cached PVS visibility flags aligned with `entry.bounds`, keyed by
    /// [`Self::cached_pvs_cluster`] (#99).
    cell_pvs_cache: HashMap<AssetId<Image>, Vec<bool>>,
    /// BSP PVS cluster that [`Self::cell_pvs_cache`] was populated for (`None` = invalidated).
    cached_pvs_cluster: Option<i32>,
    /// Reusable candidate & deduplication scratch buffers for planning (#99, #120).
    scratch: PlannerScratch,
    /// Last `base_dim` synced across tracked entries, plus dirty flag for new registrations (#99).
    last_synced_base_dim: Option<u32>,
    base_dim_dirty: bool,
    /// Planner throttle bookkeeping (#99, #120).
    last_plan_cam_pos: Option<Vec3>,
    last_plan_cluster: Option<i32>,
    last_plan_budget_bytes: Option<u64>,
    last_plan_enabled: Option<bool>,
    planner_dt_accum: f32,
    plan_dirty: bool,
    any_cooldown_active: bool,
    last_plan_had_actions: bool,
    /// Non-streamed PBR VRAM bytes (procedural normal/ORM/height & small sidecars) counted against
    /// `r_textureVramBudgetMb` (#120).
    fixed_pbr_vram_bytes: u64,
    cold_tail_bytes: usize,
    stats: TextureStreamingStats,
}

impl TextureStreamingState {
    /// Clears all tracked streaming entries and cancels any pending async decodes (map unload /
    /// `vid_restart`).
    pub fn clear(&mut self) {
        self.entries.clear();
        self.reload_sources.clear();
        self.in_flight.clear();
        self.pending_rebind_images.clear();
        self.cell_pvs_cache.clear();
        self.cached_pvs_cluster = None;
        self.scratch.clear_all();
        self.last_synced_base_dim = None;
        self.base_dim_dirty = false;
        self.last_plan_cam_pos = None;
        self.last_plan_cluster = None;
        self.last_plan_budget_bytes = None;
        self.last_plan_enabled = None;
        self.planner_dt_accum = 0.0;
        self.plan_dirty = true;
        self.any_cooldown_active = false;
        self.last_plan_had_actions = false;
        self.fixed_pbr_vram_bytes = 0;
        self.cold_tail_bytes = 0;
        self.stats = TextureStreamingStats::default();
    }

    /// Number of tracked HD streaming entries.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Returns `true` when no HD textures are tracked for streaming.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Latest residency & budget telemetry snapshot.
    #[must_use]
    pub const fn stats(&self) -> TextureStreamingStats {
        self.stats
    }

    /// Non-streamed PBR VRAM bytes currently accounted against `r_textureVramBudgetMb` (#120).
    #[must_use]
    pub const fn fixed_pbr_vram_bytes(&self) -> u64 {
        self.fixed_pbr_vram_bytes
    }

    /// Updates the non-streamed PBR VRAM footprint (procedural normal/ORM/height and sub-threshold
    /// sidecars) counted against `r_textureVramBudgetMb` (#120).
    pub fn set_fixed_pbr_vram_bytes(&mut self, bytes: u64) {
        if self.fixed_pbr_vram_bytes == bytes {
            return;
        }
        self.fixed_pbr_vram_bytes = bytes;
        self.plan_dirty = true;
        let budget_bytes = self.stats.budget_bytes;
        self.refresh_stats(budget_bytes);
    }

    /// Looks up a tracked streaming entry by image [`AssetId`].
    #[must_use]
    pub fn entry(&self, id: AssetId<Image>) -> Option<&TextureStreamEntry> {
        self.entries.get(&id)
    }

    pub(super) fn remove_entry(&mut self, id: AssetId<Image>) -> bool {
        let Some(old) = self.entries.remove(&id) else {
            return false;
        };
        if let Some(ref tail) = old.demoted_tail {
            self.cold_tail_bytes = self.cold_tail_bytes.saturating_sub(tail.memory_bytes());
        }
        self.reload_sources.remove(&id);
        self.cell_pvs_cache.remove(&id);
        self.plan_dirty = true;
        true
    }

    /// Registers a streamed HD texture entry (enforcing [`STREAMING_COLD_TAIL_BUDGET_BYTES`] on
    /// cached demoted tails and never registering `nomipmaps` / `nopicmip` textures).
    pub fn register_entry(&mut self, mut entry: TextureStreamEntry) {
        if !entry.flags.mipmaps || !entry.flags.allow_picmip || entry.base_mip_skip == 0 {
            return;
        }
        if let Some(ref tail) = entry.demoted_tail {
            let tail_len = tail.memory_bytes();
            if self.cold_tail_bytes.saturating_add(tail_len) <= STREAMING_COLD_TAIL_BUDGET_BYTES {
                self.cold_tail_bytes = self.cold_tail_bytes.saturating_add(tail_len);
            } else {
                entry.demoted_tail = None;
            }
        }
        let id = entry.handle.id();
        if let Some(old) = self.entries.insert(id, entry)
            && let Some(old_tail) = old.demoted_tail
        {
            self.cold_tail_bytes = self.cold_tail_bytes.saturating_sub(old_tail.memory_bytes());
        }
        self.cell_pvs_cache.remove(&id);
        self.base_dim_dirty = true;
        self.plan_dirty = true;
        let budget_bytes = self.stats.budget_bytes;
        self.refresh_stats(budget_bytes);
    }

    /// Registers a batch of [`PendingStreamRegistration`] entries and attaches spatial world
    /// surface bounds keyed by normalized texture stem.
    pub fn register_pending(
        &mut self,
        pending: Vec<PendingStreamRegistration>,
        bounds_by_key: &HashMap<String, Vec<StreamSurfaceBound>>,
    ) {
        for reg in pending {
            let id = reg.handle.id();
            let reload_source = reg.reload_source;
            let bounds = bounds_by_key
                .get(&reg.normalized_key)
                .cloned()
                .unwrap_or_default();
            self.register_entry(TextureStreamEntry {
                handle: reg.handle,
                vfs_path: reg.vfs_path,
                full_width: reg.full_width,
                full_height: reg.full_height,
                format: reg.format,
                clamped: reg.clamped,
                flags: reg.flags,
                mip_filter: reg.mip_filter,
                compressed_dds: reg.compressed_dds,
                current_mip_skip: reg.current_mip_skip,
                base_mip_skip: reg.base_mip_skip,
                bounds,
                last_distance: f32::INFINITY,
                last_in_pvs: false,
                cooldown_remaining: 0.0,
                demoted_tail: reg.demoted_tail,
                in_flight_target_skip: None,
            });
            if self.entries.contains_key(&id) {
                if let Some(source) = reload_source {
                    self.reload_sources.insert(id, source);
                } else {
                    self.reload_sources.remove(&id);
                }
            }
        }
    }

    /// Updates `base_mip_skip` for all tracked entries only when `base_dim` changes or new entries
    /// were registered (`O(1)` no-op on steady-state frames, #99, #120).
    pub fn sync_base_dim(&mut self, base_dim: u32) {
        if self.last_synced_base_dim == Some(base_dim) && !self.base_dim_dirty {
            return;
        }
        let mut any_changed = false;
        for entry in self.entries.values_mut() {
            let next = streaming_base_mip_skip(entry.full_width, entry.full_height, base_dim);
            if entry.base_mip_skip != next {
                entry.base_mip_skip = next;
                any_changed = true;
            }
        }
        self.last_synced_base_dim = Some(base_dim);
        self.base_dim_dirty = false;
        if any_changed {
            self.plan_dirty = true;
        }
    }

    /// Total estimated VRAM bytes currently resident across all tracked HD textures plus
    /// non-streamed procedural/sidecar PBR maps (#18, #120).
    #[must_use]
    pub fn resident_vram_bytes(&self) -> u64 {
        self.entries
            .values()
            .map(TextureStreamEntry::resident_vram_bytes)
            .fold(self.fixed_pbr_vram_bytes, u64::saturating_add)
    }

    fn refresh_stats(&mut self, budget_bytes: u64) {
        let mut resident = self.fixed_pbr_vram_bytes;
        let mut promoted = 0usize;
        for entry in self.entries.values() {
            resident = resident.saturating_add(entry.resident_vram_bytes());
            if entry.current_mip_skip < entry.base_mip_skip {
                promoted += 1;
            }
        }
        self.stats.resident_vram_bytes = resident;
        self.stats.budget_bytes = budget_bytes;
        self.stats.tracked_textures = self.entries.len();
        self.stats.promoted_textures = promoted;
    }

    /// Applies a completed transition to `asset_id`'s residency bookkeeping (used both by
    /// [`update_texture_streaming_system`] and deterministic unit tests).
    pub fn mark_transition_complete(&mut self, asset_id: AssetId<Image>, new_skip: u32) {
        if let Some(entry) = self.entries.get_mut(&asset_id) {
            let old_skip = entry.current_mip_skip;
            entry.current_mip_skip = new_skip;
            entry.in_flight_target_skip = None;
            entry.cooldown_remaining = STREAMING_COOLDOWN_SECS;
            self.any_cooldown_active = true;
            self.last_plan_had_actions = true;
            if new_skip < old_skip {
                self.stats.promotions_total = self.stats.promotions_total.saturating_add(1);
            } else if new_skip > old_skip {
                self.stats.demotions_total = self.stats.demotions_total.saturating_add(1);
            }
        }
        let budget_bytes = self.stats.budget_bytes;
        self.refresh_stats(budget_bytes);
    }

    /// Pure per-frame residency planner: computes distance & PVS priority for every tracked HD
    /// texture, enforces `budget_bytes` (demoting farthest/off-PVS textures first when over
    /// budget), respects hysteresis and anti-thrash cooldowns, and rate-limits promotions &
    /// demotions per frame (#18).
    pub fn plan_frame_actions(
        &mut self,
        cam_pos: Vec3,
        dt: f32,
        budget_bytes: u64,
        enabled: bool,
        pvs_visible: impl Fn(&[i32]) -> bool,
    ) -> Vec<StreamAction> {
        let dt = if dt.is_finite() && dt > 0.0 {
            dt.min(0.25)
        } else {
            0.0
        };
        self.plan_frame_actions_inner(cam_pos, None, dt, budget_bytes, enabled, pvs_visible)
    }

    /// Throttled residency planner with per-cell PVS caching keyed by `cam_cluster` (#99, #120).
    ///
    /// Re-plans immediately on first run, entry/budget/enabled changes, BSP cluster transitions, or
    /// camera movement exceeding [`STREAMING_REPLAN_MOVE_DIST`] (`64` units). Otherwise accumulates
    /// `dt` and runs on the [`STREAMING_PLAN_INTERVAL_SECS`] (~10 Hz) cadence only while work is
    /// pending (active cooldowns, prior actions, in-flight decodes, or sub-threshold motion).
    pub fn plan_frame_actions_throttled(
        &mut self,
        cam_pos: Vec3,
        cam_cluster: i32,
        dt: f32,
        budget_bytes: u64,
        enabled: bool,
        pvs_visible: impl Fn(&[i32]) -> bool,
    ) -> Vec<StreamAction> {
        let dt = if dt.is_finite() && dt > 0.0 {
            dt.min(0.25)
        } else {
            0.0
        };
        self.planner_dt_accum = (self.planner_dt_accum + dt).min(1.0);

        let moved_far = self.last_plan_cam_pos.is_none_or(|prev| {
            cam_pos.distance_squared(prev) > STREAMING_REPLAN_MOVE_DIST * STREAMING_REPLAN_MOVE_DIST
        });
        let moved_any = self
            .last_plan_cam_pos
            .is_none_or(|prev| cam_pos.distance_squared(prev) > 1e-4);
        let cluster_changed = self.last_plan_cluster != Some(cam_cluster);
        let budget_changed = self.last_plan_budget_bytes != Some(budget_bytes);
        let enabled_changed = self.last_plan_enabled != Some(enabled);

        let immediate =
            self.plan_dirty || moved_far || cluster_changed || budget_changed || enabled_changed;
        let has_pending_work = self.any_cooldown_active
            || self.last_plan_had_actions
            || !self.in_flight.is_empty()
            || moved_any;
        let cadence_due = has_pending_work && self.planner_dt_accum >= STREAMING_PLAN_INTERVAL_SECS;

        if !immediate && !cadence_due {
            return Vec::new();
        }

        let plan_dt = std::mem::take(&mut self.planner_dt_accum).min(0.25);
        self.last_plan_cam_pos = Some(cam_pos);
        self.last_plan_cluster = Some(cam_cluster);
        self.last_plan_budget_bytes = Some(budget_bytes);
        self.last_plan_enabled = Some(enabled);
        self.plan_dirty = false;

        let actions = self.plan_frame_actions_inner(
            cam_pos,
            Some(cam_cluster),
            plan_dt,
            budget_bytes,
            enabled,
            pvs_visible,
        );
        self.last_plan_had_actions = !actions.is_empty();
        actions
    }

    fn plan_frame_actions_inner(
        &mut self,
        cam_pos: Vec3,
        cam_cluster: Option<i32>,
        dt: f32,
        budget_bytes: u64,
        enabled: bool,
        pvs_visible: impl Fn(&[i32]) -> bool,
    ) -> Vec<StreamAction> {
        let Self {
            entries,
            reload_sources,
            cell_pvs_cache,
            cached_pvs_cluster,
            scratch,
            any_cooldown_active,
            fixed_pbr_vram_bytes,
            stats,
            ..
        } = self;

        if let Some(cluster) = cam_cluster
            && *cached_pvs_cluster != Some(cluster)
        {
            for flags in cell_pvs_cache.values_mut() {
                flags.clear();
            }
            *cached_pvs_cluster = Some(cluster);
        }

        let mut resident_bytes = *fixed_pbr_vram_bytes;
        let mut promoted_textures = 0usize;
        let mut active_in_flight = 0usize;
        let mut cooldown_active = false;

        for (&id, entry) in entries.iter_mut() {
            entry.cooldown_remaining = (entry.cooldown_remaining - dt).max(0.0);
            if entry.cooldown_remaining > 0.0 {
                cooldown_active = true;
            }
            if entry.in_flight_target_skip.is_some() {
                active_in_flight += 1;
            }
            let (dist, in_pvs) = if cam_cluster.is_some() {
                if entry.bounds.is_empty() {
                    (256.0, true)
                } else {
                    let vis_flags = cell_pvs_cache.entry(id).or_default();
                    if vis_flags.len() != entry.bounds.len() {
                        vis_flags.clear();
                        vis_flags.reserve(entry.bounds.len());
                        for b in &entry.bounds {
                            vis_flags.push(b.clusters.is_empty() || pvs_visible(&b.clusters));
                        }
                    }
                    evaluate_visibility_cached(&entry.bounds, vis_flags, cam_pos)
                }
            } else {
                entry.evaluate_visibility(cam_pos, &pvs_visible)
            };
            entry.last_distance = dist;
            entry.last_in_pvs = in_pvs;
            resident_bytes = resident_bytes.saturating_add(entry.resident_vram_bytes());
            if entry.current_mip_skip < entry.base_mip_skip {
                promoted_textures += 1;
            }
        }
        *any_cooldown_active = cooldown_active;
        stats.resident_vram_bytes = resident_bytes;
        stats.budget_bytes = budget_bytes;
        stats.tracked_textures = entries.len();
        stats.promoted_textures = promoted_textures;

        let mut actions = Vec::new();

        // When streaming is turned off (e.g. `r_textureStreaming 0` or Classic), restore any
        // currently demoted textures back to full mip 0 cleanly (rate-limited).
        if !enabled {
            scratch.restore.clear();
            scratch.restore.extend(
                entries
                    .iter()
                    .filter(|(_, e)| e.current_mip_skip > 0 && e.in_flight_target_skip.is_none())
                    .map(|(&id, e)| (id, e.last_distance)),
            );
            scratch.restore.sort_by(|a, b| a.1.total_cmp(&b.1));
            let cap = STREAMING_MAX_PROMOTIONS_PER_FRAME
                .min(STREAMING_MAX_IN_FLIGHT_DECODES.saturating_sub(active_in_flight));
            for &(id, _) in scratch.restore.iter().take(cap) {
                actions.push(StreamAction::Promote {
                    asset_id: id,
                    target_skip: 0,
                });
            }
            return actions;
        }

        scratch.planned_ids.clear();

        // 1. Over-budget evictions first (ignoring cooldown so the VRAM ceiling is always obeyed).
        let mut demotions = 0usize;
        let mut planned_vram = resident_bytes;
        if planned_vram > budget_bytes {
            scratch.evict.clear();
            scratch.evict.extend(
                entries
                    .iter()
                    .filter(|(_, e)| {
                        e.current_mip_skip < e.base_mip_skip && e.in_flight_target_skip.is_none()
                    })
                    .map(|(&id, e)| {
                        (
                            id,
                            e.last_in_pvs,
                            e.last_distance,
                            e.resident_vram_bytes(),
                            e.base_mip_skip,
                        )
                    }),
            );
            // Evict off-PVS first, then farthest distance, then largest VRAM footprint.
            scratch.evict.sort_by(|a, b| {
                a.1.cmp(&b.1)
                    .then_with(|| b.2.total_cmp(&a.2))
                    .then_with(|| b.3.cmp(&a.3))
            });
            for &(id, _, _, cur_bytes, base_skip) in &scratch.evict {
                if planned_vram <= budget_bytes || demotions >= STREAMING_MAX_DEMOTIONS_PER_FRAME {
                    break;
                }
                let next_bytes = entries[&id].vram_bytes_at_skip(base_skip);
                planned_vram = planned_vram
                    .saturating_sub(cur_bytes)
                    .saturating_add(next_bytes);
                scratch.planned_ids.insert(id);
                actions.push(StreamAction::Demote {
                    asset_id: id,
                    target_skip: base_skip,
                });
                demotions += 1;
            }
        }

        // 2 & 3. Gather normal hysteresis-gated demotions and distance-sorted promotions in a
        // single scan over `entries`, using `scratch.planned_ids` (O(1)) instead of O(N) scans.
        let can_demote = demotions < STREAMING_MAX_DEMOTIONS_PER_FRAME;
        let promo_cap = STREAMING_MAX_PROMOTIONS_PER_FRAME
            .min(STREAMING_MAX_IN_FLIGHT_DECODES.saturating_sub(active_in_flight));
        let can_promote = promo_cap > 0 && resident_bytes <= budget_bytes;

        scratch.demote.clear();
        scratch.promote.clear();
        if can_demote || can_promote {
            for (&id, e) in entries.iter() {
                if e.in_flight_target_skip.is_some()
                    || e.cooldown_remaining > 0.0
                    || scratch.planned_ids.contains(&id)
                {
                    continue;
                }
                let desired = TextureStreamEntry::desired_mip_skip(
                    e.last_distance,
                    e.last_in_pvs,
                    e.current_mip_skip,
                    e.base_mip_skip,
                );
                if can_demote && desired > e.current_mip_skip {
                    scratch
                        .demote
                        .push((id, e.last_in_pvs, e.last_distance, desired));
                } else if can_promote && desired < e.current_mip_skip {
                    let is_sidecar = reload_sources.contains_key(&id);
                    scratch
                        .promote
                        .push((id, e.last_distance, is_sidecar, desired));
                }
            }
        }

        if can_demote && !scratch.demote.is_empty() {
            scratch
                .demote
                .sort_by(|a, b| a.1.cmp(&b.1).then_with(|| b.2.total_cmp(&a.2)));
            for &(id, _, _, target_skip) in &scratch.demote {
                if demotions >= STREAMING_MAX_DEMOTIONS_PER_FRAME {
                    break;
                }
                let entry = &entries[&id];
                let cur_bytes = entry.resident_vram_bytes();
                let next_bytes = entry.vram_bytes_at_skip(target_skip);
                planned_vram = planned_vram
                    .saturating_sub(cur_bytes)
                    .saturating_add(next_bytes);
                actions.push(StreamAction::Demote {
                    asset_id: id,
                    target_skip,
                });
                demotions += 1;
            }
        }

        if can_promote && planned_vram < budget_bytes && !scratch.promote.is_empty() {
            // Closest surfaces first; on distance ties (lockstep diffuse + PBR sidecar), promote
            // diffuse ahead of its sidecar maps.
            scratch
                .promote
                .sort_by(|a, b| a.1.total_cmp(&b.1).then_with(|| a.2.cmp(&b.2)));
            let mut promoted = 0usize;
            for &(id, _, _, desired_skip) in &scratch.promote {
                if promoted >= promo_cap {
                    break;
                }
                let entry = &entries[&id];
                let cur_bytes = entry.resident_vram_bytes();
                // Try desired skip first; if it would exceed budget, try a coarser intermediate
                // step (`desired_skip + 1 .. current_mip_skip`) so close textures still sharpen
                // smoothly within tight budgets.
                let mut chosen: Option<(u32, u64)> = None;
                for cand_skip in desired_skip..entry.current_mip_skip {
                    let cand_bytes = entry.vram_bytes_at_skip(cand_skip);
                    let delta = cand_bytes.saturating_sub(cur_bytes);
                    if planned_vram.saturating_add(delta) <= budget_bytes {
                        chosen = Some((cand_skip, delta));
                        break;
                    }
                }
                if let Some((target_skip, delta)) = chosen {
                    planned_vram = planned_vram.saturating_add(delta);
                    actions.push(StreamAction::Promote {
                        asset_id: id,
                        target_skip,
                    });
                    promoted += 1;
                }
            }
        }

        actions
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use super::*;

    fn dummy_image_handle(images: &mut Assets<Image>) -> Handle<Image> {
        images.add(build_texture_image_from_raw(
            4,
            4,
            vec![128; 64],
            TextureFormat::Rgba8UnormSrgb,
            true,
        ))
    }

    fn make_entry(
        handle: Handle<Image>,
        path: &str,
        center: Vec3,
        clusters: Vec<i32>,
    ) -> TextureStreamEntry {
        TextureStreamEntry {
            handle,
            vfs_path: path.to_owned(),
            full_width: 2048,
            full_height: 2048,
            format: TextureFormat::Rgba8UnormSrgb,
            clamped: false,
            flags: TextureLoadFlags::default(),
            mip_filter: MipFilterMode::LinearHighQuality,
            compressed_dds: false,
            current_mip_skip: 2,
            base_mip_skip: 2,
            bounds: vec![StreamSurfaceBound {
                center,
                radius: 64.0,
                clusters,
            }],
            last_distance: f32::INFINITY,
            last_in_pvs: false,
            cooldown_remaining: 0.0,
            demoted_tail: None,
            in_flight_target_skip: None,
        }
    }

    #[test]
    fn planner_throttles_stationary_camera_and_caches_pvs_per_cluster() {
        let mut images = Assets::<Image>::default();
        let h_a = dummy_image_handle(&mut images);
        let h_b = dummy_image_handle(&mut images);
        let mut state = TextureStreamingState::default();
        state.register_entry(make_entry(
            h_a.clone(),
            "textures/test/a",
            Vec3::new(3000.0, 0.0, 0.0),
            vec![1, 2],
        ));
        state.register_entry(make_entry(
            h_b.clone(),
            "textures/test/b",
            Vec3::new(4000.0, 0.0, 0.0),
            vec![3],
        ));

        let budget = 256 * 1024 * 1024;
        let pvs_calls = Cell::new(0usize);
        let pvs_check = |clusters: &[i32]| -> bool {
            pvs_calls.set(pvs_calls.get() + 1);
            clusters.contains(&1)
        };

        // First plan populates the per-cell PVS cache for cluster 10 (2 entries -> 2 calls).
        let _ = state.plan_frame_actions_throttled(Vec3::ZERO, 10, 0.016, budget, true, pvs_check);
        assert_eq!(pvs_calls.get(), 2);

        // Stationary steady-state camera across 30 frames (0.48s) performs ZERO extra PVS checks.
        for _ in 0..30 {
            let acts =
                state.plan_frame_actions_throttled(Vec3::ZERO, 10, 0.016, budget, true, pvs_check);
            assert!(acts.is_empty());
        }
        assert_eq!(pvs_calls.get(), 2);

        // Moving > 64 units within the SAME cluster triggers an immediate replan, yet still hits
        // the cached per-cell PVS flags (ZERO extra `is_cluster_visible` calls).
        let _ = state.plan_frame_actions_throttled(
            Vec3::new(100.0, 0.0, 0.0),
            10,
            0.016,
            budget,
            true,
            pvs_check,
        );
        assert_eq!(pvs_calls.get(), 2);

        // Crossing into a new cluster (11) refreshes the per-cell PVS cache once.
        let _ = state.plan_frame_actions_throttled(
            Vec3::new(100.0, 0.0, 0.0),
            11,
            0.016,
            budget,
            true,
            pvs_check,
        );
        assert_eq!(pvs_calls.get(), 4);

        // `sync_base_dim` only rewrites entries when `base_dim` actually changes.
        state.sync_base_dim(512);
        assert_eq!(state.entry(h_a.id()).unwrap().base_mip_skip, 2);
        state.sync_base_dim(256);
        assert_eq!(state.entry(h_a.id()).unwrap().base_mip_skip, 3);
    }

    #[test]
    fn throttled_planner_runs_cadence_for_pending_promotions_and_cooldowns() {
        let mut images = Assets::<Image>::default();
        let h_near = dummy_image_handle(&mut images);
        let mut state = TextureStreamingState::default();
        state.register_entry(make_entry(
            h_near.clone(),
            "textures/test/near",
            Vec3::new(100.0, 0.0, 0.0),
            vec![1],
        ));
        let budget = 256 * 1024 * 1024;

        // Initial run promotes immediately.
        let first =
            state.plan_frame_actions_throttled(Vec3::ZERO, 1, 0.016, budget, true, |_| true);
        assert_eq!(
            first,
            vec![StreamAction::Promote {
                asset_id: h_near.id(),
                target_skip: 0,
            }]
        );
        state.mark_transition_complete(h_near.id(), 0);
        let cd_start = state.entry(h_near.id()).unwrap().cooldown_remaining;
        assert!(cd_start > 0.7);

        // Sub-100ms frame skips scanning and leaves cooldown untouched until cadence fires.
        let skipped =
            state.plan_frame_actions_throttled(Vec3::ZERO, 1, 0.016, budget, true, |_| true);
        assert!(skipped.is_empty());
        assert_eq!(
            state.entry(h_near.id()).unwrap().cooldown_remaining,
            cd_start
        );

        // Once accumulated dt reaches >= 0.1s, cadence fires and ticks the accumulated dt.
        let _ = state.plan_frame_actions_throttled(Vec3::ZERO, 1, 0.09, budget, true, |_| true);
        let cd_after = state.entry(h_near.id()).unwrap().cooldown_remaining;
        assert!(
            cd_after < cd_start - 0.09,
            "expected accumulated dt tick: before={cd_start}, after={cd_after}"
        );
    }

    #[test]
    fn reverse_index_rebinds_only_affected_materials_and_updates_incrementally() {
        let mut images = Assets::<Image>::default();
        let img_mutated = dummy_image_handle(&mut images);
        let img_pbr = dummy_image_handle(&mut images);
        let img_unrelated = dummy_image_handle(&mut images);

        let mut q3_assets = Assets::<Q3EnhancedMaterial>::default();
        let q3_hit = q3_assets.add(Q3EnhancedMaterial {
            base: StandardMaterial {
                base_color_texture: Some(img_mutated.clone()),
                ..default()
            },
            extension: Default::default(),
        });
        let q3_pbr_hit = q3_assets.add(Q3EnhancedMaterial {
            base: StandardMaterial {
                base_color_texture: Some(img_unrelated.clone()),
                normal_map_texture: Some(img_pbr.clone()),
                ..default()
            },
            extension: crate::render::material::Q3EnhancedExtension {
                height_texture: Some(img_pbr.clone()),
                ..default()
            },
        });
        let q3_miss = q3_assets.add(Q3EnhancedMaterial {
            base: StandardMaterial {
                base_color_texture: Some(img_unrelated.clone()),
                ..default()
            },
            extension: Default::default(),
        });

        let mut std_assets = Assets::<StandardMaterial>::default();
        let std_hit = std_assets.add(StandardMaterial {
            base_color_texture: Some(img_mutated.clone()),
            ..default()
        });
        let std_miss = std_assets.add(StandardMaterial {
            base_color_texture: Some(img_unrelated.clone()),
            ..default()
        });

        let mut index = ImageMaterialIndex::default();
        let mut q3_cur = MessageCursor::default();
        let mut std_cur = MessageCursor::default();
        let mut q3_events = Messages::<AssetEvent<Q3EnhancedMaterial>>::default();
        let std_events = Messages::<AssetEvent<StandardMaterial>>::default();

        index.sync_q3(&q3_assets, Some(&q3_events), &mut q3_cur);
        index.sync_std(&std_assets, Some(&std_events), &mut std_cur);

        // Mutating `img_mutated` + `img_pbr` touches ONLY `q3_hit`, `q3_pbr_hit` (deduplicated
        // even though it references `img_pbr` in two slots), and `std_hit` (3 total).
        let mut mutated = HashSet::new();
        mutated.insert(img_mutated.id());
        mutated.insert(img_pbr.id());
        let rebound =
            index.rebind_for_images(&mutated, Some(&mut q3_assets), Some(&mut std_assets));
        assert_eq!(rebound, 3);

        // Incremental `AssetEvent::Removed` removes `q3_hit` from the reverse index cleanly.
        q3_events.write(AssetEvent::Removed { id: q3_hit.id() });
        index.sync_q3(&q3_assets, Some(&q3_events), &mut q3_cur);
        let rebound_after_remove =
            index.rebind_for_images(&mutated, Some(&mut q3_assets), Some(&mut std_assets));
        assert_eq!(rebound_after_remove, 2);

        let _ = (q3_pbr_hit, q3_miss, std_hit, std_miss);
    }

    #[test]
    fn streaming_system_rebinds_materials_once_on_deferred_frame_only() {
        let mut app = App::new();
        app.add_plugins((MinimalPlugins, bevy::asset::AssetPlugin::default()))
            .init_asset::<Image>()
            .init_asset::<Q3EnhancedMaterial>()
            .init_asset::<StandardMaterial>()
            .insert_resource(RenderSettings::with_preset(VisualPreset::EtGold))
            .init_resource::<RenderCvarState>()
            .init_resource::<TextureStreamingState>()
            .add_systems(Update, update_texture_streaming_system);

        app.world_mut().spawn((
            Camera3d::default(),
            GlobalTransform::from_translation(Vec3::new(5000.0, 0.0, 0.0)),
        ));

        let (img_target, img_other) = {
            let mut images = app.world_mut().resource_mut::<Assets<Image>>();
            (
                dummy_image_handle(&mut images),
                dummy_image_handle(&mut images),
            )
        };
        let (q3_hit, q3_miss) = {
            let mut mats = app.world_mut().resource_mut::<Assets<Q3EnhancedMaterial>>();
            let hit = mats.add(Q3EnhancedMaterial {
                base: StandardMaterial {
                    base_color_texture: Some(img_target.clone()),
                    ..default()
                },
                extension: Default::default(),
            });
            let miss = mats.add(Q3EnhancedMaterial {
                base: StandardMaterial {
                    base_color_texture: Some(img_other.clone()),
                    ..default()
                },
                extension: Default::default(),
            });
            (hit, miss)
        };

        // Frame 1: seed the reverse index before any texture mutates.
        app.update();
        let mut q3_ev_cursor = MessageCursor::<AssetEvent<Q3EnhancedMaterial>>::default();
        let _ = q3_ev_cursor
            .read(
                app.world()
                    .resource::<Messages<AssetEvent<Q3EnhancedMaterial>>>(),
            )
            .count();

        // Register `img_target` as currently promoted (`current_mip_skip = 0`) with a cached
        // reduced demotion tail so fast zero-I/O demotion triggers immediately at distance 5000u.
        let tail = StreamedMipTail::from_shared_bytes(
            4,
            4,
            1,
            TextureFormat::Rgba8UnormSrgb,
            2,
            Arc::from(vec![128; 64]),
        );
        let mut entry = make_entry(
            img_target.clone(),
            "textures/test/demote_me",
            Vec3::ZERO,
            vec![1],
        );
        entry.current_mip_skip = 0;
        entry.demoted_tail = Some(tail);
        app.world_mut()
            .resource_mut::<TextureStreamingState>()
            .register_entry(entry);

        // Frame 2: fast demotion mutates `img_target`, queues deferred rebind, and emits ZERO
        // same-frame `AssetEvent::Modified` on materials.
        app.update();
        let modified_f2: Vec<AssetId<Q3EnhancedMaterial>> = q3_ev_cursor
            .read(
                app.world()
                    .resource::<Messages<AssetEvent<Q3EnhancedMaterial>>>(),
            )
            .filter_map(|e| match *e {
                AssetEvent::Modified { id } => Some(id),
                _ => None,
            })
            .collect();
        assert!(
            modified_f2.is_empty(),
            "same-frame rebind must be dropped: {modified_f2:?}"
        );

        // Frame 3: single deferred rebind pass marks ONLY `q3_hit` modified once (not `q3_miss`).
        app.update();
        let modified_f3: Vec<AssetId<Q3EnhancedMaterial>> = q3_ev_cursor
            .read(
                app.world()
                    .resource::<Messages<AssetEvent<Q3EnhancedMaterial>>>(),
            )
            .filter_map(|e| match *e {
                AssetEvent::Modified { id } => Some(id),
                _ => None,
            })
            .collect();
        assert_eq!(modified_f3, vec![q3_hit.id()]);

        // Frame 4: no further redundant material modifications.
        app.update();
        let modified_f4: Vec<AssetId<Q3EnhancedMaterial>> = q3_ev_cursor
            .read(
                app.world()
                    .resource::<Messages<AssetEvent<Q3EnhancedMaterial>>>(),
            )
            .filter_map(|e| match *e {
                AssetEvent::Modified { id } => Some(id),
                _ => None,
            })
            .collect();
        assert!(modified_f4.is_empty());
        let _ = q3_miss;
    }

    #[test]
    fn fixed_pbr_vram_bytes_counts_against_streaming_budget() {
        let mut images = Assets::<Image>::default();
        let h = dummy_image_handle(&mut images);
        let mut state = TextureStreamingState::default();
        state.register_entry(make_entry(
            h.clone(),
            "textures/test/wall",
            Vec3::new(100.0, 0.0, 0.0),
            vec![1],
        ));
        // Total budget = 24 MiB. One 2K texture takes ~21.33 MiB promoted (1.33 MiB at skip 2).
        // With 16 MiB of fixed procedural PBR maps already resident, promoting to 2K (21.33 MiB)
        // would push residency to 37.33 MiB > 24 MiB, so planner must cap at intermediate mip 1
        // (~5.33 MiB -> 21.33 MiB <= 24 MiB)!
        let budget = 24 * 1024 * 1024;
        state.set_fixed_pbr_vram_bytes(16 * 1024 * 1024);
        let actions = state.plan_frame_actions(Vec3::ZERO, 0.016, budget, true, |_| true);
        assert_eq!(
            actions,
            vec![StreamAction::Promote {
                asset_id: h.id(),
                target_skip: 1,
            }]
        );
        state.mark_transition_complete(h.id(), 1);
        assert!(state.resident_vram_bytes() <= budget);
        assert!(state.resident_vram_bytes() > 16 * 1024 * 1024);
    }

    #[test]
    fn direct_downsampled_mip_builders_skip_top_mips_and_preserve_linear_energy() {
        let checker = image::RgbaImage::from_fn(64, 64, |x, y| {
            if (x + y).is_multiple_of(2) {
                image::Rgba([255, 255, 255, 255])
            } else {
                image::Rgba([0, 0, 0, 255])
            }
        });
        let img = build_downsampled_rgba_mip_image(
            &checker,
            TextureFormat::Rgba8UnormSrgb,
            true,
            false,
            MipFilterMode::LinearHighQuality,
            2,
        );
        assert_eq!(img.texture_descriptor.size.width, 16);
        assert_eq!(img.texture_descriptor.size.height, 16);
        assert_eq!(img.texture_descriptor.mip_level_count, 5);
        // 50% linear light averages to ~188 sRGB, not naive 128.
        let r0 = img.data.as_ref().unwrap()[0];
        assert!((185..=190).contains(&r0), "expected linear ~188, got {r0}");

        // Direct normal downsample keeps unit Z-up normals.
        let flat_n = image::RgbaImage::from_pixel(32, 32, image::Rgba([128, 128, 255, 255]));
        let (n_img, lengths) =
            build_downsampled_normal_mip_image(&flat_n, MipFilterMode::LinearHighQuality, 1);
        assert_eq!(n_img.texture_descriptor.size.width, 16);
        assert_eq!(n_img.texture_descriptor.size.height, 16);
        assert_eq!(n_img.texture_descriptor.mip_level_count, 5);
        assert!(lengths.is_some());

        // Direct R8 downsample builds a compact 1-channel mip chain.
        let h_src = image::RgbaImage::from_pixel(32, 32, image::Rgba([200, 0, 0, 255]));
        let r8_img = build_downsampled_r8_mip_image(&h_src, 2);
        assert_eq!(r8_img.texture_descriptor.format, TextureFormat::R8Unorm);
        assert_eq!(r8_img.texture_descriptor.size.width, 8);
        assert_eq!(r8_img.texture_descriptor.size.height, 8);
        assert_eq!(r8_img.texture_descriptor.mip_level_count, 4);
        assert_eq!(r8_img.data.as_ref().unwrap()[0], 200);
    }

    #[test]
    fn shared_mip_tail_reuses_single_arc_without_cloning_bytes() {
        let backing: Arc<[u8]> = Arc::from(vec![42u8; 64]);
        let tail = StreamedMipTail::from_shared_bytes(
            4,
            4,
            1,
            TextureFormat::Rgba8UnormSrgb,
            2,
            Arc::clone(&backing),
        );
        let tail_clone = tail.clone();
        assert_eq!(tail.memory_bytes(), 64);
        assert!(Arc::ptr_eq(
            tail.shared_bytes().expect("shared"),
            tail_clone.shared_bytes().expect("shared clone"),
        ));
        assert!(Arc::ptr_eq(&backing, tail.shared_bytes().expect("shared")));
        assert_eq!(Arc::strong_count(&backing), 3);

        let img = tail
            .to_bevy_image(TextureQuality::default().sampler_descriptor(false, false))
            .expect("image from shared tail");
        assert_eq!(img.data.as_deref(), Some(backing.as_ref()));
    }
}
