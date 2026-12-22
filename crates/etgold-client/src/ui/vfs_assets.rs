//! Runtime loading of stock W:ET HUD / menu art (`gfx/hud/*`, `gfx/2d/*`, `ui/assets/*`, ...)
//! and `fonts/*.dat` glyph atlases straight from the user's mounted VFS.
//!
//! Stock art comes from the user's mounted game files. The three official ETGold map
//! previews are also bundled so the vote menu can show maps before their first download.

use std::collections::VecDeque;
use std::sync::LazyLock;

use bevy::asset::RenderAssetUsages;
use bevy::image::{ImageAddressMode, ImageFilterMode, ImageSampler, ImageSamplerDescriptor};
use bevy::platform::collections::{HashMap, HashSet};
use bevy::prelude::*;
use bevy::render::render_resource::{Extent3d, TextureDimension, TextureFormat};
use bevy::tasks::{AsyncComputeTaskPool, Task};
use bevy_egui::{EguiContexts, EguiTextureHandle, EguiUserTextures, egui};
use etgold_shader::{BlendFactor, BlendFunc};
use etgold_vfs::Vfs;
use image::RgbaImage;

use crate::render::MapVfsResource;
use crate::render::image_quality::{
    build_texture_image_from_raw, mip_chain_total_bytes, mip_level_count,
};
use crate::ui::fonts::{
    ET_HUD_FONT_DAT, ET_HUD_SMALL_FONT_DAT, ET_MENU_FONT_DAT, ET_MENU_SMALL_FONT_DAT, EtVfsFonts,
    LoadedEtFont, parse_et_font_dat,
};
use crate::ui::state::{PlayerClass, Team};

mod decode;
mod paths;

pub use decode::{build_alpha_weighted_mip_image, decode_rgba};
pub use paths::{
    UI_VFS_IMAGE_PATHS, class_icon_path, crosshair_path, fireteam_icon_path, mod_icon_path,
    preferred_clouds_path, preferred_huge_logo, preferred_small_logo, rank_icon_path,
    resolve_image_path, skill_medal_path, stock_weapon_icon_fallback, team_flag_path,
    team_win_flag_path, team_win_text_path, weapon_icon_path,
};

use decode::*;
use paths::*;

/// One decoded VFS image uploaded as a Bevy [`Image`] asset (GPU-only: the CPU pixels are
/// dropped after upload, `RenderAssetUsages::RENDER_WORLD`).
#[derive(Debug, Clone)]
pub struct UiVfsImage {
    /// Strong asset handle (straight alpha, for `bevy_ui` `ImageNode`).
    pub handle: Handle<Image>,
    /// Premultiplied-alpha handle for `bevy_egui` (equals [`Self::handle`] when already opaque
    /// or free of non-black transparent pixels). Otherwise a reserved handle whose texture is
    /// built lazily the first time egui registers it (see [`load_ui_vfs_assets_system`]).
    pub egui_handle: Handle<Image>,
    /// Source pixel size.
    pub size: UVec2,
}

impl UiVfsImage {
    /// An image whose egui handle is [`Self::handle`] (opaque / black-transparent art, tests).
    #[must_use]
    pub fn shared(handle: Handle<Image>, size: UVec2) -> Self {
        Self {
            egui_handle: handle.clone(),
            handle,
            size,
        }
    }
}

/// Maximum number of lazily loaded `levelshots/*` previews retained in [`UiVfsImages`].
pub const MAX_CACHED_LEVELSHOTS: usize = 48;

/// Stock UI images decoded from the currently mounted VFS (keyed by [`image_key`]).
#[derive(Resource, Debug, Default)]
pub struct UiVfsImages {
    images: HashMap<String, UiVfsImage>,
    /// Keys already looked up on demand and absent from the current VFS mount.
    missing: HashSet<String>,
    /// Active layer signature of the mounted VFS the images were loaded from (avoids full UI
    /// asset reloads when per-map local VFS scoping preserves the same active pak stack).
    source: Option<u64>,
    /// `true` once Stage-2 (in-game HUD, weapon/rank/mod icons, crosshairs, HUD fonts) has been
    /// decoded for the current [`Self::source`]. Deferred past Main Menu launch so cold startup
    /// doesn't decode 125+ HUD images and 17×512px crosshairs (~23 MB) before Frame 1.
    hud_loaded: bool,
    /// Separate egui handles whose premultiplied texture is built on first egui use, with the
    /// image key to re-decode from the VFS.
    egui_queue: HashMap<AssetId<Image>, String>,
    /// LRU order of lazily loaded `levelshots/*` keys for bounded VRAM eviction.
    levelshot_order: VecDeque<String>,
}

impl UiVfsImages {
    /// Returns the loaded image for `path` (any extension / case), if present in the VFS.
    #[must_use]
    pub fn get(&self, path: &str) -> Option<&UiVfsImage> {
        if path.is_empty() {
            return None;
        }
        if let Some(image) = self.images.get(path) {
            return Some(image);
        }
        if is_canonical_key(path) {
            return None;
        }
        self.images.get(&image_key(path))
    }

    /// `true` if `path` was found and decoded.
    #[must_use]
    pub fn contains(&self, path: &str) -> bool {
        self.get(path).is_some()
    }

    /// Number of loaded images.
    #[must_use]
    pub fn len(&self) -> usize {
        self.images.len()
    }

    /// `true` if no VFS art is loaded (procedural fallback everywhere).
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.images.is_empty()
    }

    /// Registers an image (used by the loader and tests).
    pub fn insert(&mut self, path: &str, image: UiVfsImage) {
        let key = image_key(path);
        self.missing.remove(&key);
        if image.egui_handle != image.handle {
            self.egui_queue
                .entry(image.egui_handle.id())
                .or_insert_with(|| key.clone());
        }
        self.images.insert(key, image);
    }

    /// Registers an alternate key (e.g. a shader name) for an already-loaded image without
    /// overwriting or re-queueing its VFS decode source in [`Self::egui_queue`].
    fn insert_alias(&mut self, alias: &str, image: UiVfsImage) {
        let key = image_key(alias);
        self.missing.remove(&key);
        self.images.insert(key, image);
    }

    /// `true` while `path`'s premultiplied egui texture still waits for its first egui use.
    #[cfg(test)]
    #[must_use]
    pub fn egui_pending(&self, path: &str) -> bool {
        self.get(path)
            .is_some_and(|i| self.egui_queue.contains_key(&i.egui_handle.id()))
    }

    /// Records `path` as absent in the current VFS mount so on-demand lookups skip re-reading disk.
    pub fn mark_missing(&mut self, path: &str) {
        let key = image_key(path);
        if !key.is_empty() {
            self.missing.insert(key);
        }
    }

    /// `true` if an earlier on-demand lookup confirmed `path` is missing in the current VFS.
    #[must_use]
    pub fn is_known_missing(&self, path: &str) -> bool {
        if self.missing.contains(path) {
            return true;
        }
        !is_canonical_key(path) && self.missing.contains(&image_key(path))
    }

    fn touch_levelshot(&mut self, key: &str) {
        if let Some(pos) = self.levelshot_order.iter().position(|k| k == key) {
            self.levelshot_order.remove(pos);
            self.levelshot_order.push_back(key.to_owned());
        }
    }

    fn insert_levelshot(&mut self, key: &str, image: UiVfsImage, images: &mut Assets<Image>) {
        let canonical = image_key(key);
        self.insert(&canonical, image);
        if let Some(pos) = self.levelshot_order.iter().position(|k| k == &canonical) {
            self.levelshot_order.remove(pos);
        }
        self.levelshot_order.push_back(canonical);
        while self.levelshot_order.len() > MAX_CACHED_LEVELSHOTS {
            if let Some(evicted_key) = self.levelshot_order.pop_front()
                && let Some(evicted) = self.images.remove(&evicted_key)
            {
                self.egui_queue.remove(&evicted.egui_handle.id());
                images.remove(evicted.handle.id());
                if evicted.egui_handle != evicted.handle {
                    images.remove(evicted.egui_handle.id());
                }
            }
        }
    }
}

