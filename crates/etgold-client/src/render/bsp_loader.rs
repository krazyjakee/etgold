//! IBSP v47 Bevy scene loader: VFS texture decoding with magenta/charcoal checkerboard fallback,
//! worldspawn batching by `(cell, shader, lightmap atlas page)`, curvature-adaptive Bezier patch
//! tessellation (`r_subdivisions = 6` on curved directions), inline brush submodel extraction
//! (`*1`, `*2`, ...), per-view PVS visibility culling, live map loading, shader-driven vertex
//! colour encoding (`rgbGen`/`alphaGen vertex`, vertex-lit faces), multi-stage layer texture
//! loading (`animMap`), and CPU `deformVertexes` (`wave`/`move`/`bulge`/`autosprite`).

use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;

use bevy::asset::RenderAssetUsages;
use bevy::camera::primitives::Aabb;
use bevy::camera::visibility::{NoAutoAabb, RenderLayers};
use bevy::ecs::system::SystemParam;
use bevy::image::ImageSampler;
use bevy::light::{DirectionalLightShadowMap, NotShadowCaster};
use bevy::mesh::{Indices, PrimitiveTopology, VertexAttributeValues};
use bevy::pbr::Lightmap;
use bevy::prelude::*;
use bevy::render::render_resource::{Extent3d, TextureDimension, TextureFormat};
use etgold_bsp::{BspFace, BspMap, DEFAULT_PATCH_SUBDIVISIONS, FaceType};
use etgold_cvar::CvarRegistry;
use etgold_physics::{ClipMap, MASK_ALL};
use etgold_shader::eval::{
    AUTOSPRITE_QUAD_UVS, apply_vertex_deforms, autosprite_quad, autosprite2_quad, has_autosprite,
    has_positional_deform,
};
use etgold_shader::{
    DeformVertexes, MapSource, ShaderDef, ShaderLibrary, ShaderStage, TcGen, normalize_shader_name,
};
use etgold_vfs::{Vfs, VfsConfig, VfsError};
use image::{ImageFormat, RgbaImage};

use super::coords::{
    bevy_to_et_normal, bevy_to_et_pos, et_angles_to_bevy_quat, et_to_bevy_normal, et_to_bevy_pos,
    et_to_bevy_tangent,
};
use super::freecam::FreeCamController;
use super::image_quality::{
    DEFAULT_MAP_OVERBRIGHT_BITS, MAX_ANISOTROPY, RenderCvarState, TextureLoadFlags, TextureQuality,
    apply_picmip, build_texture_image, build_texture_image_from_raw, lightmap_overbright_from_bits,
};
use super::lighting::{
    LightmapTile, MapEntity, MapLightmaps, build_map_lightmaps, spawn_map_lighting,
};
use super::material::{
    Q3_MAX_STAGE_LAYERS, Q3_META_ALLOW_FOLIAGE_SWAY, Q3EnhancedMaterial, Q3LightingModel,
    Q3MaterialAnimation, Q3MaterialAnimations, Q3MaterialBuildInputs, Q3StageAnimation,
    VertexColorEncoding, build_q3_enhanced_material, compute_exp_meta_flags,
    generate_multiscale_normal_and_height_map, generate_procedural_normal_map,
    generate_procedural_roughness_map, lighting_model, map_alpha_mode, plan_stage_layers,
    primary_diffuse_stage, repeating_linear_sampler, shader_uses_lightmap, stage_texture_frames,
};
use super::presets::RenderSettings;
use super::shader_remap::ShaderRemapState;
use super::multiview::MULTIVIEW_SCENE_LAYER;
use super::sky::{SKY_PORTAL_SCENE_LAYER, SkyPortalCamera, SkyPortalState, SkyRenderState};
use super::visual_lab::{
    VisualLabConfig, VisualLabFoliageSway, VisualLabRuntimeAssets, adaptive_patch_subdivisions,
    resolve_cosmetic_sidecar_image,
};
use crate::ui::CvarStore;
use crate::ui::video::VidRestartEvent;

/// Q3 `SURF_SKY` surface flag bit (`0x4`).
const SURF_SKY: i32 = 0x4;
/// Q3 `SURF_NODRAW` surface flag bit (`0x80`).
const SURF_NODRAW: i32 = 0x80;

/// Supported texture extensions searched in Q3/W:ET priority order.
const TEXTURE_EXTENSIONS: [&str; 5] = ["tga", "jpg", "jpeg", "png", "dds"];

/// Resource holding the mounted [`Vfs`] and parsed [`ShaderLibrary`] used for loading BSP maps
/// and textures on demand.
#[derive(Resource, Clone)]
pub struct MapVfsResource {
    pub vfs: Arc<Vfs>,
    pub shaders: Arc<ShaderLibrary>,
}

impl MapVfsResource {
    /// Wrap an already-mounted [`Vfs`] and load all `scripts/*.shader` scripts from it.
    #[must_use]
    pub fn new(vfs: Vfs) -> Self {
        let shaders = ShaderLibrary::load_from_vfs(&vfs);
        Self {
            vfs: Arc::new(vfs),
            shaders: Arc::new(shaders),
        }
    }

    /// Mount a [`Vfs`] from [`VfsConfig`] and load its [`ShaderLibrary`].
    pub fn from_config(config: VfsConfig) -> Result<Self, VfsError> {
        let vfs = Vfs::mount(config)?;
        Ok(Self::new(vfs))
    }
}

/// Message requesting that the renderer load or hot-switch to a new IBSP v47 map.
#[derive(Message, Debug, Clone)]
pub struct LoadMapRequest {
    /// Bare map name (e.g. `"oasis"`) or VFS path (e.g. `"maps/oasis.bsp"`).
    pub map_name: String,
}

impl LoadMapRequest {
    /// Create a new [`LoadMapRequest`] for `map_name`.
    #[must_use]
    pub fn new(map_name: impl Into<String>) -> Self {
        Self {
            map_name: map_name.into(),
        }
    }
}

/// PVS visibility cluster membership attached to each worldspawn geometry batch entity.
#[derive(Component, Debug, Clone, PartialEq, Eq)]
pub struct PvsCluster {
    /// Primary PVS cluster used as the batch grouping key (`-1` if outside/unclustered).
    pub primary: i32,
    /// Sorted unique list of all PVS clusters whose leaves reference a face in this batch.
    pub clusters: Vec<i32>,
}

impl PvsCluster {
    /// Create a [`PvsCluster`] belonging to a single cluster index.
    #[must_use]
    pub fn single(cluster: i32) -> Self {
        Self {
            primary: cluster,
            clusters: vec![cluster],
        }
    }

    /// Creates a [`PvsCluster`] from a sorted cluster list (e.g. [`BspMap::box_clusters`]).
    /// An empty list (outside the clustered world) stays potentially visible from everywhere.
    #[must_use]
    pub fn from_clusters(clusters: Vec<i32>) -> Self {
        Self {
            primary: clusters.first().copied().unwrap_or(-1),
            clusters,
        }
    }

    /// Returns `true` if any cluster in this batch is potentially visible from `camera_cluster`.
    #[must_use]
    pub fn is_visible_from(&self, bsp: &BspMap, camera_cluster: i32) -> bool {
        if camera_cluster < 0 || self.clusters.is_empty() {
            return true;
        }
        self.clusters
            .iter()
            .any(|&c| bsp.is_cluster_visible(camera_cluster, c))
    }
}

/// Marks [`PvsCluster`] entities whose [`Visibility`] is owned by another system (static map
/// lights' preset budget, inline brush models' server state): [`pvs_visibility_system`] culls
/// them through their per-view [`RenderLayers`] only (`RenderLayers::none()` when no view's
/// PVS reaches them) and never writes their [`Visibility`].
#[derive(Component, Debug, Clone, Copy, Default)]
pub struct PvsCullByLayers;

/// Render layers of world content seen by every scene view: the main view (`0`), the sky
/// portal camera ([`SKY_PORTAL_SCENE_LAYER`]) and the multiview PIP cameras
/// ([`MULTIVIEW_SCENE_LAYER`]).
#[must_use]
pub fn all_scene_layers() -> RenderLayers {
    scene_layers(true, true, true)
}

/// Per-view scene layers (#207): `main` = layer `0`, `portal` = [`SKY_PORTAL_SCENE_LAYER`],
/// `multiview` = [`MULTIVIEW_SCENE_LAYER`]. All `false` yields `RenderLayers::none()`.
#[must_use]
pub fn scene_layers(main: bool, portal: bool, multiview: bool) -> RenderLayers {
    let mut layers = RenderLayers::none();
    if main {
        layers = layers.with(0);
    }
    if portal {
        layers = layers.with(SKY_PORTAL_SCENE_LAYER);
    }
    if multiview {
        layers = layers.with(MULTIVIEW_SCENE_LAYER);
    }
    layers
}

/// Component tagging a spawned inline brush submodel entity (`*1`, `*2`, ...) so gameplay
/// systems can locate and animate doors, tanks, bridges, and func_explosive movers.
#[derive(Component, Debug, Clone, Copy, PartialEq, Eq)]
pub struct InlineBrushModel {
    pub model_index: usize,
}

/// A single batched `(shader, lightmap)` mesh part belonging to an inline brush submodel.
#[derive(Debug, Clone)]
pub struct SubmodelMeshPart {
    pub mesh: Handle<Mesh>,
    pub material: Handle<Q3EnhancedMaterial>,
    pub lightmap: Option<Handle<Image>>,
    /// [`Lightmap::uv_rect`] of [`Self::lightmap`] (full page unless the part keeps its own
    /// lightmap coordinates for `tcGen lightmap` stages).
    pub lightmap_uv_rect: Rect,
    /// Optional CPU `deformVertexes` capture for deformed inline brush submodel surfaces.
    pub deform: Option<Q3DeformedSurface>,
    /// Conservative mesh-space bounds of [`Self::deform`] (max deform amplitude / sprite radius).
    pub deform_aabb: Option<Aabb>,
    /// `false` for glass / water / blended / decal / fullbright / foliage parts (#213).
    pub casts_shadows: bool,
}

/// Center-ray BSP surface readout populated while Dev Tools' Shader Overlay is enabled (#124).
#[derive(Resource, Debug, Clone, Default, PartialEq)]
pub struct CrosshairShaderInfo {
    /// Shader name of the BSP face under the camera crosshair (`None` if no hit).
    pub shader_name: Option<String>,
    /// Distance in Quake units from the camera to the hit surface.
    pub distance: f32,
    /// `SURF_*` surface flags from ClipMap or BSP shader lump.
    pub surface_flags: u32,
    /// `CONTENTS_*` content flags from ClipMap or BSP shader lump.
    pub contents: u32,
    /// BSP face geometry kind (`"Planar"`, `"Patch"`, `"Mesh"`, `"Foliage"`).
    pub face_type: Option<&'static str>,
    /// BSP lightmap index of the hit face, if any.
    pub lightmap_num: Option<i32>,
    /// Current camera BSP PVS cluster (`-1` if outside world).
    pub cluster: i32,
}

/// Resource storing the currently loaded [`BspMap`], decoded lightmap handles, and extracted
/// inline brush submodel meshes (`*1`, `*2`, ...) for dynamic movers.
#[derive(Resource, Default)]
pub struct LoadedMapAssets {
    /// Normalized name of the currently loaded map, if any.
    pub map_name: Option<String>,
    /// Shared parsed [`BspMap`] used for PVS culling, lightgrid sampling, and collision sync.
    pub bsp: Option<Arc<BspMap>>,
    /// Lightmap atlas pages and per-`lightmap_num` placements (`Rgba8UnormSrgb`, #213).
    pub lightmaps: MapLightmaps,
    /// Inline brush submodel parts keyed by model index (`1` = `*1`, `2` = `*2`, ...).
    pub inline_models: HashMap<usize, Vec<SubmodelMeshPart>>,
    /// Recommended initial camera / viewer spawn transform in Bevy Y-up space.
    pub spawn_transform: Transform,
    /// Number of foliage instances expanded from BSP foliage surfaces (sum of `patchWidth`).
    pub foliage_instances: usize,
    /// Sorted PVS clusters containing sky surfaces; the sky portal camera idles while none of
    /// them is potentially visible from the main view (#207).
    pub sky_clusters: Vec<i32>,
}

#[derive(Clone)]
struct CachedDiffuse {
    handle: Handle<Image>,
    found: bool,
    dims: Option<(u32, u32)>,
}

/// Cache of decoded VFS diffuse textures, drop-in/procedural normal maps, roughness maps,
/// height maps (`#193`), local cosmetic PBR sidecars (`#202`), and the procedural missing-texture
/// checkerboard fallback.
///
/// Textures get CPU mip chains and `r_picmip` downscaling (#64) according to
/// [`TextureCache::quality`] and the per-shader [`TextureLoadFlags`].
#[derive(Resource, Default)]
pub struct TextureCache {
    diffuse: HashMap<(String, bool, TextureLoadFlags), CachedDiffuse>,
    normals: HashMap<String, Handle<Image>>,
    roughness: HashMap<(String, u8, u8), Handle<Image>>,
    heights: HashMap<String, Handle<Image>>,
    missing_fallback: Option<Handle<Image>>,
    /// Active picmip / filtering / anisotropy used for new loads.
    quality: TextureQuality,
    /// Visual Lab (`#193`): whether multi-scale Gaussian normal + height synthesis is enabled.
    multiscale_normals: bool,
    /// Visual Lab (`#202`): optional local cosmetic PBR sidecar root (`<homepath>/etgold_pbr`).
    sidecar_root: Option<std::path::PathBuf>,
    /// Visual Lab (`#202`): count of cosmetic sidecar textures resolved on the current map.
    sidecar_hits: usize,
}

impl TextureCache {
    /// Clear cached handles (optional when switching mod directories).
    pub fn clear(&mut self) {
        self.diffuse.clear();
        self.normals.clear();
        self.roughness.clear();
        self.heights.clear();
    }

    /// Configures Visual Lab PBR generation & local cosmetic sidecar options for the next map load.
    pub fn configure_visual_lab(
        &mut self,
        multiscale_normals: bool,
        sidecar_root: Option<std::path::PathBuf>,
    ) {
        if self.multiscale_normals != multiscale_normals || self.sidecar_root != sidecar_root {
            self.normals.clear();
            self.roughness.clear();
            self.heights.clear();
            self.multiscale_normals = multiscale_normals;
            self.sidecar_root = sidecar_root;
        }
        self.sidecar_hits = 0;
    }

    /// Count of cosmetic PBR sidecar textures resolved on the most recently loaded map (`#202`).
    #[must_use]
    pub const fn sidecar_hits(&self) -> usize {
        self.sidecar_hits
    }

    /// Returns cached `(width, height)` dimensions of a diffuse texture, if known.
    #[must_use]
    pub fn cached_diffuse_dims(
        &self,
        texture_path: &str,
        clamped: bool,
        flags: TextureLoadFlags,
    ) -> Option<(u32, u32)> {
        let key = (normalize_shader_name(texture_path), clamped, flags);
        self.diffuse.get(&key).and_then(|c| c.dims)
    }

    /// Active texture quality.
    #[must_use]
    pub fn quality(&self) -> TextureQuality {
        self.quality
    }

    /// Updates the texture quality. A new `r_picmip` drops cached textures so the next map
    /// load decodes them at the new size (latched, like ET); filter / anisotropy changes are
    /// applied to every cached texture immediately.
    pub fn set_quality(&mut self, quality: TextureQuality, images: &mut Assets<Image>) {
        if quality == self.quality {
            return;
        }
        let picmip_changed = quality.picmip != self.quality.picmip;
        self.quality = quality;
        if picmip_changed {
            self.clear();
            return;
        }
        let handles = self
            .diffuse
            .values()
            .map(|c| c.handle.clone())
            .chain(self.normals.values().cloned())
            .chain(self.roughness.values().cloned());
        for handle in handles {
            if Some(&handle) == self.missing_fallback.as_ref() {
                continue;
            }
            if let Some(mut image) = images.get_mut(&handle) {
                quality.retune_image_sampler(&mut image);
            }
        }
    }

    /// Builds a GPU image (with mip chain unless `flags.mipmaps` is off) and sampler.
    fn make_image(
        &self,
        rgba: &RgbaImage,
        format: TextureFormat,
        label: &str,
        clamped: bool,
        flags: TextureLoadFlags,
    ) -> Image {
        let mut image = build_texture_image(rgba, format, flags.mipmaps);
        let has_mips = image.texture_descriptor.mip_level_count > 1;
        image.sampler =
            ImageSampler::Descriptor(self.quality.sampler_descriptor(label, clamped, has_mips));
        image
    }

    /// Builds a GPU image from owned RGBA8 bytes without cloning level 0.
    #[allow(clippy::too_many_arguments)]
    fn make_image_from_raw(
        &self,
        width: u32,
        height: u32,
        raw: Vec<u8>,
        format: TextureFormat,
        label: &str,
        clamped: bool,
        flags: TextureLoadFlags,
    ) -> Image {
        let mut image = build_texture_image_from_raw(width, height, raw, format, flags.mipmaps);
        let has_mips = image.texture_descriptor.mip_level_count > 1;
        image.sampler =
            ImageSampler::Descriptor(self.quality.sampler_descriptor(label, clamped, has_mips));
        image
    }

    /// Return (or lazily create) the high-contrast magenta/charcoal checkerboard fallback image.
    pub fn missing_fallback(&mut self, images: &mut Assets<Image>) -> Handle<Image> {
        self.missing_fallback
            .get_or_insert_with(|| images.add(create_missing_texture_image()))
            .clone()
    }

    /// Load and cache a diffuse texture from `Vfs`, returning `(Handle<Image>, Option<Arc<RgbaImage>>)`.
    /// Never panics on missing or malformed image files; falls back to the checkerboard image.
    ///
    /// Note: decoded RGBA pixels are returned transiently on cache miss for procedural PBR map
    /// generation and are not retained permanently in the cache.
    pub fn load_diffuse(
        &mut self,
        vfs: &Vfs,
        images: &mut Assets<Image>,
        texture_path: &str,
        clamped: bool,
    ) -> (Handle<Image>, Option<Arc<RgbaImage>>) {
        self.load_diffuse_with(
            vfs,
            images,
            texture_path,
            clamped,
            TextureLoadFlags::default(),
        )
    }