fn read_levelshot(vfs: &Vfs, key: &str) -> Option<RgbaImage> {
    // Keep active mod overrides first. Other maps' PK3s are normally out of scope
    // during intermission. Read only their preview without activating the archive.
    read_and_decode_vfs_image(vfs, key)
        .or_else(|| {
            candidate_image_paths(key).into_iter().find_map(|path| {
                let bytes = vfs.read_discoverable_bytes(&path).ok()?;
                decode_rgba(&bytes, &path)
            })
        })
        .or_else(|| {
            let png: &[u8] = match key {
                "levelshots/dublonisland" => {
                    include_bytes!("../../../../maps/dublonisland/src/levelshots/dublonisland.png")
                }
                "levelshots/ironvalley" => {
                    include_bytes!("../../../../maps/ironvalley/src/levelshots/ironvalley.png")
                }
                "levelshots/norddal" => {
                    include_bytes!("../../../../maps/norddal/src/levelshots/norddal.png")
                }
                _ => return None,
            };
            decode_rgba(png, &format!("{key}.png"))
        })
}

/// Lazily loads and caches a map preview levelshot (`levelshots/<map>`, falling back to
/// `levelshots/<map>_cc`) in [`UiVfsImages`], returning the cache key if available.
///
/// The cache is bounded to [`MAX_CACHED_LEVELSHOTS`] entries with LRU eviction.
pub fn ensure_levelshot_loaded(
    vfs: &Vfs,
    map_name: &str,
    images: &mut Assets<Image>,
    ui_images: &mut UiVfsImages,
) -> Option<String> {
    let clean = etgold_vfs::sanitize_map_stem(map_name)?;
    for candidate in [
        format!("levelshots/{clean}"),
        format!("levelshots/{clean}_cc"),
    ] {
        if ui_images.contains(&candidate) {
            ui_images.touch_levelshot(&candidate);
            return Some(candidate);
        }
        if ui_images.is_known_missing(&candidate) {
            continue;
        }
        if let Some(rgba) = read_levelshot(vfs, &candidate) {
            // The lazy egui pass only sees active files. Keep the decoded preview
            // available to both renderers even when it came from outside that scope.
            let loaded = upload_rgba(images, rgba, false);
            ui_images.insert_levelshot(&candidate, loaded, images);
            return Some(candidate);
        }
        ui_images.mark_missing(&candidate);
    }
    None
}

/// Resolves and reads an image reference from `vfs` in layer-precedence order (so a higher-priority
/// pak shipping `.jpg` overrides a lower-priority pak's `.tga`), decoding it to RGBA.
///
/// When `base_only` is `true`, reads only from base `etmain` layers (excluding game mods and
/// non-stock third-party `.pk3`s).
fn read_and_decode_vfs_image_with(vfs: &Vfs, path: &str, base_only: bool) -> Option<RgbaImage> {
    let candidates = candidate_image_paths(path);
    if candidates.is_empty() {
        return None;
    }
    let mut failed: Option<String> = None;
    let first = if base_only {
        vfs.read_first_base_by_layer_precedence(&candidates)
    } else {
        vfs.read_first_by_layer_precedence(&candidates)
    };
    if let Ok((resolved, bytes)) = first {
        if let Some(rgba) = decode_rgba(&bytes, resolved) {
            return Some(rgba);
        }
        failed = Some(resolved.to_owned());
    }
    for candidate in &candidates {
        if failed
            .as_deref()
            .is_some_and(|f| f.eq_ignore_ascii_case(candidate))
        {
            continue;
        }
        let read = if base_only {
            vfs.read_base_bytes(candidate)
        } else {
            vfs.read_bytes(candidate)
        };
        if let Ok(bytes) = read
            && let Some(rgba) = decode_rgba(&bytes, candidate)
        {
            return Some(rgba);
        }
    }
    None
}

fn read_and_decode_vfs_image(vfs: &Vfs, path: &str) -> Option<RgbaImage> {
    read_and_decode_vfs_image_with(vfs, path, false)
}

fn read_and_decode_base_vfs_image(vfs: &Vfs, path: &str) -> Option<RgbaImage> {
    read_and_decode_vfs_image_with(vfs, path, true)
}

/// Loads a main-menu `et_clouds` backdrop texture from base `etmain` assets as non-sRGB
/// `Rgba8Unorm` with a full mip chain and hardware linear filtering (`Repeat` for clouds/lightning,
/// `ClampToEdge` for the vignette mask), allowing `et_clouds.wgsl` to filter and blend directly in
/// sRGB-encoded space.
pub fn load_et_clouds_image(
    vfs: &Vfs,
    path: &str,
    repeat: bool,
    images: &mut Assets<Image>,
) -> Option<UiVfsImage> {
    let rgba = read_and_decode_base_vfs_image(vfs, path)?;
    let size = UVec2::new(rgba.width(), rgba.height());
    let mut image = build_texture_image_from_raw(
        size.x,
        size.y,
        rgba.into_raw(),
        TextureFormat::Rgba8Unorm,
        true,
    );
    image.asset_usage = RenderAssetUsages::RENDER_WORLD;
    let mut sampler = ImageSamplerDescriptor::linear();
    sampler.set_address_mode(if repeat {
        ImageAddressMode::Repeat
    } else {
        ImageAddressMode::ClampToEdge
    });
    image.sampler = ImageSampler::Descriptor(sampler);
    Some(UiVfsImage::shared(images.add(image), size))
}

/// Loads a stock or mod crosshair (`gfx/2d/crosshair*`), reconstructing classic `32x32` / `64x64`
/// assets into crisp anti-aliased `512x512` textures with halo-free trilinear mipmaps.
pub fn load_crosshair_image(
    vfs: &Vfs,
    path: &str,
    images: &mut Assets<Image>,
) -> Option<UiVfsImage> {
    let rgba = enhance_crosshair_rgba(read_and_decode_vfs_image(vfs, path)?);
    let size = UVec2::new(rgba.width(), rgba.height());
    let needs_egui = needs_egui_premultiply(rgba.as_raw());
    let handle = images.add(build_alpha_weighted_mip_image(rgba));
    if !needs_egui {
        return Some(UiVfsImage::shared(handle, size));
    }
    Some(UiVfsImage {
        handle,
        egui_handle: images.reserve_handle(),
        size,
    })
}