    /// [`Self::load_diffuse`] honouring a shader's `nopicmip` / `nomipmaps` flags.
    pub fn load_diffuse_with(
        &mut self,
        vfs: &Vfs,
        images: &mut Assets<Image>,
        texture_path: &str,
        clamped: bool,
        flags: TextureLoadFlags,
    ) -> (Handle<Image>, Option<Arc<RgbaImage>>) {
        let key = (normalize_shader_name(texture_path), clamped, flags);
        if let Some(cached) = self.diffuse.get(&key) {
            return (cached.handle.clone(), None);
        }

        let (entry, transient_rgba) = match decode_rgba_from_vfs(vfs, texture_path) {
            Some(rgba) => {
                let dims = Some(rgba.dimensions());
                let rgba = apply_picmip(rgba, flags.picmip_levels(&self.quality));
                let image =
                    self.make_image(&rgba, TextureFormat::Rgba8UnormSrgb, &key.0, clamped, flags);
                (
                    CachedDiffuse {
                        handle: images.add(image),
                        found: true,
                        dims,
                    },
                    Some(Arc::new(rgba)),
                )
            }
            None => {
                tracing::debug!(
                    texture = texture_path,
                    "texture missing in VFS; using fallback checkerboard"
                );
                (
                    CachedDiffuse {
                        handle: self.missing_fallback(images),
                        found: false,
                        dims: None,
                    },
                    None,
                )
            }
        };

        let handle = entry.handle.clone();
        self.diffuse.insert(key, entry);
        (handle, transient_rgba)
    }

    /// Load and cache a diffuse texture from `Vfs`, returning `Some(Handle<Image>)` only when the
    /// texture actually exists in `Vfs` (avoiding double decodes when callers need a missing-asset
    /// fallback different from the checkerboard).
    pub fn load_diffuse_if_present(
        &mut self,
        vfs: &Vfs,
        images: &mut Assets<Image>,
        texture_path: &str,
        clamped: bool,
        flags: TextureLoadFlags,
    ) -> Option<Handle<Image>> {
        let key = (normalize_shader_name(texture_path), clamped, flags);
        if let Some(cached) = self.diffuse.get(&key) {
            return cached.found.then(|| cached.handle.clone());
        }

        let entry = match decode_rgba_from_vfs(vfs, texture_path) {
            Some(rgba) => {
                let rgba = apply_picmip(rgba, flags.picmip_levels(&self.quality));
                let (w, h) = rgba.dimensions();
                let image = self.make_image_from_raw(
                    w,
                    h,
                    rgba.into_raw(),
                    TextureFormat::Rgba8UnormSrgb,
                    &key.0,
                    clamped,
                    flags,
                );
                CachedDiffuse {
                    handle: images.add(image),
                    found: true,
                    dims: Some((w, h)),
                }
            }
            None => CachedDiffuse {
                handle: self.missing_fallback(images),
                found: false,
                dims: None,
            },
        };
        let found_handle = entry.found.then(|| entry.handle.clone());
        self.diffuse.insert(key, entry);
        found_handle
    }

    /// Load a drop-in normal map override (`<base>_n.{tga,png,jpg,dds}`) from VFS, or generate
    /// and cache a procedural Sobel normal map from `diffuse_rgba`.
    pub fn load_or_generate_normal(
        &mut self,
        vfs: &Vfs,
        images: &mut Assets<Image>,
        texture_path: &str,
        diffuse_rgba: Option<&RgbaImage>,
    ) -> Option<Handle<Image>> {
        let base_key = normalize_shader_name(texture_path);
        if let Some(handle) = self.normals.get(&base_key) {
            return Some(handle.clone());
        }

        // Prefer local Visual Lab cosmetic PBR sidecar (`<homepath>/etgold_pbr/<path>_n.*`, #202),
        // then VFS drop-in override `<path>_n.<ext>`, then multi-scale (#193) or Sobel procedural.
        let override_base = format!("{base_key}_n");
        let sidecar_n = self
            .sidecar_root
            .as_deref()
            .and_then(|root| resolve_cosmetic_sidecar_image(root, &base_key, "_n"));
        if sidecar_n.is_some() {
            self.sidecar_hits += 1;
        }
        let handle = if let Some(override_rgba) =
            sidecar_n.or_else(|| decode_rgba_from_vfs(vfs, &override_base))
        {
            let rgba = apply_picmip(
                override_rgba,
                TextureLoadFlags::default().picmip_levels(&self.quality),
            );
            let (w, h) = rgba.dimensions();
            images.add(self.make_image_from_raw(
                w,
                h,
                rgba.into_raw(),
                TextureFormat::Rgba8Unorm,
                &override_base,
                false,
                TextureLoadFlags::default(),
            ))
        } else {
            let decoded_fallback;
            let rgba = match diffuse_rgba {
                Some(r) => r,
                None => {
                    let raw = decode_rgba_from_vfs(vfs, texture_path)?;
                    decoded_fallback = apply_picmip(
                        raw,
                        TextureLoadFlags::default().picmip_levels(&self.quality),
                    );
                    &decoded_fallback
                }
            };
            if self.multiscale_normals {
                let (normal_img, height_img) = generate_multiscale_normal_and_height_map(rgba);
                let h_handle = images.add(self.with_mips(height_img));
                self.heights.insert(base_key.clone(), h_handle);
                images.add(self.with_mips(normal_img))
            } else {
                images.add(self.with_mips(generate_procedural_normal_map(rgba)))
            }
        };

        self.normals.insert(base_key, handle.clone());
        Some(handle)
    }

    /// Loads an optional cosmetic height map (`_h` sidecar `#202`, or multi-scale height `#193`).
    pub fn load_or_generate_height(
        &mut self,
        vfs: &Vfs,
        images: &mut Assets<Image>,
        texture_path: &str,
        diffuse_rgba: Option<&RgbaImage>,
    ) -> Option<Handle<Image>> {
        let base_key = normalize_shader_name(texture_path);
        if let Some(handle) = self.heights.get(&base_key) {
            return Some(handle.clone());
        }
        if let Some(sidecar_h) = self
            .sidecar_root
            .as_deref()
            .and_then(|root| resolve_cosmetic_sidecar_image(root, &base_key, "_h"))
        {
            self.sidecar_hits += 1;
            let (w, h) = sidecar_h.dimensions();
            let handle = images.add(self.make_image_from_raw(
                w,
                h,
                sidecar_h.into_raw(),
                TextureFormat::Rgba8Unorm,
                &format!("{base_key}_h"),
                false,
                TextureLoadFlags::default(),
            ));
            self.heights.insert(base_key, handle.clone());
            return Some(handle);
        }
        let decoded_fallback;
        let rgba = match diffuse_rgba {
            Some(r) => r,
            None => {
                decoded_fallback = decode_rgba_from_vfs(vfs, texture_path)?;
                &decoded_fallback
            }
        };
        let (_, height_img) = generate_multiscale_normal_and_height_map(rgba);
        let handle = images.add(self.with_mips(height_img));
        self.heights.insert(base_key, handle.clone());
        Some(handle)
    }

    /// Load a drop-in roughness map (`<base>_r.<ext>`) from VFS or generate and cache a procedural
    /// metallic-roughness texture from `diffuse_rgba` and PBR hints.
    pub fn load_or_generate_roughness(
        &mut self,
        vfs: &Vfs,
        images: &mut Assets<Image>,
        texture_path: &str,
        diffuse_rgba: Option<&RgbaImage>,
        base_roughness: f32,
        metallic: f32,
    ) -> Option<Handle<Image>> {
        let base_key = normalize_shader_name(texture_path);
        let r_q = (base_roughness.clamp(0.0, 1.0) * 100.0).round() as u8;
        let m_q = (metallic.clamp(0.0, 1.0) * 100.0).round() as u8;
        let cache_key = (base_key.clone(), r_q, m_q);

        if let Some(handle) = self.roughness.get(&cache_key) {
            return Some(handle.clone());
        }

        let override_base = format!("{base_key}_r");
        let sidecar_r = self
            .sidecar_root
            .as_deref()
            .and_then(|root| resolve_cosmetic_sidecar_image(root, &base_key, "_r"));
        let sidecar_m = self
            .sidecar_root
            .as_deref()
            .and_then(|root| resolve_cosmetic_sidecar_image(root, &base_key, "_m"));
        if sidecar_r.is_some() {
            self.sidecar_hits += 1;
        }
        if sidecar_m.is_some() {
            self.sidecar_hits += 1;
        }
        let handle = if let Some(mut override_rgba) =
            sidecar_r.or_else(|| decode_rgba_from_vfs(vfs, &override_base))
        {
            // Combine optional cosmetic `_m` metallic sidecar into glTF/Bevy B channel (#202).
            if let Some(m_img) = sidecar_m {
                let (rw, rh) = override_rgba.dimensions();
                let m_resized = if m_img.dimensions() == (rw, rh) {
                    m_img
                } else {
                    image::imageops::resize(&m_img, rw, rh, image::imageops::FilterType::Triangle)
                };
                for (r_px, m_px) in override_rgba.pixels_mut().zip(m_resized.pixels()) {
                    r_px[2] = m_px[0];
                }
            }
            let rgba = apply_picmip(
                override_rgba,
                TextureLoadFlags::default().picmip_levels(&self.quality),
            );
            let (w, h) = rgba.dimensions();
            images.add(self.make_image_from_raw(
                w,
                h,
                rgba.into_raw(),
                TextureFormat::Rgba8Unorm,
                &override_base,
                false,
                TextureLoadFlags::default(),
            ))
        } else {
            let decoded_fallback;
            let rgba = match diffuse_rgba {
                Some(r) => r,
                None => {
                    let raw = decode_rgba_from_vfs(vfs, texture_path)?;
                    decoded_fallback = apply_picmip(
                        raw,
                        TextureLoadFlags::default().picmip_levels(&self.quality),
                    );
                    &decoded_fallback
                }
            };
            images.add(self.with_mips(generate_procedural_roughness_map(
                rgba,
                base_roughness,
                metallic,
            )))
        };

        self.roughness.insert(cache_key, handle.clone());
        Some(handle)
    }

    /// Rebuilds a procedurally generated single-level map with a mip chain (filtered normals
    /// are renormalised by the PBR shader) directly from its owned pixel buffer.
    fn with_mips(&self, generated: Image) -> Image {
        let size = generated.texture_descriptor.size;
        let format = generated.texture_descriptor.format;
        let label = match &generated.sampler {
            ImageSampler::Descriptor(d) => d.label.clone().unwrap_or_default(),
            ImageSampler::Default => String::new(),
        };
        let Some(data) = generated.data else {
            return create_missing_texture_image();
        };
        self.make_image_from_raw(
            size.width,
            size.height,
            data,
            format,
            &label,
            false,
            TextureLoadFlags::default(),
        )
    }
}

/// Procedurally generate a 64×64 high-contrast magenta / charcoal checkerboard fallback [`Image`].
#[must_use]
pub fn create_missing_texture_image() -> Image {
    const SIZE: u32 = 64;
    const CELL: u32 = 8;
    const MAGENTA: [u8; 4] = [255, 0, 220, 255];
    const CHARCOAL: [u8; 4] = [30, 30, 36, 255];

    let mut data = Vec::with_capacity((SIZE * SIZE * 4) as usize);
    for y in 0..SIZE {
        for x in 0..SIZE {
            let even = ((x / CELL) + (y / CELL)).is_multiple_of(2);
            data.extend_from_slice(if even { &MAGENTA } else { &CHARCOAL });
        }
    }

    let mut image = Image::new(
        Extent3d {
            width: SIZE,
            height: SIZE,
            depth_or_array_layers: 1,
        },
        TextureDimension::D2,
        data,
        TextureFormat::Rgba8UnormSrgb,
        RenderAssetUsages::default(),
    );
    image.sampler = repeating_linear_sampler("etgold_missing_checkerboard");
    image
}

fn decode_image_bytes(bytes: &[u8], path: &str) -> Option<RgbaImage> {
    // TGA has no magic header, so `image::load_from_memory` cannot auto-detect it; use the
    // filename extension first and fall back to magic-byte sniffing.
    if let Some(ext) = path.rsplit('.').next()
        && let Some(fmt) = ImageFormat::from_extension(ext)
        && let Ok(img) = image::load_from_memory_with_format(bytes, fmt)
    {
        return Some(img.to_rgba8());
    }
    image::load_from_memory(bytes)
        .ok()
        .map(|img| img.to_rgba8())
}

/// Attempt to read and decode an image (`.tga`, `.jpg`, `.jpeg`, `.png`, `.dds`) from `Vfs`.
pub(crate) fn decode_rgba_from_vfs(vfs: &Vfs, path: &str) -> Option<RgbaImage> {
    let trimmed = path.trim().replace('\\', "/");
    if trimmed.is_empty() || trimmed.starts_with('$') {
        return None;
    }

    // Try exact path first if it already has an extension.
    if trimmed.contains('.')
        && vfs.exists(&trimmed)
        && let Ok(bytes) = vfs.read_bytes(&trimmed)
        && let Some(rgba) = decode_image_bytes(&bytes, &trimmed)
    {
        return Some(rgba);
    }

    // Try standard W:ET texture extensions in precedence order.
    let stem = normalize_shader_name(&trimmed);
    for ext in TEXTURE_EXTENSIONS {
        let candidate = format!("{stem}.{ext}");
        if vfs.exists(&candidate)
            && let Ok(bytes) = vfs.read_bytes(&candidate)
            && let Some(rgba) = decode_image_bytes(&bytes, &candidate)
        {
            return Some(rgba);
        }
    }

    None
}

/// Undeformed Z-up source geometry captured for CPU `deformVertexes` evaluation.
#[derive(Debug, Clone, Default)]
struct DeformCapture {
    et_positions: Vec<glam::Vec3>,
    et_normals: Vec<glam::Vec3>,
    uvs: Vec<glam::Vec2>,
    quads: Vec<u32>,
    autosprite: bool,
}

/// Intermediate CPU vertex/index accumulator for a single `(cluster, shader, lightmap)` mesh batch.
#[derive(Default)]
struct MeshBatchBuilder {
    positions: Vec<[f32; 3]>,
    normals: Vec<[f32; 3]>,
    uv0s: Vec<[f32; 2]>,
    uv1s: Vec<[f32; 2]>,
    colors: Vec<[f32; 4]>,
    /// Per-vertex tangents: explicit analytic patch tangents (`w = ±1`), `[0; 4]` elsewhere.
    tangents: Vec<[f32; 4]>,
    /// Number of vertices carrying explicit patch tangents.
    explicit_tangents: usize,
    indices: Vec<u32>,
    clusters: BTreeSet<i32>,
    /// Shader-driven vertex colour encoding shared by every face in the batch.
    color_encoding: VertexColorEncoding,
    /// Source geometry for deformed shaders (`None` for static batches).
    deform: Option<DeformCapture>,
    /// `r_drawfoliage` height scale applied to foliage models (`None` = `1.0`).
    foliage_height_scale: Option<f32>,
    /// Number of foliage instances expanded into this batch.
    foliage_instances: usize,
    /// Visual-only Bezier patch subdivision level (`#199`, defaults to `DEFAULT_PATCH_SUBDIVISIONS`).
    patch_subdivisions: usize,
    /// Atlas placement applied to `UV_1` of the faces appended next (`None` = keep as is).
    uv1_tile: Option<LightmapTile>,
    /// Keep `UV_1` (lightmapped, `tcGen lightmap` / `distanceCull` shaders or foliage radix).
    keep_uv1: bool,
    /// Emit `TANGENT` (only when normal / height maps can be bound, i.e. procedural PBR maps).
    want_tangents: bool,
    /// Number of appended non-foliage faces (foliage-only batches cast no shadows, #213).
    solid_faces: usize,
}

/// ET `RB_SurfaceFoliage` "radix" distance multiplier thinning out every other instance
/// (`z *= 1.25` for odd instances, again for `o & 2`). Stored in `UV_1.x` of foliage vertices
/// (foliage is vertex-lit, so the lightmap channel is free) for the `distanceCull` fade.
#[must_use]
pub fn foliage_radix(instance: usize) -> f32 {
    if instance & 1 == 0 {
        1.0
    } else if instance & 2 == 0 {
        1.25
    } else {
        1.5625
    }
}

/// Returns `true` when `q3_enhanced.wgsl` reads `UV_1` for `shader` without a bound lightmap:
/// `tcGen lightmap` texture stages and the `distanceCull` radix.
fn shader_reads_lightmap_uv(shader: &ShaderDef) -> bool {
    shader.distance_cull.is_some() || shader_has_lightmap_tcgen_texture(shader)
}

/// Returns `true` when a texture stage samples with lightmap coordinates (`tcGen lightmap` on a
/// non-`$lightmap` image). Such batches keep their per-lightmap `UV_1` and use
/// [`Lightmap::uv_rect`] instead of atlas-remapped coordinates.
fn shader_has_lightmap_tcgen_texture(shader: &ShaderDef) -> bool {
    shader
        .stages
        .iter()
        .any(|st| st.tc_gen == TcGen::Lightmap && !matches!(st.map, Some(MapSource::Lightmap)))
}

/// Lightmap binding of a world / inline batch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum BatchLightmap {
    /// No lightmap.
    None,
    /// Shared atlas page with `UV_1` remapped into page space.
    Page(usize),
    /// Single BSP lightmap addressed through [`Lightmap::uv_rect`] (`tcGen lightmap` shaders).
    Single(i32),
}

impl BatchLightmap {
    fn has_lightmap(self) -> bool {
        self != Self::None
    }

    /// `(page image, Lightmap::uv_rect)` of this binding.
    fn resolve(self, lightmaps: &MapLightmaps) -> Option<(Handle<Image>, Rect)> {
        let full = Rect::new(0.0, 0.0, 1.0, 1.0);
        match self {
            Self::None => None,
            Self::Page(page) => lightmaps.pages.get(page).map(|h| (h.clone(), full)),
            Self::Single(num) => {
                let tile = lightmaps.tile(num)?;
                lightmaps
                    .pages
                    .get(tile.page)
                    .map(|h| (h.clone(), tile.uv_rect))
            }
        }
    }

    fn label(self) -> String {
        match self {
            Self::None => "-1".to_owned(),
            Self::Page(page) => format!("p{page}"),
            Self::Single(num) => num.to_string(),
        }
    }
}

impl MeshBatchBuilder {
    /// Creates a batch for faces using `shader` with/without an attached lightmap.
    fn for_shader(shader: &ShaderDef, has_lightmap: bool, overbright: f32) -> Self {
        let autosprite = has_autosprite(&shader.deform_vertexes);
        let deformed = autosprite || has_positional_deform(&shader.deform_vertexes);
        Self {
            keep_uv1: has_lightmap || shader_reads_lightmap_uv(shader),
            color_encoding: VertexColorEncoding::for_shader(shader, has_lightmap, overbright),
            deform: deformed.then(|| DeformCapture {
                autosprite: shader
                    .deform_vertexes
                    .iter()
                    .any(|d| matches!(d, DeformVertexes::AutoSprite)),
                ..DeformCapture::default()
            }),
            ..Self::default()
        }
    }