/// Loads a tactical command-map / compass background (`levelshots/<map>_cc`) exempt from
/// `r_picmip`, upscaling classic 512px maps 2× via Catmull-Rom with gentle luminance
/// sharpening, a full mipmap chain, and clamped linear/anisotropic filtering so the rotated
/// compass stays crisp without shimmering.
pub fn load_command_map_image(
    vfs: &Vfs,
    path: &str,
    images: &mut Assets<Image>,
) -> Option<UiVfsImage> {
    let mut rgba = read_and_decode_vfs_image(vfs, path)?;
    if rgba.width() > 0 && rgba.height() > 0 && rgba.width() <= 1024 && rgba.height() <= 1024 {
        rgba = image::imageops::resize(
            &rgba,
            rgba.width() * 2,
            rgba.height() * 2,
            image::imageops::FilterType::CatmullRom,
        );
        sharpen_command_map(&mut rgba, 0.45);
    }
    let size = UVec2::new(rgba.width(), rgba.height());
    let pixels = premultiply_srgb_for_egui(&rgba).unwrap_or_else(|| rgba.into_raw());
    let mut image =
        build_texture_image_from_raw(size.x, size.y, pixels, TextureFormat::Rgba8UnormSrgb, true);
    image.asset_usage = RenderAssetUsages::RENDER_WORLD;
    image.sampler = ImageSampler::Descriptor(ImageSamplerDescriptor {
        label: Some("etgold_command_map".to_owned()),
        address_mode_u: ImageAddressMode::ClampToEdge,
        address_mode_v: ImageAddressMode::ClampToEdge,
        address_mode_w: ImageAddressMode::ClampToEdge,
        mag_filter: ImageFilterMode::Linear,
        min_filter: ImageFilterMode::Linear,
        mipmap_filter: ImageFilterMode::Linear,
        anisotropy_clamp: 8,
        ..Default::default()
    });
    Some(UiVfsImage::shared(images.add(image), size))
}

/// Uploads decoded RGBA pixels as a linear-filtered sRGB UI image. Whenever straight-alpha
/// transparent pixels contain non-black RGB, egui needs a premultiplied copy: with `lazy` the
/// handle is only reserved (built on first egui use once cached in [`UiVfsImages`]), otherwise
/// the copy is built now.
fn upload_rgba(images: &mut Assets<Image>, rgba: RgbaImage, lazy: bool) -> UiVfsImage {
    let size = UVec2::new(rgba.width(), rgba.height());
    if !needs_egui_premultiply(rgba.as_raw()) {
        return UiVfsImage::shared(images.add(build_ui_image(size, rgba.into_raw())), size);
    }
    if lazy {
        let handle = images.add(build_ui_image(size, rgba.into_raw()));
        return UiVfsImage {
            handle,
            egui_handle: images.reserve_handle(),
            size,
        };
    }
    let premul = premultiply_srgb_for_egui(&rgba);
    let handle = images.add(build_ui_image(size, rgba.into_raw()));
    let egui_handle = match premul {
        Some(pixels) => images.add(build_ui_image(size, pixels)),
        None => handle.clone(),
    };
    UiVfsImage {
        handle,
        egui_handle,
        size,
    }
}

/// `true` when the shader registered at `path` uses a multiplicative filter blend
/// (`GL_DST_COLOR GL_ZERO` or `GL_ZERO GL_SRC_COLOR`) on its primary mapped stage.
fn shader_uses_filter_mask(vfs: &MapVfsResource, path: &str) -> bool {
    let Some(shader) = vfs.shaders.get(path) else {
        return false;
    };
    shader
        .stages
        .iter()
        .find(|stage| {
            stage
                .map
                .as_ref()
                .and_then(|m| m.primary_texture())
                .is_some()
        })
        .and_then(|stage| stage.blend_func)
        .is_some_and(|bf| {
            matches!(
                bf,
                BlendFunc {
                    src: BlendFactor::DstColor,
                    dst: BlendFactor::Zero,
                } | BlendFunc {
                    src: BlendFactor::Zero,
                    dst: BlendFactor::SrcColor,
                }
            )
        })
}

fn load_vfs_image_with(
    vfs: &Vfs,
    path: &str,
    images: &mut Assets<Image>,
    lazy: bool,
    base_only: bool,
) -> Option<UiVfsImage> {
    let rgba = read_and_decode_vfs_image_with(vfs, path, base_only)?;
    Some(upload_rgba(images, rgba, lazy))
}

fn load_vfs_ui_image_for_shader(
    vfs: &MapVfsResource,
    tex_path: &str,
    shader_filter: bool,
    known_filter_fallback: bool,
    images: &mut Assets<Image>,
    lazy: bool,
) -> Option<UiVfsImage> {
    let mut rgba = read_and_decode_vfs_image(&vfs.vfs, tex_path)?;
    if shader_filter || (known_filter_fallback && is_fully_opaque(&rgba)) {
        rgba = convert_filter_mask_to_alpha(rgba);
    }
    Some(upload_rgba(images, rgba, lazy))
}

/// Reads, decodes, and uploads one VFS image reference. A premultiplied egui copy, when
/// needed, is created lazily on first egui use for images cached in [`UiVfsImages`] (images
/// kept elsewhere are only meant for `bevy_ui` / 3D materials via [`UiVfsImage::handle`]).
pub fn load_vfs_image(vfs: &Vfs, path: &str, images: &mut Assets<Image>) -> Option<UiVfsImage> {
    load_vfs_image_with(vfs, path, images, true, false)
}

/// Reads, decodes, and uploads one base-game (`etmain`-only) UI image reference so game mods
/// cannot override menu or non-HUD UI artwork.
pub fn load_base_vfs_image(
    vfs: &Vfs,
    path: &str,
    images: &mut Assets<Image>,
) -> Option<UiVfsImage> {
    load_vfs_image_with(vfs, path, images, true, true)
}