    /// Lightmap coordinate of a face vertex in batch (atlas page) space.
    fn lightmap_uv(&self, uv1: glam::Vec2) -> [f32; 2] {
        self.uv1_tile
            .map_or(uv1, |tile| {
                let mapped = tile.remap(Vec2::new(uv1.x, uv1.y));
                glam::Vec2::new(mapped.x, mapped.y)
            })
            .to_array()
    }

    fn capture_deform_vertex(&mut self, position: glam::Vec3, normal: glam::Vec3, uv: glam::Vec2) {
        if let Some(capture) = self.deform.as_mut() {
            capture.et_positions.push(position);
            capture.et_normals.push(normal);
            capture.uvs.push(uv);
        }
    }

    fn is_empty(&self) -> bool {
        self.indices.is_empty() || self.positions.is_empty()
    }

    fn append_face(&mut self, bsp: &BspMap, face_idx: usize, face: &BspFace) {
        if face.face_type != FaceType::Foliage {
            self.solid_faces += 1;
        }
        match face.face_type {
            FaceType::Planar | FaceType::Mesh => {
                self.append_indexed_face(bsp, face);
            }
            FaceType::Foliage => {
                self.append_foliage_face(bsp, face);
            }
            FaceType::Patch => {
                self.append_patch_face(bsp, face_idx);
            }
            FaceType::Flare => {}
        }
    }

    fn append_indexed_face(&mut self, bsp: &BspMap, face: &BspFace) {
        let (Some(verts), Some(face_indices)) = (bsp.face_vertices(face), bsp.face_indices(face))
        else {
            return;
        };
        if verts.is_empty() || face_indices.len() < 3 {
            return;
        }

        let base_vertex = self.positions.len() as u32;
        for v in verts {
            let p = et_to_bevy_pos(v.position);
            let n = et_to_bevy_normal(v.normal);
            self.positions.push(p.to_array());
            self.normals.push(if n.length_squared() > 1e-6 {
                n.to_array()
            } else {
                [0.0, 1.0, 0.0]
            });
            self.uv0s.push(v.uv0.to_array());
            self.uv1s.push(self.lightmap_uv(v.uv1));
            self.tangents.push([0.0; 4]);
            // Vertex colours are encoded per shader (issue #39): neutral white for
            // `rgbGen identity` surfaces, calibrated baked light for vertex-lit surfaces, and raw
            // vertex alpha for `alphaGen vertex` terrain blends. `q3_enhanced.wgsl` consumes
            // them instead of StandardMaterial's unconditional albedo multiply.
            self.colors.push(self.color_encoding.encode(v.color));
            self.capture_deform_vertex(v.position, v.normal, v.uv0);
        }

        // Autosprite quads are rebuilt as camera-facing stamps (ET `RB_AddQuadStamp`):
        // standard square UVs and a fixed CCW triangulation for the per-frame re-projection.
        if let Some(capture) = self.deform.as_mut()
            && verts.len() == 4
            && face_indices.len() == 6
        {
            capture.quads.push(base_vertex);
            if capture.autosprite {
                let first_uv = base_vertex as usize;
                for (offset, uv) in AUTOSPRITE_QUAD_UVS.iter().enumerate() {
                    if let Some(slot) = self.uv0s.get_mut(first_uv + offset) {
                        *slot = uv.to_array();
                    }
                }
                for i in [0_u32, 3, 1, 1, 3, 2] {
                    self.indices.push(base_vertex + i);
                }
                return;
            }
        }

        // Convert triangle indices and normalize winding to CCW matching outward vertex normals.
        for tri in face_indices.as_chunks::<3>().0 {
            let (Ok(i0), Ok(i1), Ok(i2)) = (
                usize::try_from(tri[0]),
                usize::try_from(tri[1]),
                usize::try_from(tri[2]),
            ) else {
                continue;
            };
            if i0 >= verts.len() || i1 >= verts.len() || i2 >= verts.len() {
                continue;
            }

            let p0 = verts[i0].position;
            let p1 = verts[i1].position;
            let p2 = verts[i2].position;
            let avg_n = verts[i0].normal + verts[i1].normal + verts[i2].normal;
            let geom_n = (p1 - p0).cross(p2 - p0);

            // Real Q3/W:ET IBSP faces are wound CW relative to `normal`; flip to CCW for Bevy.
            if avg_n.length_squared() > 1e-8 && geom_n.dot(avg_n) < 0.0 {
                self.indices.push(base_vertex + i0 as u32);
                self.indices.push(base_vertex + i2 as u32);
                self.indices.push(base_vertex + i1 as u32);
            } else {
                self.indices.push(base_vertex + i0 as u32);
                self.indices.push(base_vertex + i1 as u32);
                self.indices.push(base_vertex + i2 as u32);
            }
        }
    }

    /// ET `ParseFoliage`: a foliage surface stores its model vertices in `patchHeight` and its
    /// instance origins / colours as `patchWidth` extra draw verts. Every instance is expanded
    /// (model translated to the origin, height scaled by `r_drawfoliage`, per-instance colour).
    fn append_foliage_face(&mut self, bsp: &BspMap, face: &BspFace) {
        let (Some(verts), Some(indices)) = (bsp.face_vertices(face), bsp.face_indices(face)) else {
            return;
        };
        let num_verts = usize::try_from(face.patch_height).unwrap_or(0);
        let num_instances = usize::try_from(face.patch_width).unwrap_or(0);
        self.append_foliage(verts, indices, num_verts, num_instances);
    }

    fn append_foliage(
        &mut self,
        verts: &[etgold_bsp::BspDrawVert],
        indices: &[i32],
        num_verts: usize,
        num_instances: usize,
    ) {
        if num_verts == 0 || verts.len() < num_verts || indices.len() < 3 {
            return;
        }
        let (model, rest) = verts.split_at(num_verts);
        let instances = &rest[..num_instances.min(rest.len())];
        let scale = self.foliage_height_scale.unwrap_or(1.0);
        let scaled = |p: glam::Vec3| glam::Vec3::new(p.x, p.y, p.z * scale);

        // Triangles of the model, wound CCW for Bevy (same rule as `append_indexed_face`).
        let mut tris: Vec<[u32; 3]> = Vec::with_capacity(indices.len() / 3);
        for tri in indices.as_chunks::<3>().0 {
            let (Ok(i0), Ok(i1), Ok(i2)) = (
                usize::try_from(tri[0]),
                usize::try_from(tri[1]),
                usize::try_from(tri[2]),
            ) else {
                continue;
            };
            if i0 >= num_verts || i1 >= num_verts || i2 >= num_verts {
                continue;
            }
            let (p0, p1, p2) = (model[i0].position, model[i1].position, model[i2].position);
            let avg_n = model[i0].normal + model[i1].normal + model[i2].normal;
            let geom_n = (p1 - p0).cross(p2 - p0);
            if avg_n.length_squared() > 1e-8 && geom_n.dot(avg_n) < 0.0 {
                tris.push([i0 as u32, i2 as u32, i1 as u32]);
            } else {
                tris.push([i0 as u32, i1 as u32, i2 as u32]);
            }
        }
        if tris.is_empty() {
            return;
        }
        // The `distanceCull` radix thinning factor rides in `UV_1.x`.
        self.keep_uv1 = true;

        for (i, instance) in instances.iter().enumerate() {
            let base_vertex = self.positions.len() as u32;
            let color = self.color_encoding.encode(instance.color);
            let radix = foliage_radix(i);
            for v in model {
                let p = scaled(v.position) + instance.position;
                let n = et_to_bevy_normal(v.normal);
                self.positions.push(et_to_bevy_pos(p).to_array());
                self.normals.push(if n.length_squared() > 1e-6 {
                    n.to_array()
                } else {
                    [0.0, 1.0, 0.0]
                });
                self.uv0s.push(v.uv0.to_array());
                self.uv1s.push([radix, 0.0]);
                self.tangents.push([0.0; 4]);
                self.colors.push(color);
                self.capture_deform_vertex(p, v.normal, v.uv0);
            }
            for tri in &tris {
                self.indices.extend(tri.iter().map(|&k| base_vertex + k));
            }
            self.foliage_instances += 1;
        }
    }

    fn append_patch_face(&mut self, bsp: &BspMap, face_idx: usize) {
        let subdiv = if self.patch_subdivisions > 0 {
            self.patch_subdivisions
        } else {
            DEFAULT_PATCH_SUBDIVISIONS
        };
        // Flat / extruded sub-patch directions collapse to one subdivision without changing
        // the rasterised surface (#213); curved directions keep `subdiv`.
        let Ok(patch) = bsp.tessellate_face_adaptive(face_idx, subdiv) else {
            return;
        };
        if patch.vertices.is_empty() || patch.indices.is_empty() {
            return;
        }

        let base_vertex = self.positions.len() as u32;
        self.explicit_tangents += patch.vertices.len();

        for v in &patch.vertices {
            let p = et_to_bevy_pos(v.position);
            let n = et_to_bevy_normal(v.normal);
            self.positions.push(p.to_array());
            self.normals.push(if n.length_squared() > 1e-6 {
                n.to_array()
            } else {
                [0.0, 1.0, 0.0]
            });
            self.uv0s.push(v.uv0.to_array());
            self.uv1s.push(self.lightmap_uv(v.uv1));
            self.colors.push(self.color_encoding.encode(v.color));
            self.capture_deform_vertex(v.position, v.normal, v.uv0);
            self.tangents.push(et_to_bevy_tangent(v.tangent));
        }

        for tri in patch.indices.as_chunks::<3>().0 {
            self.indices.push(base_vertex + tri[0]);
            self.indices.push(base_vertex + tri[1]);
            self.indices.push(base_vertex + tri[2]);
        }
    }

    /// Conservative mesh-space bounds of the batch for CPU `deformVertexes` (#212): the rest
    /// geometry padded by the largest displacement any deform can apply (wave / move / bulge
    /// amplitude, autosprite stamp radius), so the batch can be frustum culled instead of
    /// carrying `NoFrustumCulling`. `None` when the batch has no deforms.
    fn deform_aabb(&self, deforms: &[DeformVertexes]) -> Option<Aabb> {
        let capture = self.deform.as_ref()?;
        let first = self.positions.first()?;
        let (mut min, mut max) = (Vec3::from_array(*first), Vec3::from_array(*first));
        for p in &self.positions {
            let p = Vec3::from_array(*p);
            min = min.min(p);
            max = max.max(p);
        }
        let pad = deform_padding(deforms, capture);
        Some(Aabb::from_min_max(min - pad, max + pad))
    }

    fn build_mesh(self) -> Mesh {
        let vertex_count = self.positions.len();
        // Only analytic patch tangents are reused; planar / mesh / foliage faces (and mixed
        // batches) get MikkTSpace, then patch vertices get their analytic tangents back.
        let all_explicit = self.explicit_tangents == vertex_count && vertex_count > 0;
        let any_explicit = self.explicit_tangents > 0 && self.tangents.len() == vertex_count;
        // `COLOR` is only uploaded when some vertex differs from neutral white (the shader
        // treats a missing attribute as `vec4(1.0)`).
        let neutral_colors = self.colors.iter().all(|c| *c == [1.0; 4]);

        let mut mesh = Mesh::new(
            PrimitiveTopology::TriangleList,
            RenderAssetUsages::default(),
        )
        .with_inserted_attribute(Mesh::ATTRIBUTE_POSITION, self.positions)
        .with_inserted_attribute(Mesh::ATTRIBUTE_NORMAL, self.normals)
        .with_inserted_attribute(Mesh::ATTRIBUTE_UV_0, self.uv0s);
        if self.keep_uv1 {
            mesh.insert_attribute(Mesh::ATTRIBUTE_UV_1, self.uv1s);
        }
        if !neutral_colors {
            mesh.insert_attribute(Mesh::ATTRIBUTE_COLOR, self.colors);
        }
        mesh.insert_indices(compact_indices(self.indices, vertex_count));

        if self.want_tangents {
            if all_explicit {
                mesh.insert_attribute(Mesh::ATTRIBUTE_TANGENT, self.tangents);
            } else {
                // Generate MikkTSpace tangents for procedural/drop-in normal mapping; tolerate
                // degenerate triangles without panicking.
                let _ = mesh.generate_tangents();
                if any_explicit
                    && let Some(VertexAttributeValues::Float32x4(generated)) =
                        mesh.attribute_mut(Mesh::ATTRIBUTE_TANGENT)
                    && generated.len() == self.tangents.len()
                {
                    for (dst, src) in generated.iter_mut().zip(&self.tangents) {
                        if src[3] != 0.0 {
                            *dst = *src;
                        }
                    }
                }
            }
        }

        mesh
    }
}

/// Emits `Indices::U16` when every index fits (`vertex_count <= 65536`), halving the index
/// buffer of ~99% of world batches; `Indices::U32` otherwise.
fn compact_indices(indices: Vec<u32>, vertex_count: usize) -> Indices {
    if vertex_count <= usize::from(u16::MAX) + 1 {
        Indices::U16(indices.into_iter().map(|i| i as u16).collect())
    } else {
        Indices::U32(indices)
    }
}

/// Largest distance any vertex of `capture` can move under `deforms` (see
/// [`MeshBatchBuilder::deform_aabb`]); always finite.
fn deform_padding(deforms: &[DeformVertexes], capture: &DeformCapture) -> f32 {
    const MAX_PAD: f32 = 16_384.0;
    let max_normal = capture
        .et_normals
        .iter()
        .map(|n| n.length())
        .fold(1.0_f32, f32::max);
    let wave_peak = |w: &etgold_shader::WaveForm| w.base.abs() + w.amplitude.abs();
    let mut pad = 0.0_f32;
    let mut sprite = false;
    for deform in deforms {
        match deform {
            DeformVertexes::Wave { wave, .. } => pad += wave_peak(wave) * max_normal,
            DeformVertexes::Move { offset, wave } => pad += offset.length() * wave_peak(wave),
            DeformVertexes::Bulge { height, .. } => pad += height.abs() * max_normal,
            DeformVertexes::AutoSprite | DeformVertexes::AutoSprite2 => sprite = true,
            DeformVertexes::Normal { .. } | DeformVertexes::ProjectionShadow => {}
        }
    }
    if sprite {
        // Stamps are rebuilt around each quad's centroid within its corner radius.
        let radius = capture
            .quads
            .iter()
            .filter_map(|&first| {
                let i = first as usize;
                let corners = capture.et_positions.get(i..i + 4)?;
                let mid = (corners[0] + corners[1] + corners[2] + corners[3]) * 0.25;
                corners.iter().map(|c| (*c - mid).length()).reduce(f32::max)
            })
            .fold(0.0_f32, f32::max);
        pad += radius * 1.5;
    }
    // Small safety margin for float rounding; clamp absurd shader values.
    if pad.is_finite() {
        (pad + 1.0).min(MAX_PAD)
    } else {
        MAX_PAD
    }
}

/// Lightmap binding of `face`: only shaders that ET modulates by a lightmap get one attached;
/// other faces fall back to vertex lighting / fullbright / real-time lighting (see
/// `lighting_model`). Lightmapped faces share their atlas page (`UV_1` remapped by the returned
/// tile) unless a texture stage reads `tcGen lightmap` coordinates, which keep per-lightmap
/// batches addressed through [`Lightmap::uv_rect`].
fn face_lightmap_key(
    lightmaps: &MapLightmaps,
    face: &BspFace,
    shader_def: &ShaderDef,
) -> (BatchLightmap, Option<LightmapTile>) {
    let tile = lightmaps
        .tile(face.lightmap_num)
        .filter(|_| shader_uses_lightmap(shader_def));
    match tile {
        None => (BatchLightmap::None, None),
        Some(_) if shader_has_lightmap_tcgen_texture(shader_def) => {
            (BatchLightmap::Single(face.lightmap_num), None)
        }
        Some(tile) => (BatchLightmap::Page(tile.page), Some(tile)),
    }
}

/// Map each face index in `0..bsp.faces.len()` to the set of PVS clusters whose leaves reference it.
fn build_face_cluster_map(bsp: &BspMap) -> Vec<BTreeSet<i32>> {
    let mut face_clusters = vec![BTreeSet::new(); bsp.faces.len()];

    for leaf in &bsp.leaves {
        if leaf.cluster < 0 {
            continue;
        }
        let Ok(first) = usize::try_from(leaf.first_leaf_face) else {
            continue;
        };
        let Ok(count) = usize::try_from(leaf.num_leaf_faces) else {
            continue;
        };
        let Some(end) = first.checked_add(count) else {
            continue;
        };
        let Some(slice) = bsp.leaf_faces.get(first..end) else {
            continue;
        };

        for &face_num in slice {
            if let Ok(face_idx) = usize::try_from(face_num)
                && let Some(set) = face_clusters.get_mut(face_idx)
            {
                set.insert(leaf.cluster);
            }
        }
    }

    face_clusters
}

fn should_skip_face(bsp: &BspMap, face: &BspFace, shader_def: &ShaderDef) -> bool {
    if face.face_type == FaceType::Flare {
        return true;
    }
    if shader_def.is_nodraw() || shader_def.is_sky() {
        return true;
    }
    if let Ok(idx) = usize::try_from(face.shader_num)
        && let Some(bsp_shader) = bsp.shaders.get(idx)
        && (bsp_shader.surface_flags & (SURF_NODRAW | SURF_SKY)) != 0
    {
        return true;
    }
    false
}

/// Returns `true` for faces drawn by the sky (`surfaceparm sky` / `SURF_SKY`).
fn is_sky_face(bsp: &BspMap, face: &BspFace, shader_def: &ShaderDef) -> bool {
    shader_def.is_sky()
        || usize::try_from(face.shader_num)
            .ok()
            .and_then(|idx| bsp.shaders.get(idx))
            .is_some_and(|sh| (sh.surface_flags & SURF_SKY) != 0)
}

/// Inline brush classes the server never moves (only shows / hides), so their placed bounds
/// give stable PVS clusters (#214).
fn is_static_brush_class(classname: &str) -> bool {
    const STATIC_CLASSES: [&str; 5] = [
        "func_static",
        "func_explosive",
        "func_constructible",
        "func_fakebrush",
        "func_brushmodel",
    ];
    STATIC_CLASSES
        .iter()
        .any(|c| c.eq_ignore_ascii_case(classname))
}

/// Z-up world bounds of a submodel's local `mins..maxs` placed with `transform` (Bevy space),
/// padded by one unit.
fn placed_bounds_et(
    mins: glam::Vec3,
    maxs: glam::Vec3,
    transform: &Transform,
) -> (glam::Vec3, glam::Vec3) {
    let mut lo = glam::Vec3::splat(f32::INFINITY);
    let mut hi = glam::Vec3::splat(f32::NEG_INFINITY);
    for i in 0..8 {
        let corner = glam::Vec3::new(
            if i & 1 == 0 { mins.x } else { maxs.x },
            if i & 2 == 0 { mins.y } else { maxs.y },
            if i & 4 == 0 { mins.z } else { maxs.z },
        );
        let placed = bevy_to_et_pos(transform.transform_point(et_to_bevy_pos(corner)));
        lo = lo.min(placed);
        hi = hi.max(placed);
    }
    (lo - glam::Vec3::ONE, hi + glam::Vec3::ONE)
}

/// Loads every texture frame of `stage` (all `animMap` frames, or its single image).
fn load_stage_frames(
    texture_cache: &mut TextureCache,
    vfs: &Vfs,
    images: &mut Assets<Image>,
    stage: &ShaderStage,
    flags: TextureLoadFlags,
) -> Vec<Handle<Image>> {
    let clamped = matches!(stage.map, Some(MapSource::ClampMap(_)));
    stage_texture_frames(stage)
        .into_iter()
        .map(|path| {
            texture_cache
                .load_diffuse_with(vfs, images, path, clamped, flags)
                .0
        })
        .collect()
}

/// CPU `deformVertexes` state attached to deformed world batches (#65): flags, curtains and
/// foliage (`wave`/`move`/`bulge`) and camera-facing sprites (`autosprite`/`autosprite2`).
#[derive(Component, Debug, Clone)]
pub struct Q3DeformedSurface {
    /// Shader deforms in declaration order.
    pub deforms: Vec<DeformVertexes>,
    /// Undeformed Z-up vertex positions.
    pub et_positions: Vec<glam::Vec3>,
    /// Undeformed Z-up vertex normals.
    pub et_normals: Vec<glam::Vec3>,
    /// Base texture coordinates (`bulge` uses `s`).
    pub uvs: Vec<glam::Vec2>,
    /// First vertex of each 4-vertex quad eligible for `autosprite` / `autosprite2`.
    pub quads: Vec<u32>,
}

/// Camera axes in id Tech 3 Z-up space (`left` = ET `axis[1]`, `up` = `axis[2]`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EtViewAxes {
    pub forward: glam::Vec3,
    pub left: glam::Vec3,
    pub up: glam::Vec3,
}

impl EtViewAxes {
    /// Converts a Bevy camera transform into Z-up view axes.
    #[must_use]
    pub fn from_bevy(transform: &GlobalTransform) -> Self {
        Self {
            forward: bevy_to_et_normal(*transform.forward()),
            left: bevy_to_et_normal(*transform.left()),
            up: bevy_to_et_normal(*transform.up()),
        }
    }

    /// Transforms world-space Bevy camera axes into an inline brush entity's local Z-up space
    /// so `autosprite` / `autosprite2` quads face the camera on rotated brush movers.
    #[must_use]
    pub fn from_bevy_local(camera: &GlobalTransform, entity: &GlobalTransform) -> Self {
        let inv_rot = entity.rotation().inverse();
        Self {
            forward: bevy_to_et_normal(inv_rot * *camera.forward()),
            left: bevy_to_et_normal(inv_rot * *camera.left()),
            up: bevy_to_et_normal(inv_rot * *camera.up()),
        }
    }
}

impl Q3DeformedSurface {
    fn from_capture(deforms: Vec<DeformVertexes>, capture: DeformCapture) -> Self {
        Self {
            deforms,
            et_positions: capture.et_positions,
            et_normals: capture.et_normals,
            uvs: capture.uvs,
            quads: capture.quads,
        }
    }

    /// Evaluates all deforms at `time_sec` into caller-provided Z-up scratch buffers, avoiding
    /// per-frame allocations. Returns `true` when `normals` were written (autosprite deforms).
    pub fn evaluate_into(
        &self,
        time_sec: f32,
        view: Option<EtViewAxes>,
        positions: &mut Vec<glam::Vec3>,
        normals: &mut Vec<glam::Vec3>,
    ) -> bool {
        positions.clear();
        positions.extend_from_slice(&self.et_positions);
        apply_vertex_deforms(
            &self.deforms,
            positions,
            &self.et_normals,
            &self.uvs,
            time_sec,
        );

        let mut wrote_normals = false;
        if let Some(view) = view {
            for deform in &self.deforms {
                let sprite2 = match deform {
                    DeformVertexes::AutoSprite => false,
                    DeformVertexes::AutoSprite2 => true,
                    _ => continue,
                };
                if !wrote_normals {
                    normals.clear();
                    normals.extend_from_slice(&self.et_normals);
                    wrote_normals = true;
                }
                for &first in &self.quads {
                    let i = first as usize;
                    let Some(corners) = positions.get(i..i + 4) else {
                        continue;
                    };
                    let corners = [corners[0], corners[1], corners[2], corners[3]];
                    let stamped = if sprite2 {
                        autosprite2_quad(corners, view.forward)
                    } else {
                        autosprite_quad(corners, view.left, view.up)
                    };
                    positions[i..i + 4].copy_from_slice(&stamped);
                    if !sprite2 && let Some(n) = normals.get_mut(i..i + 4) {
                        n.fill(-view.forward);
                    }
                }
            }
        }
        wrote_normals
    }

    /// Evaluates all deforms at `time_sec`, returning Bevy Y-up positions and, when an
    /// autosprite deform re-oriented quads, Bevy Y-up normals.
    #[must_use]
    pub fn evaluate(
        &self,
        time_sec: f32,
        view: Option<EtViewAxes>,
    ) -> (Vec<[f32; 3]>, Option<Vec<[f32; 3]>>) {
        let mut positions = Vec::with_capacity(self.et_positions.len());
        let mut normals = Vec::new();
        let wrote_normals = self.evaluate_into(time_sec, view, &mut positions, &mut normals);

        let positions: Vec<[f32; 3]> = positions
            .iter()
            .map(|v| et_to_bevy_pos(*v).to_array())
            .collect();
        let normals = wrote_normals.then(|| {
            normals
                .iter()
                .map(|v| et_to_bevy_normal(*v).to_array())
                .collect()
        });
        (positions, normals)
    }
}

/// Reusable scratch buffers and dirty-check state for [`update_q3_deforms_system`].
#[derive(Default)]
pub struct Q3DeformScratch {
    et_positions: Vec<glam::Vec3>,
    et_normals: Vec<glam::Vec3>,
    last_autosprite_views: HashMap<Entity, Option<EtViewAxes>>,
}

/// Per-frame system re-evaluating CPU `deformVertexes` on visible deformed world and inline brush
/// submodel batches using reusable scratch buffers.
#[allow(clippy::type_complexity)]
pub fn update_q3_deforms_system(
    time: Res<Time>,
    camera_query: Query<
        &GlobalTransform,
        (
            With<Camera3d>,
            Without<SkyPortalCamera>,
            Without<crate::render::multiview::MultiviewCamera>,
        ),
    >,
    surfaces: Query<(
        Entity,
        &Q3DeformedSurface,
        &Mesh3d,
        Option<&GlobalTransform>,
        Option<&InlineBrushModel>,
        Option<&ViewVisibility>,
        Option<&InheritedVisibility>,
    )>,
    mut meshes: ResMut<Assets<Mesh>>,
    mut scratch: Local<Q3DeformScratch>,
) {
    if surfaces.is_empty() {
        scratch.last_autosprite_views.clear();
        return;
    }
    let scratch = &mut *scratch;
    let time_sec = time.elapsed_secs();
    let cam_tf = camera_query.iter().next();
    let world_view = cam_tf.map(EtViewAxes::from_bevy);

    if scratch.last_autosprite_views.len() > surfaces.iter().len().saturating_mul(2) {
        scratch
            .last_autosprite_views
            .retain(|e, _| surfaces.contains(*e));
    }

    for (entity, surface, mesh3d, entity_tf, inline, view_vis, inh_vis) in &surfaces {
        if inh_vis.is_some_and(|v| !v.get()) || view_vis.is_some_and(|v| !v.get()) {
            continue;
        }
        let view = match (cam_tf, entity_tf, inline) {
            (Some(cam), Some(ent), Some(_)) => Some(EtViewAxes::from_bevy_local(cam, ent)),
            _ => world_view,
        };
        // Autosprite-only batches depend purely on camera/entity orientation: skip rebuild &
        // GPU re-upload whenever the view axes did not change.
        if !has_positional_deform(&surface.deforms) {
            if scratch.last_autosprite_views.get(&entity) == Some(&view) {
                continue;
            }
            scratch.last_autosprite_views.insert(entity, view);
        }

        let wrote_normals = surface.evaluate_into(
            time_sec,
            view,
            &mut scratch.et_positions,
            &mut scratch.et_normals,
        );
        let Some(mut mesh) = meshes.get_mut(&mesh3d.0) else {
            continue;
        };
        let count = scratch.et_positions.len();
        if mesh.count_vertices() != count {
            continue;
        }
        if let Some(VertexAttributeValues::Float32x3(buf)) =
            mesh.attribute_mut(Mesh::ATTRIBUTE_POSITION)
            && buf.len() == count
        {
            for (dst, &src) in buf.iter_mut().zip(&scratch.et_positions) {
                *dst = et_to_bevy_pos(src).to_array();
            }
        } else {
            let positions: Vec<[f32; 3]> = scratch
                .et_positions
                .iter()
                .map(|&v| et_to_bevy_pos(v).to_array())
                .collect();
            mesh.insert_attribute(Mesh::ATTRIBUTE_POSITION, positions);
        }
        if wrote_normals {
            if let Some(VertexAttributeValues::Float32x3(buf)) =
                mesh.attribute_mut(Mesh::ATTRIBUTE_NORMAL)
                && buf.len() == scratch.et_normals.len()
            {
                for (dst, &src) in buf.iter_mut().zip(&scratch.et_normals) {
                    *dst = et_to_bevy_normal(src).to_array();
                }
            } else {
                let normals: Vec<[f32; 3]> = scratch
                    .et_normals
                    .iter()
                    .map(|&v| et_to_bevy_normal(v).to_array())
                    .collect();
                mesh.insert_attribute(Mesh::ATTRIBUTE_NORMAL, normals);
            }
        }
    }
}

/// Choose a sensible initial viewer camera [`Transform`] in Bevy Y-up space from map spawn entities.
#[must_use]
pub fn find_map_spawn_transform(bsp: &BspMap) -> Transform {
    const PREFERRED_CLASSES: [&str; 6] = [
        "info_player_intermission",
        "info_player_deathmatch",
        "team_CTF_bluespawn",
        "team_CTF_redspawn",
        "info_player_start",
        "team_WOLF_objective",
    ];

    for preferred in PREFERRED_CLASSES {
        if let Some(ent) = bsp.entities.iter().find(|e| {
            e.classname()
                .is_some_and(|c| c.eq_ignore_ascii_case(preferred))
        }) && let Some(origin_et) = ent.origin()
        {
            // Raise eye height slightly above player spawn feet (+48 Quake units).
            let eye_et = origin_et + glam::Vec3::new(0.0, 0.0, 48.0);
            let pos_bevy = et_to_bevy_pos(eye_et);

            // Intermission cameras in W:ET usually aim at a `target` -> `targetname` entity.
            if let Some(target_name) = ent.get("target")
                && let Some(target_ent) = bsp.entities.iter().find(|e| {
                    e.get("targetname")
                        .is_some_and(|tn| tn.eq_ignore_ascii_case(target_name))
                })
                && let Some(target_et) = target_ent.origin()
            {
                let look_bevy = et_to_bevy_pos(target_et);
                return Transform::from_translation(pos_bevy).looking_at(look_bevy, Vec3::Y);
            }

            let rot_bevy = ent
                .angles()
                .map(et_angles_to_bevy_quat)
                .unwrap_or(Quat::IDENTITY);
            return Transform::from_translation(pos_bevy).with_rotation(rot_bevy);
        }
    }

    // Fallback: center of worldspawn bounds slightly elevated.
    if let Some(ws) = bsp.worldspawn_model() {
        let center_et = (ws.mins + ws.maxs) * 0.5;
        return Transform::from_translation(et_to_bevy_pos(center_et));
    }

    Transform::from_xyz(0.0, 96.0, 256.0).looking_at(Vec3::ZERO, Vec3::Y)
}

/// Builds one [`Q3EnhancedMaterial`] for `def` (all stage textures with `nopicmip` /
/// `nomipmaps` honoured, `animMap` frames, procedural PBR maps) and registers its animation.
///
/// Shared by the BSP loader and runtime shader remaps (#63).
#[allow(clippy::too_many_arguments)]
pub fn build_shader_material(
    def: &ShaderDef,
    has_lightmap: bool,
    vfs: &Vfs,
    settings: &RenderSettings,
    texture_cache: &mut TextureCache,
    images: &mut Assets<Image>,
    materials: &mut Assets<Q3EnhancedMaterial>,
    animations: &mut Q3MaterialAnimations,
) -> Handle<Q3EnhancedMaterial> {
    let profile = settings.profile();
    let flags = TextureLoadFlags::for_shader(def);
    let diffuse_path = def.primary_diffuse_texture().unwrap_or(def.name.as_str());
    let clamped =
        primary_diffuse_stage(def).is_some_and(|st| matches!(st.map, Some(MapSource::ClampMap(_))));

    let (diffuse_handle, diffuse_rgba) =
        texture_cache.load_diffuse_with(vfs, images, diffuse_path, clamped, flags);
    let diffuse_dims = diffuse_rgba
        .as_deref()
        .map(RgbaImage::dimensions)
        .or_else(|| texture_cache.cached_diffuse_dims(diffuse_path, clamped, flags));

    // Multi-stage composition (#37/#65): load every animMap frame of the base stage and the
    // textures of up to Q3_MAX_STAGE_LAYERS extra stages.
    let plan = plan_stage_layers(def);
    let base_animation = plan.base.map_or_else(Q3StageAnimation::default, |stage| {
        let frames = load_stage_frames(texture_cache, vfs, images, stage, flags);
        Q3StageAnimation::new(stage, frames)
    });
    let mut layer_textures: [Option<Handle<Image>>; Q3_MAX_STAGE_LAYERS] = Default::default();
    let mut layer_animations = Vec::with_capacity(plan.layers.len());
    for (slot, stage) in layer_textures.iter_mut().zip(plan.layers.iter()) {
        let frames = load_stage_frames(texture_cache, vfs, images, stage, flags);
        *slot = frames.first().cloned();
        layer_animations.push(Q3StageAnimation::new(stage, frames));
    }
    if plan.dropped > 0 {
        tracing::debug!(
            shader = %def.name,
            dropped = plan.dropped,
            "shader has more visible stages than Q3EnhancedMaterial composites"
        );
    }

    let meta_flags = compute_exp_meta_flags(def, has_lightmap, diffuse_dims);
    let (normal_handle, roughness_handle, height_handle) =
        if profile.procedural_normals && !def.pbr_hint.is_water {
            let n = texture_cache.load_or_generate_normal(
                vfs,
                images,
                diffuse_path,
                diffuse_rgba.as_deref(),
            );
            let r = texture_cache.load_or_generate_roughness(
                vfs,
                images,
                diffuse_path,
                diffuse_rgba.as_deref(),
                def.pbr_hint.roughness,
                def.pbr_hint.metallic,
            );
            let h = if (meta_flags & super::material::Q3_META_ALLOW_POM) != 0 {
                texture_cache.load_or_generate_height(
                    vfs,
                    images,
                    diffuse_path,
                    diffuse_rgba.as_deref(),
                )
            } else {
                None
            };
            (n, r, h)
        } else {
            (None, None, None)
        };

    let mat = build_q3_enhanced_material(Q3MaterialBuildInputs {
        shader: def,
        diffuse_texture: diffuse_handle,
        normal_texture: normal_handle,
        roughness_texture: roughness_handle,
        height_texture: height_handle,
        diffuse_dims,
        has_lightmap,
        settings,
        layer_textures,
    });
    let handle = materials.add(mat);
    animations.register(
        &handle,
        Q3MaterialAnimation {
            base: base_animation,
            layers: layer_animations,
        },
    );
    handle
}

/// Bundled ECS parameters for [`handle_load_map_requests_system`].
#[derive(SystemParam)]
pub struct MapLoaderParams<'w, 's> {
    pub commands: Commands<'w, 's>,
    pub vfs_res: Option<Res<'w, MapVfsResource>>,
    pub settings: Res<'w, RenderSettings>,
    pub meshes: ResMut<'w, Assets<Mesh>>,
    pub images: ResMut<'w, Assets<Image>>,
    pub materials: ResMut<'w, Assets<Q3EnhancedMaterial>>,
    pub material_animations: ResMut<'w, Q3MaterialAnimations>,
    pub texture_cache: ResMut<'w, TextureCache>,
    pub loaded_map: ResMut<'w, LoadedMapAssets>,
    pub ambient: ResMut<'w, GlobalAmbientLight>,
    pub shadow_map: ResMut<'w, DirectionalLightShadowMap>,
    pub existing_map_entities: Query<'w, 's, Entity, With<MapEntity>>,
    pub freecam_query:
        Query<'w, 's, (&'static mut Transform, &'static mut FreeCamController), With<Camera3d>>,
    pub shader_remaps: ResMut<'w, ShaderRemapState>,
    pub render_cvars: Res<'w, RenderCvarState>,
    pub visual_lab: Option<Res<'w, VisualLabConfig>>,
    pub vl_runtime: Option<ResMut<'w, VisualLabRuntimeAssets>>,
}

/// Applies latched texture and lightmap cvars (`r_picmip`, `r_mapOverBrightBits`,
/// `r_overBrightBits`, `r_textureAnisotropy`, `r_ext_max_anisotropy`, `r_textureMode`) from `reg`
/// into [`RenderCvarState`], [`RenderSettings`], and [`TextureCache`] on `vid_restart`.
pub fn apply_latched_render_cvars(
    reg: &CvarRegistry,
    render_cvars: &mut RenderCvarState,
    settings: &mut RenderSettings,
    texture_cache: &mut TextureCache,
    images: &mut Assets<Image>,
) {
    let mut next = RenderCvarState::from_registry(reg);

    // Honour `r_textureAnisotropy` alongside ET:Legacy's `r_ext_max_anisotropy`.
    if let Some(aniso_cvar) = reg.get("r_textureAnisotropy") {
        let ext_mc = reg
            .get("r_ext_max_anisotropy")
            .map_or(0, |c| c.modification_count());
        if aniso_cvar.modification_count() > ext_mc
            || (aniso_cvar.modification_count() > 0 && ext_mc == 0)
            || aniso_cvar.value() != aniso_cvar.reset_value()
        {
            next.texture.anisotropy =
                aniso_cvar.as_i32().clamp(1, i32::from(MAX_ANISOTROPY)) as u16;
        }
    }

    // ET shifts lightmap bytes by `r_mapOverBrightBits - r_overBrightBits` (clamped 0..=4).
    let map_bits = reg
        .get_i32("r_mapOverBrightBits")
        .unwrap_or(DEFAULT_MAP_OVERBRIGHT_BITS);
    let overbright_bits = reg.get_i32("r_overBrightBits").unwrap_or(0).clamp(0, 2);
    let effective_bits = (map_bits - overbright_bits).clamp(0, 4);
    next.brightness.map_overbright_bits = effective_bits;

    let overbright = lightmap_overbright_from_bits(effective_bits);
    if (settings.lightmap_overbright - overbright).abs() > 1e-4 {
        settings.lightmap_overbright = overbright;
    }

    let next_texture = next.texture;
    if *render_cvars != next {
        *render_cvars = next;
    }

    texture_cache.set_quality(next_texture, images);
    texture_cache.clear();
}