/// Returns the shared [`UiVfsImages`] entry for `path`, decoding and uploading it only on the
/// first request for the current mount, so modules never load the same VFS image twice.
///
/// Menu and non-HUD UI paths ([`is_menu_ui_image_path`]) are always read from base `etmain`
/// assets without consulting mod layers or mod shader scripts.
pub fn ensure_ui_image(
    vfs: &MapVfsResource,
    path: &str,
    images: &mut Assets<Image>,
    ui_images: &mut UiVfsImages,
) -> Option<UiVfsImage> {
    if is_menu_ui_image_path(path) {
        if ui_images.source != Some(vfs.vfs.active_layer_signature()) {
            return load_vfs_image_with(&vfs.vfs, path, images, false, true);
        }
        if let Some(image) = ui_images.get(path) {
            return Some(image.clone());
        }
        if ui_images.is_known_missing(path) {
            return None;
        }
        if let Some(image) = load_base_vfs_image(&vfs.vfs, path, images) {
            ui_images.insert(path, image.clone());
            return Some(image);
        }
        ui_images.mark_missing(path);
        return None;
    }

    let shader_filter = shader_uses_filter_mask(vfs, path);
    let known_filter_fallback = is_known_filter_reticle_path(path);
    if ui_images.source != Some(vfs.vfs.active_layer_signature()) {
        // The cache belongs to another mount and is about to be reset: load standalone, with
        // an eager egui copy since this image cannot be materialized through the cache.
        return load_vfs_ui_image_for_shader(
            vfs,
            path,
            shader_filter,
            known_filter_fallback,
            images,
            false,
        )
        .or_else(|| {
            let aliased = resolve_shader_map_path(vfs, path)?;
            load_vfs_ui_image_for_shader(
                vfs,
                aliased,
                shader_filter,
                known_filter_fallback,
                images,
                false,
            )
        });
    }
    if let Some(image) = ui_images.get(path) {
        return Some(image.clone());
    }
    if ui_images.is_known_missing(path) {
        return None;
    }
    if let Some(image) = load_vfs_ui_image_for_shader(
        vfs,
        path,
        shader_filter,
        known_filter_fallback,
        images,
        true,
    ) {
        ui_images.insert(path, image.clone());
        return Some(image);
    }
    if let Some(aliased) = resolve_shader_map_path(vfs, path) {
        // Filter-blend shaders transform the source texture into a black alpha mask, so keep
        // them isolated under `path` rather than overwriting the raw `aliased` texture slot.
        if shader_filter || known_filter_fallback {
            if let Some(img) = load_vfs_ui_image_for_shader(
                vfs,
                aliased,
                shader_filter,
                known_filter_fallback,
                images,
                true,
            ) {
                ui_images.insert(path, img.clone());
                return Some(img);
            }
            ui_images.mark_missing(path);
            return None;
        }
        let image = if let Some(existing) = ui_images.get(aliased) {
            existing.clone()
        } else if let Some(img) = load_vfs_image(&vfs.vfs, aliased, images) {
            ui_images.insert(aliased, img.clone());
            img
        } else {
            ui_images.mark_missing(path);
            return None;
        };
        // Keep `egui_queue` keyed by the resolved VFS file path (`aliased`), not the shader name,
        // so lazy egui premultiplication can re-decode it (e.g. `sprites/cm_medic_revive`).
        ui_images.insert_alias(path, image.clone());
        return Some(image);
    }
    ui_images.mark_missing(path);
    None
}

/// Builds the premultiplied egui textures of cached images that egui has registered
/// (`requested`), re-decoding their source from the VFS once. Returns how many were built.
pub fn materialize_requested_egui_images(
    vfs: &Vfs,
    images: &mut Assets<Image>,
    ui_images: &mut UiVfsImages,
    requested: impl Fn(AssetId<Image>) -> bool,
) -> usize {
    let mut built = 0;
    ui_images.egui_queue.retain(|&id, key| {
        if !requested(id) {
            return true;
        }
        if images.get(id).is_some() {
            return false;
        }
        let decoded = if is_menu_ui_image_path(key) {
            read_and_decode_base_vfs_image(vfs, key)
        } else {
            read_and_decode_vfs_image(vfs, key).map(|rgba| {
                if is_crosshair_image_path(key) {
                    enhance_crosshair_rgba(rgba)
                } else {
                    rgba
                }
            })
        };
        match decoded {
            Some(rgba) => {
                let size = UVec2::new(rgba.width(), rgba.height());
                let pixels = premultiply_srgb_for_egui(&rgba).unwrap_or_else(|| rgba.into_raw());
                let _ = images.insert(id, build_ui_image(size, pixels));
                built += 1;
            }
            None => warn!("UI: could not re-decode {key} for its egui texture"),
        }
        false
    });
    built
}

/// Loads a Q3/W:ET `fonts/*.dat` glyph table and its `.tga` atlas pages from the VFS.
pub fn load_vfs_font(
    vfs: &Vfs,
    dat_path: &str,
    images: &mut Assets<Image>,
) -> Option<LoadedEtFont> {
    let bytes = vfs.read_bytes(dat_path).ok()?;
    let info = parse_et_font_dat(&bytes)?;
    let mut pages = Vec::new();
    for page in info.pages() {
        let image = load_vfs_image(vfs, &page, images)?;
        pages.push((image.handle, image.size));
    }
    Some(LoadedEtFont { info, pages })
}

/// Loads a base-game (`etmain`-only) Q3/W:ET `fonts/*.dat` glyph table and its atlas pages so
/// game mods cannot override menu fonts.
pub fn load_base_vfs_font(
    vfs: &Vfs,
    dat_path: &str,
    images: &mut Assets<Image>,
) -> Option<LoadedEtFont> {
    let bytes = vfs.read_base_bytes(dat_path).ok()?;
    let info = parse_et_font_dat(&bytes)?;
    let mut pages = Vec::new();
    for page in info.pages() {
        let image = load_base_vfs_image(vfs, &page, images)?;
        pages.push((image.handle, image.size));
    }
    Some(LoadedEtFont { info, pages })
}

/// Lazily loads and caches the stock crosshair texture (and its `_alt` overlay if present)
/// for `draw_crosshair` (`cg_drawCrosshair`), enhancing only the active sprite on demand.
pub fn ensure_crosshair_loaded(
    vfs: &Vfs,
    draw_crosshair: i32,
    images: &mut Assets<Image>,
    ui_images: &mut UiVfsImages,
) -> bool {
    let Some(base) = crosshair_path(draw_crosshair) else {
        return false;
    };
    let alt = format!("{base}_alt");
    let mut loaded_any = false;
    for path in [base.as_str(), alt.as_str()] {
        if ui_images.contains(path) || ui_images.is_known_missing(path) {
            continue;
        }
        if let Some(image) = load_crosshair_image(vfs, path, images) {
            ui_images.insert(path, image);
            loaded_any = true;
        } else {
            ui_images.mark_missing(path);
        }
    }
    loaded_any
}

struct DecodedUiImage {
    path: String,
    size: UVec2,
    image: Image,
    needs_egui: bool,
}

enum DecodedBatchEntry {
    Direct(DecodedUiImage),
    Alias {
        alias: String,
        target: String,
        target_image: DecodedUiImage,
    },
    Missing(String),
}

struct DecodedFont {
    info: crate::ui::fonts::EtFontInfo,
    pages: Vec<(Image, UVec2)>,
}

struct Stage2DecodeOutput {
    source: u64,
    images: Vec<DecodedUiImage>,
    hud_font: Option<DecodedFont>,
    hud_small_font: Option<DecodedFont>,
}

struct CrosshairDecodeOutput {
    source: u64,
    images: Vec<DecodedUiImage>,
    missing: Vec<String>,
}

/// Output of an off-thread [`AsyncUiImageBatchLoader`] decode pass.
pub struct UiImageBatchOutput {
    source: u64,
    entries: Vec<DecodedBatchEntry>,
}

/// Reusable off-thread VFS UI image batch loader for secondary HUD modules (`popups`,
/// `hud_extras`, `overlays`). Decodes on [`AsyncComputeTaskPool`] when available (or inline in
/// headless worlds) and exposes a cheap read-only [`Self::needs_run`] predicate for `.run_if`.
#[derive(Default)]
pub struct AsyncUiImageBatchLoader {
    loaded_source: Option<u64>,
    task: Option<Task<UiImageBatchOutput>>,
}

impl AsyncUiImageBatchLoader {
    /// Cheap read-only predicate for `.run_if(...)`: returns `true` only while a background
    /// decode is in flight or when the mounted VFS layer signature changed since the last load.
    #[must_use]
    pub fn needs_run(&self, vfs: Option<&MapVfsResource>) -> bool {
        if self.task.is_some() {
            return true;
        }
        let source = vfs.map(|v| v.vfs.active_layer_signature());
        source != self.loaded_source
    }

    /// Polls any in-flight decode task, or starts decoding missing `paths` for the current VFS.
    pub fn poll_or_spawn<'a>(
        &mut self,
        vfs: Option<&MapVfsResource>,
        paths: impl IntoIterator<Item = &'a str>,
        images: &mut Assets<Image>,
        ui_images: &mut UiVfsImages,
    ) {
        let current_source = vfs.map(|v| v.vfs.active_layer_signature());
        if let Some(task) = self.task.as_mut() {
            if let Some(out) = bevy::tasks::futures::check_ready(task) {
                self.task = None;
                if Some(out.source) == current_source {
                    for entry in out.entries {
                        commit_batch_entry(entry, images, ui_images);
                    }
                    self.loaded_source = current_source;
                    return;
                }
            } else if current_source == self.loaded_source {
                return;
            } else {
                self.task = None;
            }
        }

        if current_source == self.loaded_source {
            return;
        }
        let Some(vfs) = vfs else {
            self.loaded_source = None;
            return;
        };
        let Some(sig) = current_source else {
            self.loaded_source = None;
            return;
        };

        let pending_paths: Vec<String> = paths
            .into_iter()
            .filter(|p| !ui_images.contains(p) && !ui_images.is_known_missing(p))
            .map(str::to_owned)
            .collect();
        if pending_paths.is_empty() {
            self.loaded_source = Some(sig);
            return;
        }

        if let Some(pool) = AsyncComputeTaskPool::try_get() {
            let vfs_clone = vfs.clone();
            self.loaded_source = Some(sig);
            self.task = Some(pool.spawn(async move {
                let entries = pending_paths
                    .iter()
                    .map(|p| decode_batch_entry(&vfs_clone, p))
                    .collect();
                UiImageBatchOutput {
                    source: sig,
                    entries,
                }
            }));
        } else {
            for path in &pending_paths {
                let _ = ensure_ui_image(vfs, path, images, ui_images);
            }
            self.loaded_source = Some(sig);
        }
    }
}

/// Tracks in-flight off-thread Stage-2 HUD & lazy-crosshair decode tasks for
/// [`load_ui_vfs_assets_system`] so [`should_run_load_ui_vfs_assets`] can skip idle frames
/// without borrowing `Assets<Image>` or `UiVfsImages` mutably.
#[derive(Resource, Default)]
pub struct UiVfsAsyncState {
    stage2_task: Option<(u64, Task<Stage2DecodeOutput>)>,
    crosshair_task: Option<(u64, i32, Task<CrosshairDecodeOutput>)>,
    verified_crosshair: Option<(u64, u64)>,
}

fn build_decoded_ui_image(path: String, rgba: RgbaImage) -> DecodedUiImage {
    let size = UVec2::new(rgba.width(), rgba.height());
    let needs_egui = needs_egui_premultiply(rgba.as_raw());
    let image = build_ui_image(size, rgba.into_raw());
    DecodedUiImage {
        path,
        size,
        image,
        needs_egui,
    }
}

fn decode_vfs_ui_image_for_shader_off_thread(
    vfs: &MapVfsResource,
    store_path: &str,
    tex_path: &str,
    shader_filter: bool,
    known_filter_fallback: bool,
) -> Option<DecodedUiImage> {
    let mut rgba = read_and_decode_vfs_image(&vfs.vfs, tex_path)?;
    if shader_filter || (known_filter_fallback && is_fully_opaque(&rgba)) {
        rgba = convert_filter_mask_to_alpha(rgba);
    }
    Some(build_decoded_ui_image(store_path.to_owned(), rgba))
}

fn decode_batch_entry(vfs: &MapVfsResource, path: &str) -> DecodedBatchEntry {
    if is_menu_ui_image_path(path) {
        return match read_and_decode_base_vfs_image(&vfs.vfs, path) {
            Some(rgba) => DecodedBatchEntry::Direct(build_decoded_ui_image(path.to_owned(), rgba)),
            None => DecodedBatchEntry::Missing(path.to_owned()),
        };
    }
    let shader_filter = shader_uses_filter_mask(vfs, path);
    let known_filter_fallback = is_known_filter_reticle_path(path);
    if let Some(decoded) = decode_vfs_ui_image_for_shader_off_thread(
        vfs,
        path,
        path,
        shader_filter,
        known_filter_fallback,
    ) {
        return DecodedBatchEntry::Direct(decoded);
    }
    if let Some(aliased) = resolve_shader_map_path(vfs, path) {
        if shader_filter || known_filter_fallback {
            return match decode_vfs_ui_image_for_shader_off_thread(
                vfs,
                path,
                aliased,
                shader_filter,
                known_filter_fallback,
            ) {
                Some(decoded) => DecodedBatchEntry::Direct(decoded),
                None => DecodedBatchEntry::Missing(path.to_owned()),
            };
        }
        return match read_and_decode_vfs_image(&vfs.vfs, aliased) {
            Some(rgba) => DecodedBatchEntry::Alias {
                alias: path.to_owned(),
                target: aliased.to_owned(),
                target_image: build_decoded_ui_image(aliased.to_owned(), rgba),
            },
            None => DecodedBatchEntry::Missing(path.to_owned()),
        };
    }
    DecodedBatchEntry::Missing(path.to_owned())
}

fn commit_decoded_ui_image(decoded: DecodedUiImage, images: &mut Assets<Image>) -> UiVfsImage {
    let handle = images.add(decoded.image);
    if !decoded.needs_egui {
        UiVfsImage::shared(handle, decoded.size)
    } else {
        UiVfsImage {
            handle,
            egui_handle: images.reserve_handle(),
            size: decoded.size,
        }
    }
}