/// System reacting to [`VidRestartEvent`] by reloading latched texture/lightmap cvars and
/// requesting a map reload / material rebuild when a map is currently loaded.
#[allow(clippy::too_many_arguments)]
pub fn handle_vid_restart_system(
    mut events: MessageReader<VidRestartEvent>,
    cvars: Option<Res<CvarStore>>,
    mut render_cvars: ResMut<RenderCvarState>,
    mut settings: ResMut<RenderSettings>,
    mut texture_cache: ResMut<TextureCache>,
    mut images: ResMut<Assets<Image>>,
    loaded_map: Res<LoadedMapAssets>,
    mut load_map: MessageWriter<LoadMapRequest>,
) {
    if events.read().count() == 0 {
        return;
    }
    if let Some(cvars) = cvars {
        apply_latched_render_cvars(
            &cvars.0,
            &mut render_cvars,
            &mut settings,
            &mut texture_cache,
            &mut images,
        );
    }
    if let Some(map_name) = loaded_map.map_name.as_deref() {
        tracing::info!(
            map = map_name,
            picmip = render_cvars.texture.picmip,
            anisotropy = render_cvars.texture.anisotropy,
            overbright = settings.lightmap_overbright,
            "vid_restart: reloading active map with latched renderer cvars"
        );
        load_map.write(LoadMapRequest::new(map_name));
    }
}

/// System listening for [`LoadMapRequest`] messages to load or switch IBSP v47 maps live.
pub fn handle_load_map_requests_system(
    mut requests: MessageReader<LoadMapRequest>,
    mut params: MapLoaderParams,
) {
    let Some(last_req) = requests.read().last().cloned() else {
        return;
    };

    let Some(vfs_res) = params.vfs_res.as_ref() else {
        tracing::warn!(
            map = %last_req.map_name,
            "cannot load map: MapVfsResource is not inserted"
        );
        return;
    };

    let bsp = match BspMap::load_from_vfs(&vfs_res.vfs, &last_req.map_name) {
        Ok(map) => Arc::new(map),
        Err(err) => {
            tracing::error!(map = %last_req.map_name, error = %err, "failed to load BSP map");
            return;
        }
    };

    // Despawn all entities belonging to the previously loaded map.
    for entity in &params.existing_map_entities {
        params.commands.entity(entity).despawn();
    }

    // Map weather (`worldspawn` "atmosphere", e.g. radar `T=RAIN,...`) and the roof-clipping
    // ceiling map used by the rain / snow particles in `vfx::weather`.
    let weather = crate::vfx::detect_map_weather(&bsp);
    params.commands.insert_resource(crate::vfx::WeatherConfig {
        kind: weather,
        ..Default::default()
    });
    let ceiling = if weather != crate::vfx::WeatherKind::None {
        tracing::info!(map = %last_req.map_name, ?weather, "map weather enabled");
        crate::vfx::SkyCeilingMap::from_bsp(&bsp, crate::vfx::DEFAULT_SKY_CELL_SIZE)
    } else {
        crate::vfx::SkyCeilingMap::empty()
    };
    params.commands.insert_resource(ceiling);

    let vfs = Arc::clone(&vfs_res.vfs);
    let shaders = Arc::clone(&vfs_res.shaders);
    load_bsp_into_world(&last_req.map_name, bsp, &vfs, &shaders, &mut params);
}

fn load_bsp_into_world(
    map_name: &str,
    mut bsp: Arc<BspMap>,
    vfs: &Vfs,
    shaders: &ShaderLibrary,
    params: &mut MapLoaderParams,
) {
    let settings_snapshot = params.settings.clone();
    let cvars = params.render_cvars.clone();
    let eff_vl = params
        .visual_lab
        .as_deref()
        .map(|cfg| cfg.effective(settings_snapshot.preset, Some(map_name)))
        .unwrap_or_default();
    let sidecar_root = eff_vl
        .pbr_sidecars
        .then(|| {
            params
                .vl_runtime
                .as_deref()
                .and_then(|rt| rt.sidecar_dir.clone())
        })
        .flatten();
    params
        .texture_cache
        .configure_visual_lab(eff_vl.multi_scale_normals, sidecar_root);
    let patch_subdiv = adaptive_patch_subdivisions(&bsp, eff_vl.patch_subdivisions);
    // Latched image quality (#64): `r_picmip` / filtering apply from this load on.
    params
        .texture_cache
        .set_quality(cvars.texture, &mut params.images);
    params.shader_remaps.reset_map_materials();
    let lightmaps = build_map_lightmaps(
        &bsp,
        vfs,
        map_name,
        &mut params.images,
        settings_snapshot.lightmap_overbright,
    );
    // The decoded pages own the lightmap texels now; drop the raw RGB8 lump (#214).
    if let Some(map) = Arc::get_mut(&mut bsp) {
        map.lightmaps = Vec::new();
    }
    // Tangents only feed normal / height maps, which exist only with procedural PBR maps.
    let want_tangents = settings_snapshot.profile().procedural_normals;

    // Resolve and cache one ShaderDef + Q3EnhancedMaterial per `(shader_index, has_lightmap)`.
    let shader_defs: Vec<ShaderDef> = bsp
        .shaders
        .iter()
        .map(|s| shaders.get_or_default(&s.name))
        .collect();

    params.material_animations.clear();
    let mut material_cache: HashMap<(usize, bool), Handle<Q3EnhancedMaterial>> = HashMap::new();
    let mut get_or_build_material = |shader_idx: usize,
                                     has_lightmap: bool,
                                     texture_cache: &mut TextureCache,
                                     images: &mut Assets<Image>,
                                     materials: &mut Assets<Q3EnhancedMaterial>,
                                     animations: &mut Q3MaterialAnimations,
                                     remaps: &mut ShaderRemapState|
     -> Handle<Q3EnhancedMaterial> {
        if let Some(handle) = material_cache.get(&(shader_idx, has_lightmap)) {
            return handle.clone();
        }
        let def = shader_defs
            .get(shader_idx)
            .cloned()
            .unwrap_or_else(|| ShaderLibrary::default_for_texture("missing"));
        let handle = build_shader_material(
            &def,
            has_lightmap,
            vfs,
            &settings_snapshot,
            texture_cache,
            images,
            materials,
            animations,
        );
        // Remaps (#63) are keyed by the BSP shader name, which is what `remapShader` names.
        let bsp_name = bsp
            .shaders
            .get(shader_idx)
            .map_or(def.name.as_str(), |s| s.name.as_str());
        remaps.register_material(&handle, bsp_name, has_lightmap);
        material_cache.insert((shader_idx, has_lightmap), handle.clone());
        handle
    };

    let lightmap_key =
        |face: &BspFace, shader_def: &ShaderDef| face_lightmap_key(&lightmaps, face, shader_def);
    let overbright = settings_snapshot.lightmap_overbright;

    // 1. Batch worldspawn (*0) faces by `(spatial_cell, shader_idx, lightmap_num)`, unioning
    // all leaves' PVS clusters per batch so draw-call / entity count drops ~8x while retaining
    // tight spatial frustum & PVS bounds.
    const WORLD_BATCH_CELL_SIZE: f32 = 2048.0;
    let face_spatial_cell = |face: &BspFace| -> [i32; 3] {
        let center = if let Some(verts) = bsp.face_vertices(face)
            && !verts.is_empty()
        {
            let sample_verts = if face.face_type == FaceType::Foliage {
                let num_verts = usize::try_from(face.patch_height).unwrap_or(0);
                if num_verts < verts.len() {
                    &verts[num_verts..]
                } else {
                    verts
                }
            } else {
                verts
            };
            let mut mins = glam::Vec3::splat(f32::INFINITY);
            let mut maxs = glam::Vec3::splat(f32::NEG_INFINITY);
            for v in sample_verts {
                mins = mins.min(v.position);
                maxs = maxs.max(v.position);
            }
            (mins + maxs) * 0.5
        } else {
            face.lightmap_origin
        };
        [
            (center.x / WORLD_BATCH_CELL_SIZE).floor() as i32,
            (center.y / WORLD_BATCH_CELL_SIZE).floor() as i32,
            (center.z / WORLD_BATCH_CELL_SIZE).floor() as i32,
        ]
    };
    let should_skip_world_shadow_caster = |shader: &ShaderDef, has_lightmap: bool| -> bool {
        matches!(
            map_alpha_mode(shader),
            AlphaMode::Add | AlphaMode::Multiply | AlphaMode::Blend
        ) || shader.polygon_offset
            || shader.is_sky()
            || matches!(
                lighting_model(shader, has_lightmap),
                Q3LightingModel::Fullbright
            )
            || shader.pbr_hint.is_water
            || shader.pbr_hint.is_glass
    };

    let face_clusters = build_face_cluster_map(&bsp);
    // Key: `(cell, shader, lightmap binding, unclustered)`. Faces referenced by no clustered
    // leaf get their own always-visible batch instead of poisoning a clustered batch with `-1`
    // (which `BspVisData` treats as visible from everywhere, #214).
    let mut world_batches: HashMap<([i32; 3], usize, BatchLightmap, bool), MeshBatchBuilder> =
        HashMap::new();
    let mut sky_clusters: BTreeSet<i32> = BTreeSet::new();

    if let Some(ws_model) = bsp.worldspawn_model() {
        for face_idx in ws_model.face_range {
            let face = &bsp.faces[face_idx];
            let Ok(shader_idx) = usize::try_from(face.shader_num) else {
                continue;
            };
            let Some(shader_def) = shader_defs.get(shader_idx) else {
                continue;
            };
            if is_sky_face(&bsp, face, shader_def) {
                sky_clusters.extend(face_clusters[face_idx].iter().copied());
            }
            if should_skip_face(&bsp, face, shader_def) {
                continue;
            }
            // `r_drawfoliage 0` disables foliage (#66).
            if face.face_type == FaceType::Foliage && cvars.draw_foliage <= 0.0 {
                continue;
            }

            let clusters_for_face = &face_clusters[face_idx];
            let cell = face_spatial_cell(face);
            let (lm_key, lm_tile) = lightmap_key(face, shader_def);
            let unclustered = clusters_for_face.is_empty();

            let batch = world_batches
                .entry((cell, shader_idx, lm_key, unclustered))
                .or_insert_with(|| {
                    let mut builder =
                        MeshBatchBuilder::for_shader(shader_def, lm_key.has_lightmap(), overbright);
                    builder.foliage_height_scale = Some(cvars.draw_foliage);
                    builder.patch_subdivisions = patch_subdiv;
                    builder.want_tangents = want_tangents;
                    builder
                });
            batch.clusters.extend(clusters_for_face.iter().copied());
            batch.uv1_tile = lm_tile;
            batch.append_face(&bsp, face_idx, face);
        }
    }

    let mut world_batch_count = 0usize;
    let mut foliage_instances = 0usize;
    for ((cell, shader_idx, lm_key, _), mut builder) in world_batches {
        foliage_instances += builder.foliage_instances;
        if builder.is_empty() {
            continue;
        }
        // Empty = unclustered batch: potentially visible from every cluster.
        let pvs = PvsCluster::from_clusters(builder.clusters.iter().copied().collect());
        let lm_binding = lm_key.resolve(&lightmaps);
        let has_lightmap = lm_binding.is_some();
        let material = get_or_build_material(
            shader_idx,
            has_lightmap,
            &mut params.texture_cache,
            &mut params.images,
            &mut params.materials,
            &mut params.material_animations,
            &mut params.shader_remaps,
        );
        let deform_def = shader_defs
            .get(shader_idx)
            .filter(|_| builder.deform.is_some());
        let deform_aabb = deform_def.and_then(|def| builder.deform_aabb(&def.deform_vertexes));
        let deform = builder.deform.take();
        // #195 Capture rest positions ONLY for explicitly non-solid / alpha-masked / distanceCull
        // foliage and banner batches (never solid brushwork, never competing with Q3DeformedSurface).
        let sway_capture = if deform.is_none()
            && shader_defs.get(shader_idx).is_some_and(|def| {
                (compute_exp_meta_flags(def, has_lightmap, None) & Q3_META_ALLOW_FOLIAGE_SWAY) != 0
            }) {
            Some(VisualLabFoliageSway::from_geometry(
                &builder.positions,
                &builder.uv0s,
            ))
        } else {
            None
        };
        let deform = deform.zip(deform_def).map(|(capture, def)| {
            Q3DeformedSurface::from_capture(def.deform_vertexes.clone(), capture)
        });
        // Foliage-only batches (grass / bushes) skip the alpha-tested CSM passes (#213).
        let foliage_only = builder.solid_faces == 0;
        let mesh = params.meshes.add(builder.build_mesh());

        let mut ec = params.commands.spawn((
            Name::new(format!(
                "WorldBatch_{}_{}_{}_s{shader_idx}_lm{}",
                cell[0],
                cell[1],
                cell[2],
                lm_key.label()
            )),
            MapEntity,
            pvs,
            Mesh3d(mesh),
            MeshMaterial3d(material),
            Transform::IDENTITY,
            Visibility::Inherited,
            all_scene_layers(),
        ));
        if let Some(sway) = sway_capture {
            ec.insert(sway);
        }
        if foliage_only
            || shader_defs
                .get(shader_idx)
                .is_some_and(|def| should_skip_world_shadow_caster(def, has_lightmap))
        {
            ec.insert(NotShadowCaster);
        }
        if let Some((lm_image, uv_rect)) = lm_binding {
            ec.insert(Lightmap {
                image: lm_image,
                uv_rect,
                ..default()
            });
        }
        if let Some(surface) = deform {
            // Conservative padded bounds instead of `NoFrustumCulling` (#212): off-screen
            // deformed batches are culled from the main and shadow passes and skipped by
            // `update_q3_deforms_system`.
            ec.insert(surface);
            if let Some(aabb) = deform_aabb {
                ec.insert((aabb, NoAutoAabb));
            }
        }
        world_batch_count += 1;
    }

    // 2. Build inline brush submodels (*1, *2, ...) as separate mesh parts stored in LoadedMapAssets.
    let mut inline_models: HashMap<usize, Vec<SubmodelMeshPart>> = HashMap::new();
    for sub in bsp.inline_models() {
        let mut sub_batches: HashMap<(usize, BatchLightmap), MeshBatchBuilder> = HashMap::new();
        for face_idx in sub.face_range {
            let face = &bsp.faces[face_idx];
            let Ok(shader_idx) = usize::try_from(face.shader_num) else {
                continue;
            };
            let Some(shader_def) = shader_defs.get(shader_idx) else {
                continue;
            };
            if should_skip_face(&bsp, face, shader_def) {
                continue;
            }
            let (lm_key, lm_tile) = lightmap_key(face, shader_def);
            let batch = sub_batches.entry((shader_idx, lm_key)).or_insert_with(|| {
                let mut b =
                    MeshBatchBuilder::for_shader(shader_def, lm_key.has_lightmap(), overbright);
                b.patch_subdivisions = patch_subdiv;
                b.want_tangents = want_tangents;
                b
            });
            batch.uv1_tile = lm_tile;
            batch.append_face(&bsp, face_idx, face);
        }

        let mut parts = Vec::new();
        for ((shader_idx, lm_key), mut builder) in sub_batches {
            if builder.is_empty() {
                continue;
            }
            let lm_binding = lm_key.resolve(&lightmaps);
            let has_lightmap = lm_binding.is_some();
            let material = get_or_build_material(
                shader_idx,
                has_lightmap,
                &mut params.texture_cache,
                &mut params.images,
                &mut params.materials,
                &mut params.material_animations,
                &mut params.shader_remaps,
            );
            let def = shader_defs.get(shader_idx);
            let deform_aabb = def.and_then(|def| builder.deform_aabb(&def.deform_vertexes));
            let deform = builder.deform.take().and_then(|capture| {
                def.map(|def| Q3DeformedSurface::from_capture(def.deform_vertexes.clone(), capture))
            });
            let casts_shadows = builder.solid_faces > 0
                && !def.is_some_and(|def| should_skip_world_shadow_caster(def, has_lightmap));
            let mesh = params.meshes.add(builder.build_mesh());
            let (lightmap, lightmap_uv_rect) = match lm_binding {
                Some((image, rect)) => (Some(image), rect),
                None => (None, Rect::new(0.0, 0.0, 1.0, 1.0)),
            };
            parts.push(SubmodelMeshPart {
                mesh,
                material,
                lightmap,
                lightmap_uv_rect,
                deform,
                deform_aabb,
                casts_shadows,
            });
        }
        if !parts.is_empty() {
            inline_models.insert(sub.index, parts);
        }
    }

    // Spawn initial placement for visible inline brush entities (doors, bridges, props).
    for ent in &bsp.entities {
        let Some(model_idx) = ent.inline_model_index() else {
            continue;
        };
        if model_idx == 0 {
            continue;
        }
        if ent
            .classname()
            .is_some_and(|c| c.starts_with("trigger_") || c == "func_invisible_user")
        {
            continue;
        }
        let Some(parts) = inline_models.get(&model_idx) else {
            continue;
        };
        let origin_bevy = ent.origin().map(et_to_bevy_pos).unwrap_or(Vec3::ZERO);
        let rot_bevy = ent
            .angles()
            .map(et_angles_to_bevy_quat)
            .unwrap_or(Quat::IDENTITY);
        let transform = Transform::from_translation(origin_bevy).with_rotation(rot_bevy);
        // Static brush models (never moved by the server) get PVS clusters from their placed
        // bounds (#214); movers keep being drawn from everywhere.
        let static_pvs = ent
            .classname()
            .filter(|c| is_static_brush_class(c))
            .and_then(|_| bsp.submodel_info(model_idx))
            .map(|info| {
                let (mins, maxs) = placed_bounds_et(info.mins, info.maxs, &transform);
                PvsCluster::from_clusters(bsp.box_clusters(mins, maxs))
            });

        for (part_idx, part) in parts.iter().enumerate() {
            let mesh_handle = if part.deform.is_some() {
                params
                    .meshes
                    .get(&part.mesh)
                    .cloned()
                    .map_or_else(|| part.mesh.clone(), |cloned| params.meshes.add(cloned))
            } else {
                part.mesh.clone()
            };
            let mut ec = params.commands.spawn((
                Name::new(format!("InlineModel_{model_idx}_p{part_idx}")),
                MapEntity,
                InlineBrushModel {
                    model_index: model_idx,
                },
                Mesh3d(mesh_handle),
                MeshMaterial3d(part.material.clone()),
                transform,
                Visibility::Inherited,
                all_scene_layers(),
            ));
            if let Some(pvs) = &static_pvs {
                // `Visibility` stays owned by the live entity sync (destroyed / hidden brushes).
                ec.insert((pvs.clone(), PvsCullByLayers));
            }
            if !part.casts_shadows {
                ec.insert(NotShadowCaster);
            }
            if let Some(lm_image) = &part.lightmap {
                ec.insert(Lightmap {
                    image: lm_image.clone(),
                    uv_rect: part.lightmap_uv_rect,
                    ..default()
                });
            }
            if let Some(deform) = &part.deform {
                ec.insert(deform.clone());
                if let Some(aabb) = part.deform_aabb {
                    ec.insert((aabb, NoAutoAabb));
                }
            }
        }
    }

    // 3. Spawn hybrid lighting (sun CSM + budgeted atmospheric point lights).
    let light_entities = spawn_map_lighting(
        &mut params.commands,
        &bsp,
        shaders,
        &params.settings,
        &mut params.ambient,
        &mut params.shadow_map,
    );

    // 4. Compute spawn transform and relocate any active FreeCam viewer.
    let spawn_transform = find_map_spawn_transform(&bsp);
    for (mut cam_transform, mut freecam) in &mut params.freecam_query {
        *cam_transform = spawn_transform;
        freecam.sync_angles_from_transform(&spawn_transform);
    }

    tracing::info!(
        map = map_name,
        world_batches = world_batch_count,
        foliage_instances,
        inline_models = inline_models.len(),
        lightmaps = lightmaps.len(),
        lightmap_pages = lightmaps.pages.len(),
        lights = light_entities.len(),
        "loaded IBSP v47 scene"
    );

    if let Some(rt) = params.vl_runtime.as_deref_mut() {
        rt.sidecar_hits = params.texture_cache.sidecar_hits();
    }

    params.loaded_map.map_name = Some(map_name.to_owned());
    params.loaded_map.bsp = Some(bsp);
    params.loaded_map.lightmaps = lightmaps;
    params.loaded_map.inline_models = inline_models;
    params.loaded_map.spawn_transform = spawn_transform;
    params.loaded_map.foliage_instances = foliage_instances;
    params.loaded_map.sky_clusters = sky_clusters.into_iter().collect();
}