fn commit_batch_entry(
    entry: DecodedBatchEntry,
    images: &mut Assets<Image>,
    ui_images: &mut UiVfsImages,
) {
    match entry {
        DecodedBatchEntry::Direct(decoded) => {
            if !ui_images.contains(&decoded.path) {
                let path = decoded.path.clone();
                let uploaded = commit_decoded_ui_image(decoded, images);
                ui_images.insert(&path, uploaded);
            }
        }
        DecodedBatchEntry::Alias {
            alias,
            target,
            target_image,
        } => {
            if !ui_images.contains(&alias) {
                let uploaded = if let Some(existing) = ui_images.get(&target) {
                    existing.clone()
                } else {
                    let img = commit_decoded_ui_image(target_image, images);
                    ui_images.insert(&target, img.clone());
                    img
                };
                ui_images.insert_alias(&alias, uploaded);
            }
        }
        DecodedBatchEntry::Missing(path) => {
            if !ui_images.contains(&path) {
                ui_images.mark_missing(&path);
            }
        }
    }
}

fn decode_vfs_font_off_thread(vfs: &Vfs, dat_path: &str) -> Option<DecodedFont> {
    let bytes = vfs.read_bytes(dat_path).ok()?;
    let info = parse_et_font_dat(&bytes)?;
    let mut pages = Vec::new();
    for page in info.pages() {
        let rgba = read_and_decode_vfs_image(vfs, &page)?;
        let size = UVec2::new(rgba.width(), rgba.height());
        let image = build_ui_image(size, rgba.into_raw());
        pages.push((image, size));
    }
    Some(DecodedFont { info, pages })
}

fn commit_decoded_font(decoded: DecodedFont, images: &mut Assets<Image>) -> LoadedEtFont {
    let pages = decoded
        .pages
        .into_iter()
        .map(|(img, size)| (images.add(img), size))
        .collect();
    LoadedEtFont {
        info: decoded.info,
        pages,
    }
}

fn decode_hud_stage_off_thread(vfs: &MapVfsResource, source: u64) -> Stage2DecodeOutput {
    let mut decoded_images = Vec::new();
    for path in UI_VFS_IMAGE_PATHS {
        match *path {
            "textures/skies_sd/wurzburg_clouds"
            | "ui/assets/clouds"
            | "ui/assets/background_mask" => continue,
            p if is_menu_ui_image_path(p) => continue,
            // Stock crosshairs are enhanced lazily on demand for the active `cg_drawCrosshair`.
            p if is_crosshair_image_path(p) => continue,
            _ => {
                if let Some(img) = decode_vfs_ui_image_for_shader_off_thread(
                    vfs,
                    path,
                    path,
                    shader_uses_filter_mask(vfs, path),
                    is_known_filter_reticle_path(path),
                ) {
                    decoded_images.push(img);
                }
            }
        }
    }
    let hud_font = decode_vfs_font_off_thread(&vfs.vfs, ET_HUD_FONT_DAT);
    let hud_small_font = decode_vfs_font_off_thread(&vfs.vfs, ET_HUD_SMALL_FONT_DAT);
    Stage2DecodeOutput {
        source,
        images: decoded_images,
        hud_font,
        hud_small_font,
    }
}

fn commit_stage2_output(
    out: Stage2DecodeOutput,
    images: &mut Assets<Image>,
    ui_images: &mut UiVfsImages,
    fonts: &mut EtVfsFonts,
) {
    for decoded in out.images {
        if !ui_images.contains(&decoded.path) {
            let path = decoded.path.clone();
            let uploaded = commit_decoded_ui_image(decoded, images);
            ui_images.insert(&path, uploaded);
        }
    }
    fonts.hud = out.hud_font.map(|f| commit_decoded_font(f, images));
    fonts.hud_small = out.hud_small_font.map(|f| commit_decoded_font(f, images));
    ui_images.hud_loaded = true;
    info!(
        "UI: loaded {}/{} stock HUD/menu images from VFS (crosshairs lazy; glyph fonts: \
         ariblk27={}, ariblk16={}, courbd30={}, courbd21={})",
        ui_images.len(),
        UI_VFS_IMAGE_PATHS.len(),
        fonts.hud.is_some(),
        fonts.hud_small.is_some(),
        fonts.menu.is_some(),
        fonts.menu_small.is_some(),
    );
}

fn decode_crosshair_slot_off_thread(
    vfs: &Vfs,
    source: u64,
    paths: Vec<String>,
) -> CrosshairDecodeOutput {
    let mut images = Vec::new();
    let mut missing = Vec::new();
    for path in paths {
        if let Some(raw) = read_and_decode_vfs_image(vfs, &path) {
            let rgba = enhance_crosshair_rgba(raw);
            let size = UVec2::new(rgba.width(), rgba.height());
            let needs_egui = needs_egui_premultiply(rgba.as_raw());
            let image = build_alpha_weighted_mip_image(rgba);
            images.push(DecodedUiImage {
                path,
                size,
                image,
                needs_egui,
            });
        } else {
            missing.push(path);
        }
    }
    CrosshairDecodeOutput {
        source,
        images,
        missing,
    }
}

fn active_stock_crosshair_slot(cvars: Option<&crate::ui::state::CvarStore>) -> Option<i32> {
    let reg = &cvars?.0;
    let custom_mode = reg.get_i32("cg_customCrosshair").unwrap_or(0);
    if (1..=4).contains(&custom_mode) {
        return None;
    }
    let draw = reg.get_i32("cg_drawCrosshair").unwrap_or(1);
    (draw >= 0).then(|| draw.rem_euclid(10))
}

fn need_hud_stage_assets(
    screen: Option<&State<crate::ui::UiScreen>>,
    overlays: Option<&crate::ui::UiOverlays>,
    map_load: Option<&crate::render::MapLoadState>,
) -> bool {
    screen.is_none_or(|s| {
        !matches!(
            *s.get(),
            crate::ui::UiScreen::MainMenu | crate::ui::UiScreen::FirstLaunchWizard
        )
    }) || overlays.is_some_and(|o| o.show_settings)
        || map_load.is_some_and(crate::render::MapLoadState::is_loading)
}

/// Cheap read-only `.run_if(...)` predicate for [`load_ui_vfs_assets_system`], skipping idle
/// frames without borrowing `Assets<Image>`, `UiVfsImages`, or `EtVfsFonts` mutably.
#[allow(clippy::too_many_arguments)]
pub fn should_run_load_ui_vfs_assets(
    vfs: Option<Res<MapVfsResource>>,
    screen: Option<Res<State<crate::ui::UiScreen>>>,
    overlays: Option<Res<crate::ui::UiOverlays>>,
    map_load: Option<Res<crate::render::MapLoadState>>,
    cvars: Option<Res<crate::ui::state::CvarStore>>,
    ui_images: Res<UiVfsImages>,
    async_state: Option<Res<UiVfsAsyncState>>,
    user_textures: Option<Res<EguiUserTextures>>,
) -> bool {
    if async_state
        .as_deref()
        .is_some_and(|s| s.stage2_task.is_some() || s.crosshair_task.is_some())
    {
        return true;
    }
    if vfs.as_ref().is_some_and(|v| v.is_changed()) || vfs.is_some() != ui_images.source.is_some() {
        return true;
    }
    if user_textures.as_ref().is_some_and(|u| u.is_changed()) && !ui_images.egui_queue.is_empty() {
        return true;
    }
    let Some(vfs) = vfs.as_deref() else {
        return false;
    };
    let sig = vfs.vfs.active_layer_signature();
    if ui_images.source != Some(sig) {
        return true;
    }
    if !need_hud_stage_assets(screen.as_deref(), overlays.as_deref(), map_load.as_deref()) {
        return false;
    }
    if !ui_images.hud_loaded {
        return true;
    }
    if let Some(cvars) = cvars.as_deref() {
        let cvar_gen = cvars.0.generation();
        if async_state
            .as_deref()
            .is_none_or(|s| s.verified_crosshair != Some((sig, cvar_gen)))
        {
            return true;
        }
    }
    false
}

/// (Re)loads stock UI images and glyph fonts whenever the mounted VFS changes:
/// - **Stage 1 (immediate):** Front-end menu art (`clouds`, `background_mask`, logos) and menu
///   fonts so cold launch -> interactive Main Menu skips decoding 125+ HUD images.
/// - **Stage 2 (deferred, async on `AsyncComputeTaskPool`):** In-game HUD/weapon/rank/mod images
///   and HUD fonts load off-thread once leaving `MainMenu`, opening Settings, or starting a map.
/// - **Stock crosshairs (lazy, on-demand):** Only the active `cg_drawCrosshair` (+ `_alt`) is
///   enhanced to `512×512` with mipmaps when classic sprite crosshairs are active.
#[allow(clippy::too_many_arguments)]
pub fn load_ui_vfs_assets_system(
    vfs: Option<Res<MapVfsResource>>,
    screen: Option<Res<State<crate::ui::UiScreen>>>,
    overlays: Option<Res<crate::ui::UiOverlays>>,
    map_load: Option<Res<crate::render::MapLoadState>>,
    cvars: Option<Res<crate::ui::state::CvarStore>>,
    mut images: ResMut<Assets<Image>>,
    mut ui_images: ResMut<UiVfsImages>,
    mut fonts: ResMut<EtVfsFonts>,
    mut async_state: Option<ResMut<UiVfsAsyncState>>,
    user_textures: Option<Res<EguiUserTextures>>,
) {
    let source = vfs.as_ref().map(|v| v.vfs.active_layer_signature());
    let need_hud_stage =
        need_hud_stage_assets(screen.as_deref(), overlays.as_deref(), map_load.as_deref());

    // Poll any in-flight Stage-2 or lazy-crosshair background tasks first.
    if let Some(state) = async_state.as_deref_mut() {
        if let Some((task_sig, task)) = state.stage2_task.as_mut() {
            let task_sig = *task_sig;
            if Some(task_sig) != source {
                state.stage2_task = None;
            } else if let Some(out) = bevy::tasks::futures::check_ready(task) {
                state.stage2_task = None;
                if Some(out.source) == ui_images.source {
                    commit_stage2_output(out, &mut images, &mut ui_images, &mut fonts);
                }
            }
        }
        if let Some((task_sig, _, task)) = state.crosshair_task.as_mut() {
            let task_sig = *task_sig;
            if Some(task_sig) != source {
                state.crosshair_task = None;
            } else if let Some(out) = bevy::tasks::futures::check_ready(task) {
                state.crosshair_task = None;
                if Some(out.source) == ui_images.source {
                    for decoded in out.images {
                        if !ui_images.contains(&decoded.path) {
                            let path = decoded.path.clone();
                            let uploaded = commit_decoded_ui_image(decoded, &mut images);
                            ui_images.insert(&path, uploaded);
                        }
                    }
                    for path in out.missing {
                        if !ui_images.contains(&path) {
                            ui_images.mark_missing(&path);
                        }
                    }
                }
            }
        }
    }

    if source == ui_images.source {
        if need_hud_stage
            && let Some(vfs) = vfs.as_deref()
            && let Some(sig) = source
        {
            if !ui_images.hud_loaded {
                start_or_run_hud_stage(
                    vfs,
                    sig,
                    &mut images,
                    &mut ui_images,
                    &mut fonts,
                    async_state.as_deref_mut(),
                );
            }
            maybe_load_active_crosshair(
                vfs,
                sig,
                cvars.as_deref(),
                &mut images,
                &mut ui_images,
                async_state.as_deref_mut(),
            );
        }
        // `EguiUserTextures` only changes when egui registers a new texture.
        if let (Some(vfs), Some(user)) = (vfs.as_deref(), user_textures.as_ref())
            && user.is_changed()
        {
            let requested = |id: AssetId<Image>| user.image_id(id).is_some();
            let waiting = ui_images.egui_queue.keys().any(|&id| requested(id));
            if waiting {
                // Building egui copies does not affect `bevy_ui` slots: skip change detection.
                materialize_requested_egui_images(
                    &vfs.vfs,
                    &mut images,
                    ui_images.bypass_change_detection(),
                    requested,
                );
            }
        }
        return;
    }

    if let Some(state) = async_state.as_deref_mut() {
        state.stage2_task = None;
        state.crosshair_task = None;
        state.verified_crosshair = None;
    }
    ui_images.images.clear();
    ui_images.missing.clear();
    ui_images.egui_queue.clear();
    ui_images.levelshot_order.clear();
    ui_images.source = source;
    ui_images.hud_loaded = false;
    fonts.hud = None;
    fonts.hud_small = None;
    fonts.menu = None;
    fonts.menu_small = None;

    let Some(vfs) = vfs else {
        return;
    };
    // Stage 1: front-end menu textures & menu fonts only.
    for path in UI_VFS_IMAGE_PATHS {
        let loaded = match *path {
            "textures/skies_sd/wurzburg_clouds" | "ui/assets/clouds" => {
                load_et_clouds_image(&vfs.vfs, path, true, &mut images)
            }
            "ui/assets/background_mask" => load_et_clouds_image(&vfs.vfs, path, false, &mut images),
            p if is_menu_ui_image_path(p) => load_base_vfs_image(&vfs.vfs, p, &mut images),
            _ => continue,
        };
        if let Some(image) = loaded {
            ui_images.insert(path, image);
        }
    }
    fonts.menu = load_base_vfs_font(&vfs.vfs, ET_MENU_FONT_DAT, &mut images);
    fonts.menu_small = load_base_vfs_font(&vfs.vfs, ET_MENU_SMALL_FONT_DAT, &mut images);

    if need_hud_stage && let Some(sig) = source {
        start_or_run_hud_stage(
            &vfs,
            sig,
            &mut images,
            &mut ui_images,
            &mut fonts,
            async_state.as_deref_mut(),
        );
        maybe_load_active_crosshair(
            &vfs,
            sig,
            cvars.as_deref(),
            &mut images,
            &mut ui_images,
            async_state.as_deref_mut(),
        );
    } else {
        info!(
            "UI: loaded {} front-end menu images from VFS (HUD/crosshairs deferred; menu fonts: \
             courbd30={}, courbd21={})",
            ui_images.len(),
            fonts.menu.is_some(),
            fonts.menu_small.is_some(),
        );
    }
}