/// Resolves the active camera PVS cluster, freezing it at the cluster captured when `r_lockpvs`
/// was enabled (`locked_cluster`).
#[must_use]
pub fn resolve_pvs_cluster(
    bsp: &BspMap,
    cam_et: glam::Vec3,
    lock_pvs: bool,
    locked_cluster: &mut Option<i32>,
) -> i32 {
    if lock_pvs {
        *locked_cluster.get_or_insert_with(|| bsp.point_cluster(cam_et))
    } else {
        *locked_cluster = None;
        bsp.point_cluster(cam_et)
    }
}

/// Per-view PVS state reused across [`pvs_visibility_system`] runs (no per-frame allocation).
#[derive(Debug, Default)]
pub struct PvsScratch {
    /// `(main cluster, portal cluster or i32::MIN)` of the last evaluation.
    last_key: Option<(i32, i32)>,
    /// Sorted unique multiview PIP clusters of the last evaluation.
    last_multiview: Vec<i32>,
    /// Multiview clusters gathered this frame.
    multiview: Vec<i32>,
    /// Whether PVS culling was applied last frame.
    enabled: bool,
    /// `r_lockpvs` frozen cluster.
    locked_cluster: Option<i32>,
    /// Cached `(portal origin, portal cluster)`.
    portal_cache: Option<(Vec3, i32)>,
}

/// PVS clusters of every scene view (#207): each view only renders what its own PVS reaches.
struct PvsViews<'a> {
    bsp: &'a BspMap,
    main: i32,
    portal: Option<i32>,
    multiview: &'a [i32],
}

impl PvsViews<'_> {
    /// `(main, sky portal, multiview)` potential visibility of `cluster`.
    fn visible(&self, cluster: &PvsCluster) -> (bool, bool, bool) {
        (
            cluster.is_visible_from(self.bsp, self.main),
            self.portal
                .is_some_and(|c| cluster.is_visible_from(self.bsp, c)),
            self.multiview
                .iter()
                .any(|&c| cluster.is_visible_from(self.bsp, c)),
        )
    }
}

/// Query data of entities culled by [`pvs_visibility_system`].
type PvsTargetData = (
    &'static PvsCluster,
    &'static mut Visibility,
    Option<&'static mut RenderLayers>,
    Has<PvsCullByLayers>,
);

/// Applies the per-view PVS result to one entity: per-view [`RenderLayers`] (when present) and,
/// unless [`PvsCullByLayers`], `Visibility::Hidden` when no view's PVS reaches it.
fn apply_pvs_views(
    views: &PvsViews<'_>,
    (cluster, mut vis, layers, layers_only): (
        &PvsCluster,
        Mut<Visibility>,
        Option<Mut<RenderLayers>>,
        bool,
    ),
) {
    let (main, portal, multiview) = views.visible(cluster);
    if let Some(mut layers) = layers {
        layers.set_if_neq(scene_layers(main, portal, multiview));
    }
    if !layers_only {
        vis.set_if_neq(if main || portal || multiview {
            Visibility::Inherited
        } else {
            Visibility::Hidden
        });
    }
}

/// Per-frame PVS culling of [`PvsCluster`] entities from the active 3D camera's current (or
/// `r_lockpvs`-frozen) BSP cluster.
///
/// Secondary views no longer union their PVS into the shared [`Visibility`] (#207): every
/// entity's [`RenderLayers`] carry layer `0` only when the main view's PVS reaches it,
/// [`SKY_PORTAL_SCENE_LAYER`] for the sky portal camera's PVS and [`MULTIVIEW_SCENE_LAYER`] for
/// the PIP cameras' PVS; `Visibility::Hidden` is used only when no view reaches it. Also flags
/// [`SkyRenderState::sky_pvs_culled`] when no sky surface is potentially visible from the main
/// view, so the sky portal camera can idle.
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
pub fn pvs_visibility_system(
    loaded_map: Res<LoadedMapAssets>,
    settings: Res<RenderSettings>,
    devtools: Option<Res<crate::ui::DevToolsState>>,
    camera_query: Query<
        &GlobalTransform,
        (
            With<Camera3d>,
            Without<SkyPortalCamera>,
            Without<crate::render::multiview::MultiviewCamera>,
        ),
    >,
    portal: Option<Res<SkyPortalState>>,
    portal_cameras: Query<&Camera, With<SkyPortalCamera>>,
    multiview_cameras: Query<&GlobalTransform, With<crate::render::multiview::MultiviewCamera>>,
    mut batch_query: Query<PvsTargetData, Without<super::flares::FlareBillboard>>,
    changed_pvs: Query<
        Entity,
        (
            Or<(Changed<PvsCluster>, Added<RenderLayers>)>,
            Without<super::flares::FlareBillboard>,
        ),
    >,
    sky_state: Option<ResMut<SkyRenderState>>,
    mut scratch: Local<PvsScratch>,
) {
    let scratch = &mut *scratch;
    let Some(bsp) = loaded_map.bsp.as_deref() else {
        scratch.last_key = None;
        scratch.locked_cluster = None;
        return;
    };
    if loaded_map.is_changed() {
        scratch.locked_cluster = None;
        scratch.portal_cache = None;
    }

    if !settings.pvs_culling_enabled {
        if scratch.enabled {
            for (_, mut vis, layers, layers_only) in &mut batch_query {
                if let Some(mut layers) = layers {
                    layers.set_if_neq(all_scene_layers());
                }
                if !layers_only {
                    vis.set_if_neq(Visibility::Inherited);
                }
            }
            scratch.enabled = false;
            scratch.last_key = None;
        }
        if let Some(mut sky) = sky_state
            && sky.sky_pvs_culled
        {
            sky.sky_pvs_culled = false;
        }
        return;
    }

    let Some(cam_transform) = camera_query.iter().next() else {
        return;
    };

    let lock_pvs = devtools.as_ref().is_some_and(|d| d.lock_pvs);
    let cam_et = bevy_to_et_pos(cam_transform.translation());
    let current_cluster = resolve_pvs_cluster(bsp, cam_et, lock_pvs, &mut scratch.locked_cluster);

    // The main view only needs the sky portal while a sky surface is in its PVS (#207).
    if let Some(mut sky) = sky_state {
        let sky_in_pvs = current_cluster < 0
            || loaded_map.sky_clusters.is_empty()
            || loaded_map
                .sky_clusters
                .iter()
                .any(|&c| bsp.is_cluster_visible(current_cluster, c));
        if sky.sky_pvs_culled == sky_in_pvs {
            sky.sky_pvs_culled = !sky_in_pvs;
        }
    }

    // While the sky-portal camera renders, its own PVS feeds the portal scene layer (#66).
    let portal_active = portal_cameras.iter().any(|camera| camera.is_active);
    let portal_cluster = portal
        .as_ref()
        .and_then(|p| p.effective())
        .filter(|_| portal_active)
        .map(|p| match scratch.portal_cache {
            Some((origin, cluster)) if origin == p.origin => cluster,
            _ => {
                let cluster = bsp.point_cluster(p.origin);
                scratch.portal_cache = Some((p.origin, cluster));
                cluster
            }
        });
    // Multiview PIP cameras (#106) see their own PVS through the multiview scene layer.
    scratch.multiview.clear();
    scratch.multiview.extend(
        multiview_cameras
            .iter()
            .map(|tf| bsp.point_cluster(bevy_to_et_pos(tf.translation()))),
    );
    scratch.multiview.sort_unstable();
    scratch.multiview.dedup();
    let key = (current_cluster, portal_cluster.unwrap_or(i32::MIN));

    let views_changed = !scratch.enabled
        || scratch.last_key != Some(key)
        || scratch.multiview != scratch.last_multiview
        || loaded_map.is_changed();
    if views_changed {
        scratch.enabled = true;
        scratch.last_key = Some(key);
        std::mem::swap(&mut scratch.multiview, &mut scratch.last_multiview);
    }
    let views = PvsViews {
        bsp,
        main: current_cluster,
        portal: portal_cluster,
        multiview: &scratch.last_multiview,
    };

    if views_changed {
        for item in &mut batch_query {
            apply_pvs_views(&views, item);
        }
    } else {
        // Same views: only re-check entities whose clusters changed (new batches, pooled
        // decals re-placed in place) or that just received scene layers.
        for entity in &changed_pvs {
            if let Ok(item) = batch_query.get_mut(entity) {
                apply_pvs_views(&views, item);
            }
        }
    }
}

/// Möller–Trumbore ray-triangle intersection returning distance `t > 0.001` if hit.
fn ray_triangle_intersect(
    origin: glam::Vec3,
    dir: glam::Vec3,
    v0: glam::Vec3,
    v1: glam::Vec3,
    v2: glam::Vec3,
) -> Option<f32> {
    const EPS: f32 = 1e-6;
    let e1 = v1 - v0;
    let e2 = v2 - v0;
    let h = dir.cross(e2);
    let a = e1.dot(h);
    if a.abs() < EPS {
        return None;
    }
    let f = 1.0 / a;
    let s = origin - v0;
    let u = f * s.dot(h);
    if !(0.0..=1.0).contains(&u) {
        return None;
    }
    let q = s.cross(e1);
    let v = f * dir.dot(q);
    if v < 0.0 || u + v > 1.0 {
        return None;
    }
    let t = f * e2.dot(q);
    (t > 0.001).then_some(t)
}

/// Center-ray BSP face shader lookup for the Dev Tools Shader Overlay (`devtools.show_shader_names`).
///
/// Combines [`ClipMap::box_trace`] (when loaded) with exact ray-face intersection against the
/// worldspawn BSP faces so the readout reports the exact Q3 shader name, face type, lightmap
/// index, surface/content flags, distance, and camera PVS cluster.
#[must_use]
pub fn raycast_bsp_shader(
    bsp: &BspMap,
    clipmap: Option<&ClipMap>,
    origin_et: glam::Vec3,
    forward_et: glam::Vec3,
    max_dist: f32,
) -> CrosshairShaderInfo {
    let dir = forward_et.normalize_or_zero();
    let cluster = bsp.point_cluster(origin_et);
    if dir.length_squared() < 1e-6 || max_dist <= 0.0 {
        return CrosshairShaderInfo {
            cluster,
            ..Default::default()
        };
    }

    let clip_hit = clipmap.map(|cm| {
        let end_et = origin_et + dir * max_dist;
        cm.box_trace(
            origin_et,
            end_et,
            glam::Vec3::ZERO,
            glam::Vec3::ZERO,
            0,
            MASK_ALL,
        )
    });

    let mut best_t = clip_hit
        .filter(|tr| tr.fraction < 1.0)
        .map_or(max_dist, |tr| (tr.fraction * max_dist + 4.0).min(max_dist));
    let mut best_face: Option<(usize, &BspFace)> = None;

    let face_range = bsp
        .worldspawn_model()
        .map(|m| m.face_range)
        .unwrap_or(0..bsp.faces.len());

    for face_idx in face_range {
        let Some(face) = bsp.faces.get(face_idx) else {
            continue;
        };
        if matches!(face.face_type, FaceType::Flare | FaceType::Foliage) {
            continue;
        }
        let Ok(shader_idx) = usize::try_from(face.shader_num) else {
            continue;
        };
        if let Some(sh) = bsp.shaders.get(shader_idx)
            && (sh.surface_flags & SURF_NODRAW) != 0
        {
            continue;
        }

        match face.face_type {
            FaceType::Planar | FaceType::Mesh => {
                let (Some(verts), Some(indices)) =
                    (bsp.face_vertices(face), bsp.face_indices(face))
                else {
                    continue;
                };
                if verts.is_empty() || indices.len() < 3 {
                    continue;
                }
                // Fast O(1) ray-plane distance pre-reject for planar faces.
                if face.face_type == FaceType::Planar {
                    let n = if face.lightmap_vecs[2].length_squared() > 1e-6 {
                        face.lightmap_vecs[2]
                    } else {
                        verts[0].normal
                    };
                    let denom = n.dot(dir);
                    if denom.abs() > 1e-6 {
                        let t_plane = (verts[0].position - origin_et).dot(n) / denom;
                        if t_plane <= 0.001 || t_plane >= best_t {
                            continue;
                        }
                    }
                }
                for tri in indices.as_chunks::<3>().0 {
                    let (Ok(i0), Ok(i1), Ok(i2)) = (
                        usize::try_from(tri[0]),
                        usize::try_from(tri[1]),
                        usize::try_from(tri[2]),
                    ) else {
                        continue;
                    };
                    let (Some(v0), Some(v1), Some(v2)) =
                        (verts.get(i0), verts.get(i1), verts.get(i2))
                    else {
                        continue;
                    };
                    if let Some(t) = ray_triangle_intersect(
                        origin_et,
                        dir,
                        v0.position,
                        v1.position,
                        v2.position,
                    ) && t < best_t
                    {
                        best_t = t;
                        best_face = Some((face_idx, face));
                    }
                }
            }
            FaceType::Patch => {
                let Some(verts) = bsp.face_vertices(face) else {
                    continue;
                };
                if verts.is_empty() {
                    continue;
                }
                // Quick bounding-sphere reject before tessellating the patch at coarse LOD.
                let mut mins = glam::Vec3::splat(f32::INFINITY);
                let mut maxs = glam::Vec3::splat(f32::NEG_INFINITY);
                for v in verts {
                    mins = mins.min(v.position);
                    maxs = maxs.max(v.position);
                }
                let center = (mins + maxs) * 0.5;
                let radius = (maxs - center).length();
                let to_center = center - origin_et;
                let proj = to_center.dot(dir);
                if proj + radius < 0.0 || proj - radius > best_t {
                    continue;
                }
                let perp_sq = to_center.length_squared() - proj * proj;
                if perp_sq > radius * radius {
                    continue;
                }
                if let Ok(patch) = bsp.tessellate_face(face_idx, 2) {
                    for tri in patch.indices.as_chunks::<3>().0 {
                        let (Some(v0), Some(v1), Some(v2)) = (
                            patch.vertices.get(tri[0] as usize),
                            patch.vertices.get(tri[1] as usize),
                            patch.vertices.get(tri[2] as usize),
                        ) else {
                            continue;
                        };
                        if let Some(t) = ray_triangle_intersect(
                            origin_et,
                            dir,
                            v0.position,
                            v1.position,
                            v2.position,
                        ) && t < best_t
                        {
                            best_t = t;
                            best_face = Some((face_idx, face));
                        }
                    }
                }
            }
            FaceType::Flare | FaceType::Foliage => {}
        }
    }

    if let Some((_, face)) = best_face {
        let bsp_shader = usize::try_from(face.shader_num)
            .ok()
            .and_then(|idx| bsp.shaders.get(idx));
        let face_type = Some(match face.face_type {
            FaceType::Planar => "Planar",
            FaceType::Patch => "Patch",
            FaceType::Mesh => "Mesh",
            FaceType::Foliage => "Foliage",
            FaceType::Flare => "Flare",
        });
        let (surface_flags, contents) = match (clip_hit.filter(|tr| tr.fraction < 1.0), bsp_shader)
        {
            (Some(tr), _) if (tr.fraction * max_dist - best_t).abs() < 8.0 => {
                (tr.surface_flags, tr.contents)
            }
            (_, Some(sh)) => (sh.surface_flags as u32, sh.content_flags as u32),
            _ => (0, 0),
        };
        return CrosshairShaderInfo {
            shader_name: bsp_shader.map(|s| s.name.clone()),
            distance: best_t,
            surface_flags,
            contents,
            face_type,
            lightmap_num: (face.lightmap_num >= 0).then_some(face.lightmap_num),
            cluster,
        };
    }

    if let Some(tr) = clip_hit.filter(|tr| tr.fraction < 1.0) {
        return CrosshairShaderInfo {
            shader_name: Some("(clip brush)".to_owned()),
            distance: tr.fraction * max_dist,
            surface_flags: tr.surface_flags,
            contents: tr.contents,
            face_type: Some("Brush"),
            lightmap_num: None,
            cluster,
        };
    }

    CrosshairShaderInfo {
        cluster,
        ..Default::default()
    }
}