fn start_or_run_hud_stage(
    vfs: &MapVfsResource,
    sig: u64,
    images: &mut Assets<Image>,
    ui_images: &mut UiVfsImages,
    fonts: &mut EtVfsFonts,
    async_state: Option<&mut UiVfsAsyncState>,
) {
    if let Some(state) = async_state
        && let Some(pool) = AsyncComputeTaskPool::try_get()
    {
        if state.stage2_task.as_ref().is_some_and(|(s, _)| *s == sig) {
            return;
        }
        let vfs_clone = vfs.clone();
        state.stage2_task = Some((
            sig,
            pool.spawn(async move { decode_hud_stage_off_thread(&vfs_clone, sig) }),
        ));
        return;
    }
    let out = decode_hud_stage_off_thread(vfs, sig);
    commit_stage2_output(out, images, ui_images, fonts);
}

fn maybe_load_active_crosshair(
    vfs: &MapVfsResource,
    sig: u64,
    cvars: Option<&crate::ui::state::CvarStore>,
    images: &mut Assets<Image>,
    ui_images: &mut UiVfsImages,
    mut async_state: Option<&mut UiVfsAsyncState>,
) {
    let cvar_gen = cvars.map(|c| c.0.generation());
    if let (Some(state), Some(cvar_gen)) = (async_state.as_deref(), cvar_gen)
        && state.verified_crosshair == Some((sig, cvar_gen))
    {
        return;
    }
    let Some(slot) = active_stock_crosshair_slot(cvars) else {
        if let (Some(state), Some(cvar_gen)) = (async_state.as_deref_mut(), cvar_gen) {
            state.verified_crosshair = Some((sig, cvar_gen));
        }
        return;
    };
    let Some(base) = crosshair_path(slot) else {
        return;
    };
    let alt = format!("{base}_alt");
    let needed: Vec<String> = [base, alt]
        .into_iter()
        .filter(|p| !ui_images.contains(p) && !ui_images.is_known_missing(p))
        .collect();
    if needed.is_empty() {
        if let (Some(state), Some(cvar_gen)) = (async_state.as_deref_mut(), cvar_gen) {
            state.verified_crosshair = Some((sig, cvar_gen));
        }
        return;
    }
    if let Some(state) = async_state.as_deref_mut()
        && let Some(pool) = AsyncComputeTaskPool::try_get()
    {
        if state
            .crosshair_task
            .as_ref()
            .is_some_and(|(s, sl, _)| *s == sig && *sl == slot)
        {
            return;
        }
        let vfs_arc = std::sync::Arc::clone(&vfs.vfs);
        state.crosshair_task = Some((
            sig,
            slot,
            pool.spawn(async move { decode_crosshair_slot_off_thread(&vfs_arc, sig, needed) }),
        ));
        return;
    }
    ensure_crosshair_loaded(&vfs.vfs, slot, images, ui_images);
    if let (Some(state), Some(cvar_gen)) = (async_state, cvar_gen) {
        state.verified_crosshair = Some((sig, cvar_gen));
    }
}

/// `bevy_ui` image node fed from a VFS image (hidden while the image is missing).
#[derive(Component, Debug, Clone, PartialEq, Eq, Default)]
pub struct VfsImageSlot {
    /// Extension-less VFS path (empty = hidden).
    pub path: String,
}

impl VfsImageSlot {
    /// Creates a slot for `path`.
    #[must_use]
    pub fn new(path: impl Into<String>) -> Self {
        Self { path: path.into() }
    }
}

/// Procedural fallback node shown only while the VFS image at `path` is missing.
#[derive(Component, Debug, Clone, PartialEq, Eq, Default)]
pub struct VfsFallback {
    /// Extension-less VFS path whose absence reveals this node.
    pub path: String,
}

impl VfsFallback {
    /// Creates a fallback bound to `path`.
    #[must_use]
    pub fn new(path: impl Into<String>) -> Self {
        Self { path: path.into() }
    }
}

/// Bundle for a stretched VFS image slot (initially invisible until the image resolves).
#[must_use]
pub fn vfs_image_bundle(path: impl Into<String>) -> (VfsImageSlot, ImageNode, Visibility) {
    (
        VfsImageSlot::new(path),
        ImageNode {
            color: Color::WHITE,
            image_mode: NodeImageMode::Stretch,
            ..default()
        },
        Visibility::Hidden,
    )
}

/// Binds [`VfsImageSlot`] images and toggles [`VfsFallback`] nodes.
#[allow(clippy::type_complexity)]
pub fn apply_vfs_image_slots_system(
    ui_images: Res<UiVfsImages>,
    mut slots: Query<(Ref<VfsImageSlot>, &mut ImageNode, &mut Visibility), Without<VfsFallback>>,
    mut fallbacks: Query<(Ref<VfsFallback>, &mut Visibility), Without<VfsImageSlot>>,
) {
    let force = ui_images.is_changed();
    for (slot, mut node, mut vis) in &mut slots {
        if !force && !slot.is_changed() {
            continue;
        }
        let image = ui_images.get(&slot.path).or_else(|| {
            stock_weapon_icon_fallback(&slot.path).and_then(|stock| ui_images.get(stock))
        });
        match image {
            Some(image) => {
                if node.image != image.handle {
                    node.image = image.handle.clone();
                }
                vis.set_if_neq(Visibility::Inherited);
            }
            None => {
                vis.set_if_neq(Visibility::Hidden);
            }
        }
    }
    for (fallback, mut vis) in &mut fallbacks {
        if !force && !fallback.is_changed() {
            continue;
        }
        let target = if ui_images.contains(&fallback.path) {
            Visibility::Hidden
        } else {
            Visibility::Inherited
        };
        vis.set_if_neq(target);
    }
}

/// Returns the cached `egui::TextureId` for `handle` via a read-only lookup, registering a weak
/// handle only on the first miss so `EguiUserTextures` is not marked changed every frame and
/// strong handles are never leaked in `bevy_egui`.
#[inline]
pub fn register_egui_image(contexts: &mut EguiContexts, handle: &Handle<Image>) -> egui::TextureId {
    contexts
        .image_id(handle.id())
        .unwrap_or_else(|| contexts.add_image(EguiTextureHandle::Weak(handle.id())))
}

/// Registers (once) and returns the egui texture id for a VFS image, if loaded.
pub fn egui_texture(
    contexts: &mut EguiContexts,
    ui_images: &UiVfsImages,
    path: &str,
) -> Option<(egui::TextureId, egui::Vec2)> {
    let image = ui_images.get(path)?;
    let id = register_egui_image(contexts, &image.egui_handle);
    Some((id, egui::vec2(image.size.x as f32, image.size.y as f32)))
}

#[cfg(test)]
mod tests;