/// Updates [`CrosshairShaderInfo`] along the main camera's center ray while Dev Tools'
/// Shader Overlay (`devtools.show_shader_names`) is active (#124).
pub fn update_crosshair_shader_system(
    devtools: Option<Res<crate::ui::DevToolsState>>,
    loaded_map: Res<LoadedMapAssets>,
    collision: Option<Res<super::fog::MapCollision>>,
    camera_query: Query<
        &GlobalTransform,
        (
            With<Camera3d>,
            Without<SkyPortalCamera>,
            Without<crate::render::multiview::MultiviewCamera>,
        ),
    >,
    mut info: ResMut<CrosshairShaderInfo>,
) {
    let enabled = devtools.as_ref().is_some_and(|d| d.show_shader_names);
    if !enabled {
        if info.shader_name.is_some() {
            *info = CrosshairShaderInfo::default();
        }
        return;
    }
    let Some(bsp) = loaded_map.bsp.as_deref() else {
        *info = CrosshairShaderInfo::default();
        return;
    };
    let Some(cam_tf) = camera_query.iter().next() else {
        return;
    };
    let origin_et = bevy_to_et_pos(cam_tf.translation());
    let forward_et = bevy_to_et_normal(*cam_tf.forward());
    let clipmap = collision.as_ref().and_then(|c| c.clip.as_deref());
    *info = raycast_bsp_shader(bsp, clipmap, origin_et, forward_et, 8192.0);
}

#[cfg(test)]
mod tests {
    use super::*;
    use etgold_bsp::{
        BSP_MAGIC, BSP_VERSION, LIGHTMAP_BYTES, LIGHTMAP_HEIGHT, LIGHTMAP_WIDTH, LUMP_COUNT,
        LumpKind,
    };

    #[test]
    fn deformed_surface_autosprite_faces_camera_and_wave_moves_vertices() {
        let quad = [
            glam::Vec3::new(0.0, -16.0, 16.0),
            glam::Vec3::new(0.0, 16.0, 16.0),
            glam::Vec3::new(0.0, 16.0, -16.0),
            glam::Vec3::new(0.0, -16.0, -16.0),
        ];
        let surface = Q3DeformedSurface {
            deforms: vec![DeformVertexes::AutoSprite],
            et_positions: quad.to_vec(),
            et_normals: vec![glam::Vec3::X; 4],
            uvs: AUTOSPRITE_QUAD_UVS.to_vec(),
            quads: vec![0],
        };

        // Camera at the origin looking down ET +Y (Bevy -Z), so the sprite must turn to face it.
        let cam = GlobalTransform::from(Transform::IDENTITY);
        let view = EtViewAxes::from_bevy(&cam);
        assert!((view.forward - glam::Vec3::Y).length() < 1e-5);
        let (positions, normals) = surface.evaluate(0.0, Some(view));
        let p: Vec<Vec3> = positions.iter().map(|a| Vec3::from_array(*a)).collect();
        let n = (p[1] - p[0]).cross(p[3] - p[0]).normalize();
        // Bevy camera forward is -Z: the stamp must be perpendicular to it.
        assert!(n.cross(Vec3::NEG_Z).length() < 1e-4, "sprite normal {n:?}");
        let normals = normals.expect("autosprite rewrites normals");
        for normal in normals {
            assert!((Vec3::from_array(normal) - Vec3::Z).length() < 1e-5);
        }
        // Without a camera the geometry is left untouched.
        let (still, none) = surface.evaluate(0.0, None);
        assert!(none.is_none());
        assert_eq!(still[0], et_to_bevy_pos(quad[0]).to_array());

        let waving = Q3DeformedSurface {
            deforms: vec![DeformVertexes::Move {
                offset: glam::Vec3::new(0.0, 0.0, 8.0),
                wave: etgold_shader::WaveForm {
                    func: etgold_shader::WaveFunc::Square,
                    base: 0.0,
                    amplitude: 1.0,
                    phase: 0.0,
                    freq: 1.0,
                },
            }],
            et_positions: vec![glam::Vec3::ZERO],
            et_normals: vec![glam::Vec3::Z],
            uvs: vec![glam::Vec2::ZERO],
            quads: Vec::new(),
        };
        let (moved, _) = waving.evaluate(0.25, None);
        assert_eq!(moved[0], [0.0, 8.0, 0.0]);
    }

    #[test]
    fn missing_texture_checkerboard_has_expected_size_and_high_contrast() {
        let img = create_missing_texture_image();
        assert_eq!(img.texture_descriptor.size.width, 64);
        assert_eq!(img.texture_descriptor.size.height, 64);
        assert_eq!(img.texture_descriptor.format, TextureFormat::Rgba8UnormSrgb);

        let data = img.data.as_ref().expect("checkerboard pixel buffer");
        assert_eq!(data.len(), 64 * 64 * 4);
        // Top-left cell (0,0) = magenta, adjacent cell (8,0) = charcoal.
        assert_eq!(&data[0..4], &[255, 0, 220, 255]);
        let adj = 8 * 4;
        assert_eq!(&data[adj..adj + 4], &[30, 30, 36, 255]);
    }

    #[test]
    fn batch_builder_converts_planar_and_patch_faces_with_all_attributes() {
        // Construct minimal valid IBSP v47 with 1 planar face, 1 3x3 patch face, and 2 PVS clusters.
        let mut lumps: [Vec<u8>; LUMP_COUNT] = std::array::from_fn(|_| Vec::new());

        // Lump 0: Entities
        lumps[LumpKind::Entities.index()] =
            b"{\"classname\" \"worldspawn\"}{\"classname\" \"info_player_deathmatch\" \"origin\" \"0 0 32\" \"angle\" \"90\"}\0"
                .to_vec();

        // Lump 1: Shaders (1 concrete surface)
        let mut shaders = vec![0_u8; 72];
        let name = b"textures/test/brick";
        shaders[..name.len()].copy_from_slice(name);
        lumps[LumpKind::Shaders.index()] = shaders;

        // Lump 10: DrawVerts (3 planar + 9 patch = 12 verts)
        let mut verts = Vec::new();
        let push_v = |buf: &mut Vec<u8>, p: [f32; 3], uv: [f32; 2]| {
            for f in p {
                buf.extend_from_slice(&f.to_le_bytes());
            }
            for f in uv {
                buf.extend_from_slice(&f.to_le_bytes());
            }
            for f in uv {
                buf.extend_from_slice(&f.to_le_bytes());
            }
            for f in [0.0_f32, 0.0, 1.0] {
                buf.extend_from_slice(&f.to_le_bytes());
            }
            buf.extend_from_slice(&[255, 255, 255, 255]);
        };
        push_v(&mut verts, [0.0, 0.0, 0.0], [0.0, 0.0]);
        push_v(&mut verts, [64.0, 0.0, 0.0], [1.0, 0.0]);
        push_v(&mut verts, [0.0, 64.0, 0.0], [0.0, 1.0]);
        for r in 0..3 {
            for c in 0..3 {
                push_v(
                    &mut verts,
                    [
                        c as f32 * 32.0,
                        r as f32 * 32.0,
                        if c == 1 { 8.0 } else { 0.0 },
                    ],
                    [c as f32 * 0.5, r as f32 * 0.5],
                );
            }
        }
        lumps[LumpKind::DrawVerts.index()] = verts;

        // Lump 11: DrawIndexes (CW in Z-up: 0, 2, 1 so normal-check flips to CCW 0, 1, 2)
        let mut idxs = Vec::new();
        for i in [0_i32, 2, 1] {
            idxs.extend_from_slice(&i.to_le_bytes());
        }
        lumps[LumpKind::DrawIndexes.index()] = idxs;

        // Lump 13: Faces (face 0 planar, face 1 3x3 patch)
        let mut faces = Vec::new();
        let push_face = |buf: &mut Vec<u8>, spec: [i32; 7]| {
            let [ftype, fv, nv, fi, ni, pw, ph] = spec;
            buf.extend_from_slice(&0_i32.to_le_bytes()); // shader 0
            buf.extend_from_slice(&(-1_i32).to_le_bytes()); // fog
            buf.extend_from_slice(&ftype.to_le_bytes());
            buf.extend_from_slice(&fv.to_le_bytes());
            buf.extend_from_slice(&nv.to_le_bytes());
            buf.extend_from_slice(&fi.to_le_bytes());
            buf.extend_from_slice(&ni.to_le_bytes());
            buf.extend_from_slice(&0_i32.to_le_bytes()); // lightmap 0
            buf.extend_from_slice(&0_i32.to_le_bytes());
            buf.extend_from_slice(&0_i32.to_le_bytes());
            buf.extend_from_slice(&(LIGHTMAP_WIDTH as i32).to_le_bytes());
            buf.extend_from_slice(&(LIGHTMAP_HEIGHT as i32).to_le_bytes());
            for _ in 0..12 {
                buf.extend_from_slice(&0.0_f32.to_le_bytes());
            }
            buf.extend_from_slice(&pw.to_le_bytes());
            buf.extend_from_slice(&ph.to_le_bytes());
        };
        push_face(&mut faces, [1, 0, 3, 0, 3, 0, 0]);
        push_face(&mut faces, [2, 3, 9, 0, 0, 3, 3]);
        lumps[LumpKind::Faces.index()] = faces;

        // Lump 14: 1 Lightmap
        lumps[LumpKind::Lightmaps.index()] = vec![200_u8; LIGHTMAP_BYTES];

        // Lump 16: VisData (2 clusters: cluster 0 sees {0}; cluster 1 sees {0, 1})
        let mut vis = Vec::new();
        vis.extend_from_slice(&2_i32.to_le_bytes());
        vis.extend_from_slice(&1_i32.to_le_bytes());
        vis.push(0b0000_0001);
        vis.push(0b0000_0011);
        lumps[LumpKind::VisData.index()] = vis;

        // Assemble binary IBSP v47
        let mut raw = Vec::new();
        raw.extend_from_slice(&BSP_MAGIC);
        raw.extend_from_slice(&BSP_VERSION.to_le_bytes());
        let dir_start = raw.len();
        raw.resize(dir_start + LUMP_COUNT * 8, 0);
        for kind in LumpKind::ALL {
            let payload = &lumps[kind.index()];
            let off = raw.len() as i32;
            let len = payload.len() as i32;
            let e = dir_start + kind.index() * 8;
            raw[e..e + 4].copy_from_slice(&off.to_le_bytes());
            raw[e + 4..e + 8].copy_from_slice(&len.to_le_bytes());
            raw.extend_from_slice(payload);
        }

        let bsp = BspMap::parse(&raw).expect("synthetic BSP parses");

        let mut builder = MeshBatchBuilder {
            keep_uv1: true,
            want_tangents: true,
            ..MeshBatchBuilder::default()
        };
        builder.append_face(&bsp, 0, &bsp.faces[0]);
        builder.append_face(&bsp, 1, &bsp.faces[1]);
        assert_eq!(builder.solid_faces, 2);
        let patch_tangents: Vec<[f32; 4]> = builder.tangents[3..].to_vec();

        let mesh = builder.build_mesh();
        assert!(mesh.attribute(Mesh::ATTRIBUTE_POSITION).is_some());
        assert!(mesh.attribute(Mesh::ATTRIBUTE_NORMAL).is_some());
        assert!(mesh.attribute(Mesh::ATTRIBUTE_UV_0).is_some());
        assert!(mesh.attribute(Mesh::ATTRIBUTE_UV_1).is_some());
        // Neutral white vertex colours are not uploaded (#213).
        assert!(mesh.attribute(Mesh::ATTRIBUTE_COLOR).is_none());
        // 3 planar verts + adaptive patch: curved along U (7 columns), extruded along V
        // (2 rows) = 14 verts (instead of the fixed 7*7 = 49).
        assert_eq!(mesh.count_vertices(), 17);
        assert!(matches!(mesh.indices(), Some(Indices::U16(_))));
        // Mixed planar + patch batch: patch vertices keep their analytic tangents (#213).
        let Some(VertexAttributeValues::Float32x4(tangents)) =
            mesh.attribute(Mesh::ATTRIBUTE_TANGENT)
        else {
            panic!("tangents");
        };
        assert_eq!(&tangents[3..], patch_tangents.as_slice());
        assert!(tangents[..3].iter().all(|t| t[3] != 0.0));

        // Classic (no normal maps) batches skip TANGENT / MikkTSpace; unlit batches drop UV_1.
        let mut lean = MeshBatchBuilder::default();
        lean.append_face(&bsp, 0, &bsp.faces[0]);
        let lean = lean.build_mesh();
        assert!(lean.attribute(Mesh::ATTRIBUTE_TANGENT).is_none());
        assert!(lean.attribute(Mesh::ATTRIBUTE_UV_1).is_none());
        assert!(lean.attribute(Mesh::ATTRIBUTE_COLOR).is_none());

        // Verify PvsCluster visibility queries.
        let c0 = PvsCluster::single(0);
        let c1 = PvsCluster::single(1);
        assert!(c0.is_visible_from(&bsp, 0));
        assert!(!c1.is_visible_from(&bsp, 0));
        assert!(c0.is_visible_from(&bsp, 1));
        assert!(c1.is_visible_from(&bsp, 1));
    }

    #[test]
    fn foliage_expands_one_model_copy_per_patch_width_instance() {
        use etgold_bsp::BspDrawVert;
        let vert = |p: [f32; 3], color: [u8; 4]| BspDrawVert {
            position: glam::Vec3::from_array(p),
            uv0: glam::Vec2::ZERO,
            uv1: glam::Vec2::ZERO,
            normal: glam::Vec3::Z,
            color,
        };
        // Model: one triangle (3 verts, patchHeight = 3); instances follow (patchWidth).
        let model = [
            vert([0.0, 0.0, 0.0], [255; 4]),
            vert([8.0, 0.0, 0.0], [255; 4]),
            vert([0.0, 0.0, 16.0], [255; 4]),
        ];
        let make_face = |instances: usize| {
            let mut verts = model.to_vec();
            for i in 0..instances {
                verts.push(vert(
                    [100.0 * i as f32, 50.0, 10.0],
                    [10 * i as u8, 0, 0, 255],
                ));
            }
            verts
        };

        let mut builder = MeshBatchBuilder {
            foliage_height_scale: Some(2.0),
            ..MeshBatchBuilder::default()
        };
        let widths = [4_usize, 7, 1];
        for &w in &widths {
            builder.append_foliage(&make_face(w), &[0, 1, 2], 3, w);
        }
        // Acceptance (#66): rendered instances == sum of the BSP patchWidth values.
        let expected: usize = widths.iter().sum();
        assert_eq!(builder.foliage_instances, expected);
        assert_eq!(builder.positions.len(), expected * 3);
        assert_eq!(builder.indices.len(), expected * 3);

        // Instance 1 of the first face: translated by its origin, height scaled by r_drawfoliage.
        let top = Vec3::from_array(builder.positions[3 + 2]);
        let expected_top = et_to_bevy_pos(glam::Vec3::new(100.0, 50.0, 10.0 + 32.0));
        assert!((top - expected_top).length() < 1e-4, "{top:?}");
        // Radix thinning factor rides in UV_1.x.
        assert_eq!(builder.uv1s[3][0], foliage_radix(1));
        assert_eq!(foliage_radix(0), 1.0);
        assert_eq!(foliage_radix(3), 1.5625);

        // Malformed surfaces (too few verts) are ignored without panicking.
        builder.append_foliage(&model[..2], &[0, 1, 2], 3, 5);
        assert_eq!(builder.foliage_instances, expected);
    }

    #[test]
    fn vid_restart_reloads_latched_cvars_and_requests_active_map_reload() {
        #[derive(Resource, Default)]
        struct CapturedLoads(Vec<String>);

        fn collect_loads(
            mut reader: MessageReader<LoadMapRequest>,
            mut out: ResMut<CapturedLoads>,
        ) {
            for req in reader.read() {
                out.0.push(req.map_name.clone());
            }
        }

        let mut app = App::new();
        let mut store = CvarStore::default();
        crate::render::image_quality::register_render_cvars(&mut store.0);
        crate::ui::video::register_video_cvars(&mut store.0);
        store.0.set("r_picmip", "2").unwrap();
        store.0.set("r_mapOverBrightBits", "3").unwrap();
        store.0.set("r_overBrightBits", "1").unwrap();
        store.0.set("r_textureAnisotropy", "16").unwrap();

        app.insert_resource(store)
            .init_resource::<RenderCvarState>()
            .init_resource::<RenderSettings>()
            .init_resource::<TextureCache>()
            .init_resource::<Assets<Image>>()
            .init_resource::<LoadedMapAssets>()
            .init_resource::<CapturedLoads>()
            .add_message::<VidRestartEvent>()
            .add_message::<LoadMapRequest>()
            .add_systems(Update, (handle_vid_restart_system, collect_loads).chain());

        // Without a loaded map, vid_restart still applies latched cvars and emits no map reload.
        app.world_mut().write_message(VidRestartEvent);
        app.update();

        assert_eq!(app.world().resource::<RenderCvarState>().texture.picmip, 2);
        assert_eq!(
            app.world().resource::<RenderCvarState>().texture.anisotropy,
            16
        );
        assert_eq!(app.world().resource::<TextureCache>().quality().picmip, 2);
        assert_eq!(
            app.world().resource::<TextureCache>().quality().anisotropy,
            16
        );
        // 3 - 1 = 2 bits -> DEFAULT_LIGHTMAP_OVERBRIGHT (4.0).
        assert!(
            (app.world().resource::<RenderSettings>().lightmap_overbright
                - super::super::lighting::DEFAULT_LIGHTMAP_OVERBRIGHT)
                .abs()
                < 1e-4
        );
        assert!(app.world().resource::<CapturedLoads>().0.is_empty());

        // With an active map loaded, vid_restart updates overbright and triggers LoadMapRequest.
        app.world_mut().resource_mut::<LoadedMapAssets>().map_name = Some("goldrush".to_owned());
        app.world_mut()
            .resource_mut::<CvarStore>()
            .0
            .set("r_overBrightBits", "0")
            .unwrap();
        app.world_mut().write_message(VidRestartEvent);
        app.update();

        // 3 - 0 = 3 bits -> 2 * DEFAULT_LIGHTMAP_OVERBRIGHT (8.0).
        assert!(
            (app.world().resource::<RenderSettings>().lightmap_overbright
                - 2.0 * super::super::lighting::DEFAULT_LIGHTMAP_OVERBRIGHT)
                .abs()
                < 1e-4
        );
        assert_eq!(
            app.world().resource::<CapturedLoads>().0,
            vec!["goldrush".to_owned()]
        );
    }

    #[test]
    fn resolve_pvs_cluster_freezes_cluster_while_r_lockpvs_is_enabled() {
        use etgold_bsp::{
            BspHeader, BspLeaf, BspNode, BspPlane, BspVisData, LightGrid, LumpDirEntry,
        };
        let bsp = BspMap {
            header: BspHeader {
                magic: BSP_MAGIC,
                version: BSP_VERSION,
                lumps: [LumpDirEntry {
                    offset: 0,
                    length: 0,
                }; LUMP_COUNT],
            },
            entities: Vec::new(),
            shaders: Vec::new(),
            planes: vec![BspPlane {
                normal: glam::Vec3::X,
                dist: 0.0,
            }],
            nodes: vec![BspNode {
                plane: 0,
                children: [-1, -2],
                mins: [-128, -128, -128],
                maxs: [128, 128, 128],
            }],
            leaves: vec![
                BspLeaf {
                    cluster: 0,
                    area: 0,
                    mins: [0, -128, -128],
                    maxs: [128, 128, 128],
                    first_leaf_face: 0,
                    num_leaf_faces: 0,
                    first_leaf_brush: 0,
                    num_leaf_brushes: 0,
                },
                BspLeaf {
                    cluster: 1,
                    area: 0,
                    mins: [-128, -128, -128],
                    maxs: [0, 128, 128],
                    first_leaf_face: 0,
                    num_leaf_faces: 0,
                    first_leaf_brush: 0,
                    num_leaf_brushes: 0,
                },
            ],
            leaf_faces: Vec::new(),
            leaf_brushes: Vec::new(),
            models: Vec::new(),
            brushes: Vec::new(),
            brush_sides: Vec::new(),
            draw_verts: Vec::new(),
            draw_indexes: Vec::new(),
            fogs: Vec::new(),
            faces: Vec::new(),
            lightmaps: Vec::new(),
            light_grid: LightGrid {
                origin: glam::Vec3::ZERO,
                cell_size: glam::Vec3::new(64.0, 64.0, 128.0),
                bounds: [0, 0, 0],
                cells: Vec::new(),
            },
            vis_data: BspVisData::default(),
        };

        let mut locked = None;
        // Unlocked: +X is cluster 0, -X is cluster 1.
        assert_eq!(
            resolve_pvs_cluster(&bsp, glam::Vec3::new(32.0, 0.0, 0.0), false, &mut locked),
            0
        );
        assert_eq!(locked, None);
        // Lock at cluster 0, then move camera into cluster 1 -> stays frozen at cluster 0.
        assert_eq!(
            resolve_pvs_cluster(&bsp, glam::Vec3::new(32.0, 0.0, 0.0), true, &mut locked),
            0
        );
        assert_eq!(
            resolve_pvs_cluster(&bsp, glam::Vec3::new(-32.0, 0.0, 0.0), true, &mut locked),
            0
        );
        assert_eq!(locked, Some(0));
        // Unlock -> immediately resolves cluster 1 again.
        assert_eq!(
            resolve_pvs_cluster(&bsp, glam::Vec3::new(-32.0, 0.0, 0.0), false, &mut locked),
            1
        );
        assert_eq!(locked, None);
    }

    #[test]
    fn raycast_bsp_shader_returns_hit_face_shader_name_and_distance() {
        use etgold_bsp::{
            BspDrawVert, BspHeader, BspModel, BspShader, BspVisData, LightGrid, LumpDirEntry,
        };
        let bsp = BspMap {
            header: BspHeader {
                magic: BSP_MAGIC,
                version: BSP_VERSION,
                lumps: [LumpDirEntry {
                    offset: 0,
                    length: 0,
                }; LUMP_COUNT],
            },
            entities: Vec::new(),
            shaders: vec![BspShader {
                name: "textures/oasis/sand_wall".to_owned(),
                surface_flags: 0,
                content_flags: 1,
            }],
            planes: Vec::new(),
            nodes: Vec::new(),
            leaves: Vec::new(),
            leaf_faces: Vec::new(),
            leaf_brushes: Vec::new(),
            models: vec![BspModel {
                mins: glam::Vec3::splat(-128.0),
                maxs: glam::Vec3::splat(128.0),
                first_face: 0,
                num_faces: 1,
                first_brush: 0,
                num_brushes: 0,
            }],
            brushes: Vec::new(),
            brush_sides: Vec::new(),
            draw_verts: vec![
                BspDrawVert {
                    position: glam::Vec3::new(100.0, -32.0, -32.0),
                    uv0: glam::Vec2::ZERO,
                    uv1: glam::Vec2::ZERO,
                    normal: glam::Vec3::NEG_X,
                    color: [255; 4],
                },
                BspDrawVert {
                    position: glam::Vec3::new(100.0, 32.0, -32.0),
                    uv0: glam::Vec2::ZERO,
                    uv1: glam::Vec2::ZERO,
                    normal: glam::Vec3::NEG_X,
                    color: [255; 4],
                },
                BspDrawVert {
                    position: glam::Vec3::new(100.0, 0.0, 64.0),
                    uv0: glam::Vec2::ZERO,
                    uv1: glam::Vec2::ZERO,
                    normal: glam::Vec3::NEG_X,
                    color: [255; 4],
                },
            ],
            draw_indexes: vec![0, 1, 2],
            fogs: Vec::new(),
            faces: vec![BspFace {
                shader_num: 0,
                fog_num: -1,
                face_type: FaceType::Planar,
                first_vert: 0,
                num_verts: 3,
                first_index: 0,
                num_indexes: 3,
                lightmap_num: 2,
                lightmap_x: 0,
                lightmap_y: 0,
                lightmap_width: 128,
                lightmap_height: 128,
                lightmap_origin: glam::Vec3::ZERO,
                lightmap_vecs: [glam::Vec3::ZERO, glam::Vec3::ZERO, glam::Vec3::NEG_X],
                patch_width: 0,
                patch_height: 0,
            }],
            lightmaps: Vec::new(),
            light_grid: LightGrid {
                origin: glam::Vec3::ZERO,
                cell_size: glam::Vec3::new(64.0, 64.0, 128.0),
                bounds: [0, 0, 0],
                cells: Vec::new(),
            },
            vis_data: BspVisData::default(),
        };

        let hit = raycast_bsp_shader(&bsp, None, glam::Vec3::ZERO, glam::Vec3::X, 1024.0);
        assert_eq!(hit.shader_name.as_deref(), Some("textures/oasis/sand_wall"));
        assert!((hit.distance - 100.0).abs() < 1e-3);
        assert_eq!(hit.face_type, Some("Planar"));
        assert_eq!(hit.lightmap_num, Some(2));

        let miss = raycast_bsp_shader(&bsp, None, glam::Vec3::ZERO, glam::Vec3::NEG_X, 1024.0);
        assert!(miss.shader_name.is_none());
    }

    #[test]
    fn compact_indices_switches_to_u32_only_past_u16_range() {
        assert!(matches!(
            compact_indices(vec![0, 1, 65_535], 65_536),
            Indices::U16(v) if v == vec![0, 1, 65_535]
        ));
        assert!(matches!(compact_indices(vec![0, 1, 65_536], 65_537), Indices::U32(_)));
    }

    #[test]
    fn atlas_tile_remaps_lightmap_uvs_and_tcgen_lightmap_shaders_opt_out() {
        let tile = LightmapTile {
            page: 0,
            uv_rect: Rect::new(0.5, 0.25, 0.625, 0.5),
        };
        let builder = MeshBatchBuilder {
            uv1_tile: Some(tile),
            ..MeshBatchBuilder::default()
        };
        assert_eq!(builder.lightmap_uv(glam::Vec2::new(0.5, 1.0)), [0.5625, 0.5]);
        let lib = ShaderLibrary::default();
        let plain = lib.get_or_default("textures/test/brick");
        assert!(!shader_has_lightmap_tcgen_texture(&plain));
        let mut detail = plain.clone();
        detail.stages.push(ShaderStage {
            map: Some(MapSource::Map("textures/test/detail".to_owned())),
            tc_gen: TcGen::Lightmap,
            ..ShaderStage::default()
        });
        assert!(shader_has_lightmap_tcgen_texture(&detail));
        assert!(shader_reads_lightmap_uv(&detail));
    }

    #[test]
    fn deformed_batches_get_padded_bounds_instead_of_no_frustum_culling() {
        let wave = etgold_shader::WaveForm {
            func: etgold_shader::WaveFunc::Sin,
            base: 2.0,
            amplitude: 6.0,
            phase: 0.0,
            freq: 1.0,
        };
        let deforms = vec![DeformVertexes::Wave { div: 64.0, wave }];
        let mut builder = MeshBatchBuilder {
            deform: Some(DeformCapture::default()),
            ..MeshBatchBuilder::default()
        };
        for p in [[0.0, 0.0, 0.0], [32.0, 0.0, 0.0], [0.0, 0.0, 32.0]] {
            let et = glam::Vec3::from_array(p);
            builder.positions.push(et_to_bevy_pos(et).to_array());
            builder.capture_deform_vertex(et, glam::Vec3::Z, glam::Vec2::ZERO);
        }
        let aabb = builder.deform_aabb(&deforms).expect("deformed batch has bounds");
        let surface = Q3DeformedSurface::from_capture(
            deforms.clone(),
            builder.deform.clone().expect("capture"),
        );
        // Every evaluated position over a full period stays inside the padded bounds.
        for step in 0..64 {
            let (positions, _) = surface.evaluate(step as f32 / 64.0, None);
            let (min, max) = (Vec3::from(aabb.min()), Vec3::from(aabb.max()));
            for p in positions {
                let p = Vec3::from_array(p);
                assert!(p.cmpge(min).all() && p.cmple(max).all(), "{p:?} outside {aabb:?}");
            }
        }
        // Static batches carry no deform bounds (Bevy computes their Aabb).
        assert!(MeshBatchBuilder::default().deform_aabb(&deforms).is_none());
    }

    #[test]
    fn deform_system_skips_mesh_upload_for_culled_batches() {
        let mut app = App::new();
        app.init_resource::<Time>()
            .init_resource::<Assets<Mesh>>()
            .add_systems(Update, update_q3_deforms_system);
        let rest = [0.0_f32, 0.0, 0.0];
        let mesh = Mesh::new(
            PrimitiveTopology::TriangleList,
            RenderAssetUsages::default(),
        )
        .with_inserted_attribute(Mesh::ATTRIBUTE_POSITION, vec![rest]);
        let handle = app.world_mut().resource_mut::<Assets<Mesh>>().add(mesh);
        let surface = Q3DeformedSurface {
            deforms: vec![DeformVertexes::Move {
                offset: glam::Vec3::new(0.0, 0.0, 8.0),
                wave: etgold_shader::WaveForm {
                    func: etgold_shader::WaveFunc::Sin,
                    base: 1.0,
                    amplitude: 0.0,
                    phase: 0.0,
                    freq: 1.0,
                },
            }],
            et_positions: vec![glam::Vec3::ZERO],
            et_normals: vec![glam::Vec3::Z],
            uvs: vec![glam::Vec2::ZERO],
            quads: Vec::new(),
        };
        let entity = app
            .world_mut()
            .spawn((surface, Mesh3d(handle.clone()), ViewVisibility::HIDDEN))
            .id();
        let position = |app: &App| -> [f32; 3] {
            let meshes = app.world().resource::<Assets<Mesh>>();
            match meshes
                .get(&handle)
                .and_then(|m| m.attribute(Mesh::ATTRIBUTE_POSITION))
            {
                Some(VertexAttributeValues::Float32x3(p)) => p[0],
                _ => panic!("positions"),
            }
        };
        let ticks_before = app
            .world()
            .get_resource_change_ticks::<Assets<Mesh>>()
            .expect("ticks")
            .changed;
        app.update();
        // Off-screen (culled) deformed batch: no CPU deform and no `Assets<Mesh>` mutation.
        assert_eq!(position(&app), rest);
        let ticks_after = app
            .world()
            .get_resource_change_ticks::<Assets<Mesh>>()
            .expect("ticks")
            .changed;
        assert_eq!(ticks_before, ticks_after);

        app.world_mut()
            .entity_mut(entity)
            .insert(ViewVisibility::VISIBLE);
        app.update();
        assert_eq!(position(&app), [0.0, 8.0, 0.0]);
    }

    /// Two-cluster map split at `x = 0`: `+X` = cluster 0 (sees only itself), `-X` = cluster 1
    /// (sees both).
    fn two_cluster_map() -> BspMap {
        use etgold_bsp::{
            BspHeader, BspLeaf, BspNode, BspPlane, BspVisData, LightGrid, LumpDirEntry,
        };
        let leaf = |cluster: i32, mins: [i32; 3], maxs: [i32; 3]| BspLeaf {
            cluster,
            area: 0,
            mins,
            maxs,
            first_leaf_face: 0,
            num_leaf_faces: 0,
            first_leaf_brush: 0,
            num_leaf_brushes: 0,
        };
        BspMap {
            header: BspHeader {
                magic: BSP_MAGIC,
                version: BSP_VERSION,
                lumps: [LumpDirEntry {
                    offset: 0,
                    length: 0,
                }; LUMP_COUNT],
            },
            entities: Vec::new(),
            shaders: Vec::new(),
            planes: vec![BspPlane {
                normal: glam::Vec3::X,
                dist: 0.0,
            }],
            nodes: vec![BspNode {
                plane: 0,
                children: [-1, -2],
                mins: [-128, -128, -128],
                maxs: [128, 128, 128],
            }],
            leaves: vec![
                leaf(0, [0, -128, -128], [128, 128, 128]),
                leaf(1, [-128, -128, -128], [0, 128, 128]),
            ],
            leaf_faces: Vec::new(),
            leaf_brushes: Vec::new(),
            models: Vec::new(),
            brushes: Vec::new(),
            brush_sides: Vec::new(),
            draw_verts: Vec::new(),
            draw_indexes: Vec::new(),
            fogs: Vec::new(),
            faces: Vec::new(),
            lightmaps: Vec::new(),
            light_grid: LightGrid {
                origin: glam::Vec3::ZERO,
                cell_size: glam::Vec3::new(64.0, 64.0, 128.0),
                bounds: [0, 0, 0],
                cells: Vec::new(),
            },
            vis_data: BspVisData {
                num_vecs: 2,
                vec_size: 1,
                vecs: vec![0b01, 0b11],
            },
        }
    }

    #[test]
    fn pvs_system_culls_per_view_without_minus_one_poisoning() {
        let mut app = App::new();
        app.init_resource::<LoadedMapAssets>()
            .init_resource::<RenderSettings>()
            .init_resource::<SkyRenderState>()
            .add_systems(Update, pvs_visibility_system);
        {
            let mut loaded = app.world_mut().resource_mut::<LoadedMapAssets>();
            loaded.bsp = Some(Arc::new(two_cluster_map()));
            // Sky only in cluster 1, which cluster 0 cannot see.
            loaded.sky_clusters = vec![1];
        }
        // Main camera inside cluster 0 (ET +X).
        app.world_mut().spawn((
            Camera3d::default(),
            GlobalTransform::from_translation(et_to_bevy_pos(glam::Vec3::new(32.0, 0.0, 0.0))),
        ));
        let spawn = |app: &mut App, clusters: Vec<i32>, layers_only: bool| -> Entity {
            let mut e = app.world_mut().spawn((
                PvsCluster::from_clusters(clusters),
                Visibility::Inherited,
                all_scene_layers(),
            ));
            if layers_only {
                e.insert(PvsCullByLayers);
            }
            e.id()
        };
        let far = spawn(&mut app, vec![1], false);
        let near = spawn(&mut app, vec![0], false);
        // Unclustered batch (kept apart from clustered ones): visible from everywhere.
        let unclustered = spawn(&mut app, Vec::new(), false);
        let far_light = spawn(&mut app, vec![1], true);
        app.update();

        let vis = |app: &App, e: Entity| *app.world().get::<Visibility>(e).expect("vis");
        let layers = |app: &App, e: Entity| app.world().get::<RenderLayers>(e).expect("l").clone();
        assert_eq!(vis(&app, far), Visibility::Hidden);
        assert_eq!(vis(&app, near), Visibility::Inherited);
        assert_eq!(vis(&app, unclustered), Visibility::Inherited);
        assert_eq!(layers(&app, near), RenderLayers::layer(0));
        // Layer-culled entities keep their externally owned `Visibility`.
        assert_eq!(vis(&app, far_light), Visibility::Inherited);
        assert_eq!(layers(&app, far_light), RenderLayers::none());
        assert!(app.world().resource::<SkyRenderState>().sky_pvs_culled);

        // A multiview PIP camera in cluster 1 sees `far` through its own layer only; the main
        // view keeps culling it.
        app.world_mut().spawn((
            crate::render::multiview::MultiviewCamera { pid: 3 },
            GlobalTransform::from_translation(et_to_bevy_pos(glam::Vec3::new(-32.0, 0.0, 0.0))),
        ));
        app.update();
        assert_eq!(vis(&app, far), Visibility::Inherited);
        assert_eq!(layers(&app, far), RenderLayers::layer(MULTIVIEW_SCENE_LAYER));
        assert_eq!(layers(&app, near), RenderLayers::from_layers(&[0, MULTIVIEW_SCENE_LAYER]));
        assert_eq!(layers(&app, far_light), RenderLayers::layer(MULTIVIEW_SCENE_LAYER));

        // In-place cluster edits (pooled decals) are re-checked without a view change.
        app.world_mut()
            .get_mut::<PvsCluster>(near)
            .expect("pvs")
            .clusters = vec![1];
        app.update();
        assert_eq!(layers(&app, near), RenderLayers::layer(MULTIVIEW_SCENE_LAYER));
    }

    #[test]
    fn static_brush_classes_and_placed_bounds() {
        assert!(is_static_brush_class("func_explosive"));
        assert!(is_static_brush_class("FUNC_STATIC"));
        assert!(!is_static_brush_class("script_mover"));
        assert!(!is_static_brush_class("func_door"));
        let origin = et_to_bevy_pos(glam::Vec3::new(100.0, 0.0, 0.0));
        let transform = Transform::from_translation(origin);
        let half = glam::Vec3::splat(8.0);
        let (lo, hi) = placed_bounds_et(-half, half, &transform);
        assert!((lo - glam::Vec3::new(91.0, -9.0, -9.0)).length() < 1e-3, "{lo:?}");
        assert!((hi - glam::Vec3::new(109.0, 9.0, 9.0)).length() < 1e-3, "{hi:?}");
    }

    #[test]
    fn inline_submodel_local_view_axes_unrotate_camera_by_entity_rotation() {
        let cam = GlobalTransform::from(Transform::IDENTITY);
        let entity = GlobalTransform::from(Transform::from_rotation(Quat::from_rotation_y(
            std::f32::consts::FRAC_PI_2,
        )));
        let local = EtViewAxes::from_bevy_local(&cam, &entity);
        // Camera looks Bevy -Z; entity is rotated +90 deg around Y, so inv(-90 deg) maps -Z -> +X (ET +X).
        assert!((local.forward - glam::Vec3::X).length() < 1e-4);
    }
}
