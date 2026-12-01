//! Persistent surface-oriented BSP decals backed by a ring-buffered [`DecalPool`].

use std::collections::HashMap;
use std::sync::Arc;

use bevy::asset::RenderAssetUsages;
use bevy::ecs::message::MessageCursor;
use bevy::image::{ImageAddressMode, ImageFilterMode, ImageSampler, ImageSamplerDescriptor};
use bevy::light::NotShadowCaster;
use bevy::mesh::{Indices, PrimitiveTopology};
use bevy::prelude::*;
use bevy::render::render_resource::{Extent3d, TextureDimension, TextureFormat};
use image::RgbaImage;
use serde::{Deserialize, Serialize};

use crate::render::{LoadMapRequest, LoadedMapAssets, MapVfsResource, PvsCluster, bevy_to_et_pos};
use crate::ui::vfs_assets::{decode_rgba, resolve_image_path};
use crate::vfx::gore::GoreSettings;
use crate::vfx::mark_fragments::{
    MarkFragments, MarkProjector, PatchCache, flat_mark, project_mark,
};
use crate::vfx::{et_dir_to_bevy, et_pos_to_bevy};

/// Default ring-buffer capacity for persistent world decals.
pub const DEFAULT_DECAL_CAP: usize = 256;

/// Base offset along the surface normal (in world units) preventing BSP z-fighting.
pub const DECAL_SURFACE_OFFSET: f32 = 0.25;

/// Small per-slot stagger along the normal so overlapping decals do not z-fight each other.
const DECAL_SLOT_STAGGER: f32 = 0.002;

/// Persistent world decal surface categories.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum DecalKind {
    BulletHole,
    BulletHoleMetal,
    /// `SURF_WOOD` bullet hole (`gfx/damage/wood_mrk`).
    BulletHoleWood,
    /// `SURF_GLASS` bullet hole (`gfx/damage/glass_mrk`).
    BulletHoleGlass,
    ScorchMark,
    Footprint,
    Blood,
}

impl DecalKind {
    /// All persistent decal categories for material caching and preloading.
    pub const ALL: [Self; 7] = [
        Self::BulletHole,
        Self::BulletHoleMetal,
        Self::BulletHoleWood,
        Self::BulletHoleGlass,
        Self::ScorchMark,
        Self::Footprint,
        Self::Blood,
    ];

    /// Stock W:ET / ET:Legacy VFS decal image candidates (extension-less) in priority order.
    #[must_use]
    pub const fn vfs_candidates(self) -> &'static [&'static str] {
        match self {
            Self::BulletHole => &["gfx/damage/bullet_mrk", "gfx/damage/wood_mrk"],
            Self::BulletHoleMetal => &["gfx/damage/metal_mrk", "gfx/damage/bullet_mrk"],
            Self::BulletHoleWood => &["gfx/damage/wood_mrk", "gfx/damage/bullet_mrk"],
            Self::BulletHoleGlass => &["gfx/damage/glass_mrk", "gfx/damage/bullet_mrk"],
            Self::ScorchMark => &["gfx/damage/burn_med_mrk"],
            Self::Footprint => &["sprites/shadow_foot"],
            Self::Blood => &[
                "sprites/blood_dot1",
                "models/weaphits/blood201",
                "gfx/damage/blood_stain",
                "gfx/damage/blood_spurt",
            ],
        }
    }
}

/// Buffered Bevy message requesting a persistent surface decal in Bevy Y-up space.
#[derive(Message, Debug, Clone)]
pub struct SpawnDecalEvent {
    pub pos: Vec3,
    pub normal: Vec3,
    pub radius: f32,
    pub kind: DecalKind,
    /// In-plane orientation (radians); `None` picks a random spin (`CG_ImpactMark`
    /// `random() * 360`). Footprints pass the player's heading.
    pub rotation: Option<f32>,
}

/// Stable pooled-decal state carried by every decal entity for its whole lifetime.
///
/// Recycled decals keep [`PvsCluster`] permanently (updated in place) so pooling never migrates
/// the entity's archetype or retriggers `Added<PvsCluster>` full-map PVS re-scans (#215).
/// Idle decals are flagged `active == false` and kept [`Visibility::Hidden`] by
/// [`hide_inactive_decals`] even when the PVS pass re-shows their cluster.
#[derive(Component, Debug, Clone, Copy, PartialEq, Eq)]
pub struct PooledDecal {
    pub active: bool,
}

/// Metadata for a single slot inside [`DecalPool`].
#[derive(Debug, Clone)]
pub struct DecalSlot {
    pub entity: Option<Entity>,
    pub pos: Vec3,
    pub normal: Vec3,
    pub radius: f32,
    pub kind: DecalKind,
    pub generation: u64,
    /// Elapsed time (seconds) at which the decal is removed (`cg_markTime` / `cg_bloodTime`).
    pub expires_at_secs: Option<f64>,
    /// Elapsed time at which the alpha fade-out starts (`fadeStartTime = time + life - life/16`).
    pub fade_start_secs: Option<f64>,
    /// Last vertex-alpha bucket written by [`fade_decals`] (`FADE_BUCKETS` = opaque).
    pub fade_bucket: u8,
}

/// Alpha quantization of the decal fade-out (cached materials are swapped per bucket).
/// Quantized fade-out steps per decal (8 steps eliminates GPU vertex buffer re-uploads while
/// keeping the 1/16-lifetime fade-out visually smooth, #371).
pub const FADE_BUCKETS: u8 = 8;

/// Total cached material buckets (`0..=FADE_BUCKETS`, where `FADE_BUCKETS` is full opacity).
const FADE_BUCKET_COUNT: usize = FADE_BUCKETS as usize + 1;

/// `R_ProjectDecal` fade window: the last 1/16 of the mark's lifetime (`lifeTime >> 4`).
#[must_use]
pub fn decal_fade_window_secs(lifetime_secs: f32) -> f32 {
    lifetime_secs / 16.0
}

/// Fade alpha in `0..=1` of a decal at `now` (`tr_decals.c`: linear over the fade window).
#[must_use]
pub fn decal_fade_alpha(now: f64, fade_start: f64, expires_at: f64) -> f32 {
    if now <= fade_start || expires_at <= fade_start {
        return 1.0;
    }
    (((expires_at - now) / (expires_at - fade_start)) as f32).clamp(0.0, 1.0)
}

/// Ring-buffered pool capping persistent BSP decals (default: 256).
#[derive(Resource, Debug, Clone)]
pub struct DecalPool {
    slots: Vec<Option<DecalSlot>>,
    free_entities: Vec<Entity>,
    capacity: usize,
    write_cursor: usize,
    active_count: usize,
    generation: u64,
}

impl Default for DecalPool {
    fn default() -> Self {
        Self::new(DEFAULT_DECAL_CAP)
    }
}

impl DecalPool {
    /// Creates a new ring-buffered decal pool with the given `capacity` (minimum 1).
    #[must_use]
    pub fn new(capacity: usize) -> Self {
        let cap = capacity.max(1);
        Self {
            slots: vec![None; cap],
            free_entities: Vec::new(),
            capacity: cap,
            write_cursor: 0,
            active_count: 0,
            generation: 0,
        }
    }

    /// Pops an idle hidden pooled decal entity for reuse, if one is available.
    pub fn pop_free_entity(&mut self) -> Option<Entity> {
        self.free_entities.pop()
    }

    /// Returns a hidden decal entity to the idle pool for reuse.
    pub fn push_free_entity(&mut self, entity: Entity) {
        self.free_entities.push(entity);
    }

    /// Drains all idle pooled decal entities (e.g. on map transition cleanup).
    pub fn take_free_entities(&mut self) -> Vec<Entity> {
        std::mem::take(&mut self.free_entities)
    }

    /// Configured ring-buffer capacity.
    #[must_use]
    pub const fn capacity(&self) -> usize {
        self.capacity
    }

    /// Number of currently occupied decal slots (`<= capacity`).
    #[must_use]
    pub const fn len(&self) -> usize {
        self.active_count
    }

    /// Returns `true` when no decals are currently stored.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.active_count == 0
    }

    /// Next write cursor index in `0..capacity`.
    #[must_use]
    pub const fn write_cursor(&self) -> usize {
        self.write_cursor
    }

    /// Total decals ever inserted (monotonically increasing).
    #[must_use]
    pub const fn total_inserted(&self) -> u64 {
        self.generation
    }

    /// Inserts a decal into the ring buffer, overwriting and returning the oldest slot
    /// once full. Returns `(slot_index, evicted_slot)`.
    pub fn push(
        &mut self,
        pos: Vec3,
        normal: Vec3,
        radius: f32,
        kind: DecalKind,
        entity: Option<Entity>,
    ) -> (usize, Option<DecalSlot>) {
        self.push_with_expiry(pos, normal, radius, kind, entity, None)
    }

    /// [`Self::push`] with an expiry time (seconds on the clock passed to [`Self::expire`]).
    pub fn push_with_expiry(
        &mut self,
        pos: Vec3,
        normal: Vec3,
        radius: f32,
        kind: DecalKind,
        entity: Option<Entity>,
        expires_at_secs: Option<f64>,
    ) -> (usize, Option<DecalSlot>) {
        let idx = self.write_cursor;
        self.generation += 1;
        let new_slot = DecalSlot {
            entity,
            pos,
            normal: normal.normalize_or(Vec3::Y),
            radius: radius.max(0.5),
            kind,
            generation: self.generation,
            expires_at_secs,
            fade_start_secs: expires_at_secs,
            fade_bucket: FADE_BUCKETS,
        };

        let evicted = self.slots[idx].replace(new_slot);
        if evicted.is_none() {
            self.active_count += 1;
        }
        self.write_cursor = (self.write_cursor + 1) % self.capacity;
        (idx, evicted)
    }

    /// Sets the fade-out start of the most recently pushed decal at `index`.
    pub fn set_fade_start(&mut self, index: usize, fade_start_secs: f64) {
        if let Some(Some(slot)) = self.slots.get_mut(index) {
            slot.fade_start_secs = Some(fade_start_secs);
        }
    }

    /// Mutable access to every occupied slot.
    pub fn slots_mut(&mut self) -> impl Iterator<Item = &mut DecalSlot> {
        self.slots.iter_mut().flatten()
    }

    /// Mutable access to every occupied slot together with its ring slot index.
    pub fn slots_enumerated_mut(&mut self) -> impl Iterator<Item = (usize, &mut DecalSlot)> {
        self.slots
            .iter_mut()
            .enumerate()
            .filter_map(|(i, slot)| slot.as_mut().map(|s| (i, s)))
    }

    /// Returns the decal slot at `index`, if occupied.
    #[must_use]
    pub fn get(&self, index: usize) -> Option<&DecalSlot> {
        self.slots.get(index).and_then(Option::as_ref)
    }

    /// Removes and returns every decal whose expiry is at or before `now_secs`.
    pub fn expire(&mut self, now_secs: f64) -> Vec<DecalSlot> {
        if self.active_count == 0 {
            return Vec::new();
        }
        let mut removed = Vec::new();
        for slot in &mut self.slots {
            if slot
                .as_ref()
                .and_then(|s| s.expires_at_secs)
                .is_some_and(|t| t <= now_secs)
                && let Some(entry) = slot.take()
            {
                removed.push(entry);
            }
        }
        self.active_count -= removed.len();
        removed
    }

    /// Removes all tracked decal slots and returns them for entity cleanup (e.g. map change).
    pub fn clear(&mut self) -> Vec<DecalSlot> {
        let mut removed = Vec::with_capacity(self.active_count);
        for slot in &mut self.slots {
            if let Some(entry) = slot.take() {
                removed.push(entry);
            }
        }
        self.write_cursor = 0;
        self.active_count = 0;
        removed
    }
}

/// Stock W:ET blood splatter decal variants (`sprites/blood_dot1..5`), loaded as a set so
/// consecutive flesh impacts vary organically instead of repeating a single stamp.
pub const BLOOD_VFS_VARIANTS: [&str; 5] = [
    "sprites/blood_dot1",
    "sprites/blood_dot2",
    "sprites/blood_dot3",
    "sprites/blood_dot4",
    "sprites/blood_dot5",
];

/// Fallback stock W:ET blood mark variants (`models/weaphits/blood201..205`).
const BLOOD_VFS_FALLBACK_VARIANTS: [&str; 5] = [
    "models/weaphits/blood201",
    "models/weaphits/blood202",
    "models/weaphits/blood203",
    "models/weaphits/blood204",
    "models/weaphits/blood205",
];

/// Number of distinct procedural blood splatter variants generated when VFS art is absent.
const PROCEDURAL_BLOOD_VARIANTS: usize = 4;

/// Shared unit quad mesh and cached per-kind textured [`StandardMaterial`] handles for decals.
#[derive(Resource, Clone)]
pub struct DecalAssets {
    pub quad_mesh: Handle<Mesh>,
    pub bullet_hole_mat: Handle<StandardMaterial>,
    pub bullet_hole_metal_mat: Handle<StandardMaterial>,
    pub scorch_mark_mat: Handle<StandardMaterial>,
    pub footprint_mat: Handle<StandardMaterial>,
    pub blood_mat: Handle<StandardMaterial>,
    blood_variants: Vec<Handle<StandardMaterial>>,
    blood_fade_variants: Vec<[Handle<StandardMaterial>; FADE_BUCKET_COUNT]>,
    vfs_source: Option<usize>,
    cached_materials: HashMap<DecalKind, Handle<StandardMaterial>>,
    cached_fade_materials: HashMap<DecalKind, [Handle<StandardMaterial>; FADE_BUCKET_COUNT]>,
}

impl DecalAssets {
    /// Returns the cached textured material handle for `kind`.
    #[must_use]
    pub fn material_for(&self, kind: DecalKind) -> Handle<StandardMaterial> {
        if let Some(handle) = self.cached_materials.get(&kind) {
            return handle.clone();
        }
        match kind {
            DecalKind::BulletHole | DecalKind::BulletHoleWood | DecalKind::BulletHoleGlass => {
                self.bullet_hole_mat.clone()
            }
            DecalKind::BulletHoleMetal => self.bullet_hole_metal_mat.clone(),
            DecalKind::ScorchMark => self.scorch_mark_mat.clone(),
            DecalKind::Footprint => self.footprint_mat.clone(),
            DecalKind::Blood => self.blood_mat.clone(),
        }
    }

    /// Returns a deterministic material variant for `(kind, slot_index)` so repeated blood
    /// splatters cycle through distinct textures instead of stamping one identical shape.
    #[must_use]
    pub fn material_for_slot(
        &self,
        kind: DecalKind,
        slot_index: usize,
    ) -> Handle<StandardMaterial> {
        if kind == DecalKind::Blood && !self.blood_variants.is_empty() {
            return self.blood_variants[slot_index % self.blood_variants.len()].clone();
        }
        self.material_for(kind)
    }

    /// Returns the cached quantized-alpha material handle for `(kind, slot_index)` at fade
    /// `bucket` (`0` = transparent, [`FADE_BUCKETS`] = full base opacity, `#371`).
    #[must_use]
    pub fn faded_material_for_slot(
        &self,
        kind: DecalKind,
        slot_index: usize,
        bucket: u8,
    ) -> Handle<StandardMaterial> {
        let idx = usize::from(bucket.min(FADE_BUCKETS));
        if idx == FADE_BUCKETS as usize {
            return self.material_for_slot(kind, slot_index);
        }
        if kind == DecalKind::Blood && !self.blood_fade_variants.is_empty() {
            return self.blood_fade_variants[slot_index % self.blood_fade_variants.len()][idx]
                .clone();
        }
        if let Some(buckets) = self.cached_fade_materials.get(&kind) {
            return buckets[idx].clone();
        }
        self.material_for_slot(kind, slot_index)
    }

    /// Number of cached per-kind decal materials.
    #[must_use]
    pub fn cached_material_count(&self) -> usize {
        self.cached_materials.len()
    }

    /// Number of cached blood splatter material variants (`>= 1`).
    #[must_use]
    pub fn blood_variant_count(&self) -> usize {
        self.blood_variants.len()
    }

    /// Refreshes cached decal materials from `vfs` whenever the mounted VFS instance changes.
    /// Returns `true` if materials were rebuilt.
    pub fn sync_vfs(
        &mut self,
        vfs: Option<&MapVfsResource>,
        images: &mut Assets<Image>,
        materials: &mut Assets<StandardMaterial>,
    ) -> bool {
        let ptr = vfs.map(|v| Arc::as_ptr(&v.vfs) as usize);
        if ptr == self.vfs_source {
            return false;
        }
        self.vfs_source = ptr;
        self.cached_materials.clear();
        self.cached_fade_materials.clear();

        let blood_variants = build_blood_decal_materials(vfs, Some(images), materials);
        let blood_fade_variants: Vec<_> = blood_variants
            .iter()
            .map(|h| build_fade_material_buckets(h.clone(), materials))
            .collect();
        let blood_primary = blood_variants[0].clone();
        let blood_primary_fade = blood_fade_variants[0].clone();
        self.blood_variants = blood_variants;
        self.blood_fade_variants = blood_fade_variants;

        for kind in DecalKind::ALL {
            let (mat, fade_buckets) = if kind == DecalKind::Blood {
                (blood_primary.clone(), blood_primary_fade.clone())
            } else {
                let mat = build_decal_material(kind, vfs, Some(images), materials);
                let buckets = build_fade_material_buckets(mat.clone(), materials);
                (mat, buckets)
            };
            self.cached_materials.insert(kind, mat.clone());
            self.cached_fade_materials.insert(kind, fade_buckets);
            match kind {
                DecalKind::BulletHole => self.bullet_hole_mat = mat,
                DecalKind::BulletHoleWood | DecalKind::BulletHoleGlass => {}
                DecalKind::BulletHoleMetal => self.bullet_hole_metal_mat = mat,
                DecalKind::ScorchMark => self.scorch_mark_mat = mat,
                DecalKind::Footprint => self.footprint_mat = mat,
                DecalKind::Blood => self.blood_mat = mat,
            }
        }
        true
    }
}

/// Allocates `FADE_BUCKETS` quantized-alpha clones of `base_handle` (bucket `FADE_BUCKETS` reuses
/// `base_handle` directly), sharing its `base_color_texture` so `fade_decals` swaps materials
/// without touching GPU mesh buffers (#371).
fn build_fade_material_buckets(
    base_handle: Handle<StandardMaterial>,
    materials: &mut Assets<StandardMaterial>,
) -> [Handle<StandardMaterial>; FADE_BUCKET_COUNT] {
    let template = materials.get(&base_handle).cloned();
    let base_srgba = template
        .as_ref()
        .map_or(Srgba::WHITE, |m| m.base_color.to_srgba());
    std::array::from_fn(|bucket| {
        if bucket == FADE_BUCKETS as usize {
            base_handle.clone()
        } else if let Some(mut mat) = template.clone() {
            let scale = bucket as f32 / f32::from(FADE_BUCKETS);
            mat.base_color = Color::Srgba(base_srgba.with_alpha(base_srgba.alpha * scale));
            materials.add(mat)
        } else {
            base_handle.clone()
        }
    })
}

/// Lifts crushed dark-red stock W:ET blood TGAs (`sprites/blood_dot1..5.tga` have mean sRGB red
/// ~6..22, which collapses to ~0.004 linear pitch-black under Bevy PBR) into rich arterial-to-
/// coagulated crimson while preserving internal shade variation and alpha transparency.
fn enhance_blood_decal_rgba(rgba: &mut RgbaImage) {
    let mut opaque_count = 0u32;
    let mut sum_r = 0u64;
    let mut sum_g = 0u64;
    let mut sum_b = 0u64;
    let mut max_r = 0u8;
    for p in rgba.pixels() {
        if p[3] >= 32 {
            opaque_count += 1;
            sum_r += u64::from(p[0]);
            sum_g += u64::from(p[1]);
            sum_b += u64::from(p[2]);
            max_r = max_r.max(p[0]);
        }
    }
    if opaque_count == 0 {
        return;
    }
    let mean_r = sum_r as f32 / opaque_count as f32;
    let mean_g = sum_g as f32 / opaque_count as f32;
    let mean_b = sum_b as f32 / opaque_count as f32;
    // Only lift crushed dark-red stock blood sprites; leave already-calibrated custom art intact.
    if mean_r >= 72.0 || mean_g >= 22.0 || mean_b >= 22.0 {
        return;
    }
    let norm_denom = f32::from(max_r).max(48.0);
    for p in rgba.pixels_mut() {
        if p[3] == 0 {
            continue;
        }
        let r_norm = (f32::from(p[0]) / norm_denom).clamp(0.0, 1.0);
        let a_norm = f32::from(p[3]) / 255.0;
        let r = (36.0 + r_norm.powf(0.82) * 70.0).clamp(0.0, 255.0) as u8;
        let g = (f32::from(p[1]) * 0.25).clamp(0.0, 6.0) as u8;
        let b = (f32::from(p[2]) * 0.25).clamp(0.0, 6.0) as u8;
        let a = (a_norm.powf(0.88) * 255.0).round().clamp(0.0, 255.0) as u8;
        p.0 = [r, g, b, a];
    }
}

/// Converts stock opaque luminance-masked decal textures (e.g. `burn_med_mrk.jpg` and
/// `shadow_foot.jpg`, which stock Q3/W:ET shaders blend via `GL_ZERO GL_ONE_MINUS_SRC_COLOR`)
/// into proper alpha-blended RGBA decals. Alpha-bearing blood decals get their crushed dark-red
/// sRGB values lifted for Bevy's linear PBR pipeline; other alpha-bearing decals are untouched.
pub fn prepare_decal_rgba(rgba: &mut RgbaImage, kind: DecalKind) {
    let has_alpha = rgba.pixels().any(|p| p[3] < 250);
    if has_alpha {
        if kind == DecalKind::Blood {
            enhance_blood_decal_rgba(rgba);
        }
        return;
    }
    let tint: [u8; 3] = match kind {
        DecalKind::BulletHole => [22, 22, 24],
        DecalKind::BulletHoleMetal => [48, 52, 56],
        DecalKind::BulletHoleWood => [34, 24, 16],
        DecalKind::BulletHoleGlass => [200, 210, 220],
        DecalKind::ScorchMark => [14, 12, 10],
        DecalKind::Footprint => [36, 32, 28],
        DecalKind::Blood => [142, 12, 12],
    };
    for pixel in rgba.pixels_mut() {
        let lum = ((u16::from(pixel[0]) * 77
            + u16::from(pixel[1]) * 150
            + u16::from(pixel[2]) * 29)
            >> 8) as u8;
        pixel.0 = [tint[0], tint[1], tint[2], lum];
    }
}

fn blood_hash(mut x: u32) -> f32 {
    x ^= x >> 16;
    x = x.wrapping_mul(0x7feb_352d);
    x ^= x >> 15;
    x = x.wrapping_mul(0x846c_a68b);
    x ^= x >> 16;
    (x & 0x00ff_ffff) as f32 / (1u32 << 24) as f32
}

fn smoothstep(edge0: f32, edge1: f32, x: f32) -> f32 {
    let t = ((x - edge0) / (edge1 - edge0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

fn srgb_u8_to_linear(v: u8) -> f32 {
    let s = f32::from(v) / 255.0;
    if s <= 0.04045 {
        s / 12.92
    } else {
        ((s + 0.055) / 1.055).powf(2.4)
    }
}

fn linear_to_srgb_u8(c: f32) -> u8 {
    let c = c.clamp(0.0, 1.0);
    let s = if c <= 0.003_130_8 {
        c * 12.92
    } else {
        1.055 * c.powf(1.0 / 2.4) - 0.055
    };
    (s.clamp(0.0, 1.0) * 255.0).round() as u8
}

/// Builds a GPU-only sRGB decal [`Image`] with a full alpha-weighted linear-space mipmap chain
/// (preventing dark halos along transparent margins) and 4× anisotropic trilinear filtering (#371).
fn build_decal_image(width: u32, height: u32, level0_srgba: Vec<u8>) -> Image {
    let w = width.max(1);
    let h = height.max(1);
    let expected = (w as usize).saturating_mul(h as usize).saturating_mul(4);
    let levels = crate::render::image_quality::mip_level_count(w, h);
    let total_bytes = crate::render::image_quality::mip_chain_total_bytes(w, h);

    let mut data = Vec::with_capacity(total_bytes);
    if level0_srgba.len() == expected {
        data.extend_from_slice(&level0_srgba);
    } else {
        data.resize(expected, 0);
    }

    // Working buffer in linear RGB + linear alpha for halo-free alpha-weighted mip generation.
    let mut cur_w = w as usize;
    let mut cur_h = h as usize;
    let (pixels, _) = data.as_chunks::<4>();
    let mut cur_lin: Vec<[f32; 4]> = pixels
        .iter()
        .map(|px| {
            [
                srgb_u8_to_linear(px[0]),
                srgb_u8_to_linear(px[1]),
                srgb_u8_to_linear(px[2]),
                f32::from(px[3]) / 255.0,
            ]
        })
        .collect();

    for _ in 1..levels {
        let next_w = (cur_w / 2).max(1);
        let next_h = (cur_h / 2).max(1);
        let max_x = cur_w - 1;
        let max_y = cur_h - 1;
        let mut next_lin = Vec::with_capacity(next_w * next_h);
        for y in 0..next_h {
            let y0 = (y * 2).min(max_y) * cur_w;
            let y1 = (y * 2 + 1).min(max_y) * cur_w;
            for x in 0..next_w {
                let x0 = (x * 2).min(max_x);
                let x1 = (x * 2 + 1).min(max_x);
                let s00 = cur_lin[y0 + x0];
                let s01 = cur_lin[y0 + x1];
                let s10 = cur_lin[y1 + x0];
                let s11 = cur_lin[y1 + x1];
                let sum_a = s00[3] + s01[3] + s10[3] + s11[3];
                let avg_a = sum_a * 0.25;
                let (r, g, b) = if sum_a > 1e-6 {
                    let inv = 1.0 / sum_a;
                    (
                        (s00[0] * s00[3] + s01[0] * s01[3] + s10[0] * s10[3] + s11[0] * s11[3])
                            * inv,
                        (s00[1] * s00[3] + s01[1] * s01[3] + s10[1] * s10[3] + s11[1] * s11[3])
                            * inv,
                        (s00[2] * s00[3] + s01[2] * s01[3] + s10[2] * s10[3] + s11[2] * s11[3])
                            * inv,
                    )
                } else {
                    (0.0, 0.0, 0.0)
                };
                next_lin.push([r, g, b, avg_a]);
                data.extend_from_slice(&[
                    linear_to_srgb_u8(r),
                    linear_to_srgb_u8(g),
                    linear_to_srgb_u8(b),
                    (avg_a.clamp(0.0, 1.0) * 255.0).round() as u8,
                ]);
            }
        }
        cur_lin = next_lin;
        cur_w = next_w;
        cur_h = next_h;
    }

    let mut image = Image::new_uninit(
        Extent3d {
            width: w,
            height: h,
            depth_or_array_layers: 1,
        },
        TextureDimension::D2,
        TextureFormat::Rgba8UnormSrgb,
        // GPU-only: decal textures are never read back on the CPU after upload.
        RenderAssetUsages::RENDER_WORLD,
    );
    image.texture_descriptor.mip_level_count = levels;
    image.data = Some(data);
    image.sampler = ImageSampler::Descriptor(ImageSamplerDescriptor {
        address_mode_u: ImageAddressMode::ClampToEdge,
        address_mode_v: ImageAddressMode::ClampToEdge,
        address_mode_w: ImageAddressMode::ClampToEdge,
        mag_filter: ImageFilterMode::Linear,
        min_filter: ImageFilterMode::Linear,
        mipmap_filter: ImageFilterMode::Linear,
        anisotropy_clamp: 4,
        ..default()
    });
    image
}

/// Builds a crisp `128x128` organic procedural blood splatter decal for `variant` (`0..4`):
/// multi-lobe impact pool, radiating streaks/tendrils, elongated satellite droplets, rich
/// arterial-to-coagulated internal shading, and clean transparent margins.
#[must_use]
pub fn procedural_blood_decal_image(variant: usize) -> Image {
    const SIZE: u32 = 128;
    let v = (variant % PROCEDURAL_BLOOD_VARIANTS) as u32;
    let seed_base = v.wrapping_mul(977).wrapping_add(131);

    // 3 overlapping off-center lobes forming the irregular impact pool.
    let lobes: [(f32, f32, f32, f32, f32); 3] = std::array::from_fn(|i| {
        let s = seed_base + (i as u32) * 19;
        let ang = blood_hash(s) * std::f32::consts::TAU;
        let dist = if i == 0 {
            0.04
        } else {
            0.08 + blood_hash(s + 1) * 0.14
        };
        let rx = if i == 0 {
            0.34 + blood_hash(s + 2) * 0.08
        } else {
            0.18 + blood_hash(s + 2) * 0.12
        };
        let ry = rx * (0.72 + blood_hash(s + 3) * 0.42);
        (ang.cos() * dist, ang.sin() * dist, rx, ry, ang)
    });

    // 8 radiating spatter tendrils tapering outward from the central pool.
    let tendrils: [(f32, f32, f32); 8] = std::array::from_fn(|i| {
        let s = seed_base + 100 + (i as u32) * 23;
        let base_ang = (i as f32 / 8.0) * std::f32::consts::TAU;
        let ang = base_ang + (blood_hash(s) - 0.5) * 0.52;
        let len = 0.46 + blood_hash(s + 1) * 0.34;
        let width = 0.032 + blood_hash(s + 2) * 0.036;
        (ang, len, width)
    });

    // 18 elongated satellite micro-droplets scattered around the impact periphery.
    let droplets: [(f32, f32, f32, f32, f32); 18] = std::array::from_fn(|i| {
        let s = seed_base + 300 + (i as u32) * 31;
        let ang = blood_hash(s) * std::f32::consts::TAU;
        let dist = 0.42 + blood_hash(s + 1) * 0.42;
        let r_minor = 0.018 + blood_hash(s + 2) * 0.038;
        let r_major = r_minor * (1.25 + blood_hash(s + 3) * 1.15);
        (ang.cos() * dist, ang.sin() * dist, r_major, r_minor, ang)
    });

    let p1 = blood_hash(seed_base + 7) * std::f32::consts::TAU;
    let p2 = blood_hash(seed_base + 11) * std::f32::consts::TAU;
    let p3 = blood_hash(seed_base + 13) * std::f32::consts::TAU;

    let mut data = Vec::with_capacity((SIZE * SIZE * 4) as usize);
    for y in 0..SIZE {
        for x in 0..SIZE {
            let dx = (x as f32 + 0.5) / SIZE as f32 * 2.0 - 1.0;
            let dy = (y as f32 + 0.5) / SIZE as f32 * 2.0 - 1.0;
            let r = (dx * dx + dy * dy).sqrt();
            if r > 0.94 {
                data.extend_from_slice(&[0, 0, 0, 0]);
                continue;
            }
            let angle = dy.atan2(dx);

            // Multi-harmonic edge irregularity so the pool never looks geometric.
            let warp = 0.09 * (angle * 3.0 + p1).sin()
                + 0.06 * (angle * 5.0 + p2).cos()
                + 0.04 * (angle * 9.0 + p3).sin()
                + 0.025 * (angle * 15.0 + p1 * 1.7).cos();

            // Distance field to main multi-lobe pool (negative inside, 0 at boundary).
            let mut pool_d = 10.0_f32;
            for &(cx, cy, rx, ry, rot) in &lobes {
                let (s, c) = rot.sin_cos();
                let lx = (dx - cx) * c + (dy - cy) * s;
                let ly = -(dx - cx) * s + (dy - cy) * c;
                let d = ((lx / rx).powi(2) + (ly / ry).powi(2)).sqrt() - 1.0 + warp;
                pool_d = pool_d.min(d);
            }

            // Radiating splatter streaks/tendrils.
            let mut tendril_mask = 0.0_f32;
            for &(ang, len, width) in &tendrils {
                let (s, c) = ang.sin_cos();
                let along = dx * c + dy * s;
                let perp = (-dx * s + dy * c).abs();
                if along > 0.10 && along < len {
                    let t = (along - 0.10) / (len - 0.10);
                    // Taper toward the tip with a slight bulbous droplet bead at the end.
                    let tip_bead =
                        1.0 + 0.35 * smoothstep(0.72, 0.92, t) * (1.0 - smoothstep(0.92, 1.0, t));
                    let half_w = width * (1.0 - 0.72 * t) * tip_bead;
                    let tip_fade = 1.0 - smoothstep(len - 0.045, len, along);
                    let edge = 1.0 - smoothstep(half_w * 0.55, half_w + 0.015, perp);
                    tendril_mask = tendril_mask.max(edge * tip_fade);
                }
            }

            // Satellite droplets elongated radially along impact trajectory.
            let mut drop_mask = 0.0_f32;
            for &(cx, cy, rmaj, rmin, ang) in &droplets {
                let (s, c) = ang.sin_cos();
                let lx = (dx - cx) * c + (dy - cy) * s;
                let ly = -(dx - cx) * s + (dy - cy) * c;
                let d = ((lx / rmaj).powi(2) + (ly / rmin).powi(2)).sqrt();
                if d < 1.25 {
                    let m = 1.0 - smoothstep(0.72, 1.08, d);
                    drop_mask = drop_mask.max(m);
                }
            }

            let pool_mask = 1.0 - smoothstep(-0.06, 0.05, pool_d);
            let outer_fade = 1.0 - smoothstep(0.84, 0.94, r);
            let coverage = pool_mask.max(tendril_mask * 0.95).max(drop_mask * 0.92) * outer_fade;

            if coverage <= 0.01 {
                data.extend_from_slice(&[0, 0, 0, 0]);
                continue;
            }

            // Organic liquid shading: dark coagulated core, rich wet arterial mid-body, slightly
            // brighter wet meniscus rim and satellite droplets, subtle internal mottling.
            let mottle = 0.5
                + 0.25 * (dx * 13.0 + p1).sin() * (dy * 11.0 + p2).cos()
                + 0.25 * ((dx + dy) * 19.0 + p3).sin();
            let core_depth = (1.0 - smoothstep(0.0, 0.48, r)) * pool_mask;
            let rim_factor = (1.0 - core_depth).clamp(0.0, 1.0);
            let red = (64.0 + rim_factor * 84.0 + drop_mask * 18.0 + (mottle - 0.5) * 20.0)
                .clamp(42.0, 182.0) as u8;
            let green = (4.0 + rim_factor * 9.0 + drop_mask * 4.0).clamp(2.0, 22.0) as u8;
            let blue = (5.0 + rim_factor * 7.0 + drop_mask * 3.0).clamp(3.0, 18.0) as u8;
            let alpha = (coverage * (232.0 + core_depth * 18.0)).clamp(0.0, 248.0) as u8;
            data.extend_from_slice(&[red, green, blue, alpha]);
        }
    }

    build_decal_image(SIZE, SIZE, data)
}

/// Builds a crisp `128x128` production-grade procedural fallback texture for `kind` so decals
/// never render as flat blocks or low-res `32x32` placeholders when VFS art is absent (#332).
#[must_use]
pub fn procedural_decal_image(kind: DecalKind) -> Image {
    if kind == DecalKind::Blood {
        return procedural_blood_decal_image(0);
    }
    const SIZE: u32 = 128;
    let mut data = Vec::with_capacity((SIZE * SIZE * 4) as usize);
    for y in 0..SIZE {
        for x in 0..SIZE {
            let dx = (x as f32 + 0.5) / SIZE as f32 * 2.0 - 1.0;
            let dy = (y as f32 + 0.5) / SIZE as f32 * 2.0 - 1.0;
            let r = (dx * dx + dy * dy).sqrt();
            let angle = dy.atan2(dx);
            let grit =
                0.5 + 0.25 * (dx * 27.0 + dy * 13.0).sin() + 0.25 * (dx * 19.0 - dy * 31.0).cos();
            let px = match kind {
                DecalKind::BulletHole => {
                    let jitter = 0.08 * (angle * 7.0).sin()
                        + 0.05 * (angle * 13.0 + 0.6).cos()
                        + 0.03 * (angle * 21.0 - 0.4).sin();
                    let eff_r = r + jitter;
                    let cracks = (angle * 6.0 + 0.4 * r).cos().abs().powf(18.0)
                        * (1.0 - smoothstep(0.32, 0.90, r));
                    let pit = 1.0 - smoothstep(0.24, 0.40, eff_r);
                    let spall = (1.0 - smoothstep(0.38, 0.82, eff_r)) * (0.78 + 0.22 * grit);
                    let alpha =
                        (pit.max(spall * 0.88).max(cracks * 0.72) * 244.0).clamp(0.0, 248.0) as u8;
                    if alpha <= 2 {
                        [0, 0, 0, 0]
                    } else {
                        let tone = 16.0 + (1.0 - pit) * (46.0 + grit * 26.0) - cracks * 20.0;
                        let v = tone.clamp(10.0, 108.0) as u8;
                        [v, v.saturating_sub(2), v.saturating_sub(5), alpha]
                    }
                }
                DecalKind::BulletHoleWood => {
                    // Elongated splintered wood-grain tear along horizontal fibers.
                    let grain = (dy * 34.0 + 0.9 * (dx * 6.0).sin()).sin() * 0.5 + 0.5;
                    let stretched = ((dx * 0.85).powi(2) + (dy * 1.35).powi(2)).sqrt();
                    let jitter = 0.09 * (angle * 9.0).sin() + 0.04 * grain;
                    let eff_r = stretched + jitter;
                    let pit = 1.0 - smoothstep(0.22, 0.36, eff_r);
                    let tear = (1.0 - smoothstep(0.34, 0.86, eff_r)) * (0.7 + 0.3 * grain);
                    let alpha = (pit.max(tear * 0.9) * 242.0).clamp(0.0, 246.0) as u8;
                    if alpha <= 2 {
                        [0, 0, 0, 0]
                    } else {
                        let base = 1.0 - pit;
                        let r_c = (18.0 + base * (56.0 + grain * 24.0)).clamp(12.0, 110.0) as u8;
                        let g_c = (12.0 + base * (36.0 + grain * 18.0)).clamp(8.0, 78.0) as u8;
                        let b_c = (8.0 + base * (20.0 + grain * 10.0)).clamp(6.0, 48.0) as u8;
                        [r_c, g_c, b_c, alpha]
                    }
                }
                DecalKind::BulletHoleMetal => {
                    let jitter = 0.05 * (angle * 9.0).cos() + 0.03 * (angle * 17.0 + 0.5).sin();
                    let eff_r = r + jitter;
                    let hole = 1.0 - smoothstep(0.26, 0.36, eff_r);
                    let burr =
                        smoothstep(0.30, 0.42, eff_r) * (1.0 - smoothstep(0.46, 0.66, eff_r));
                    let halo = (1.0 - smoothstep(0.56, 0.86, eff_r)) * 0.55;
                    let alpha = (hole.max(burr * 0.95).max(halo) * 246.0).clamp(0.0, 248.0) as u8;
                    if alpha <= 2 {
                        [0, 0, 0, 0]
                    } else {
                        let sheen = burr * (132.0 + grit * 44.0);
                        let dark = 14.0 + (1.0 - hole) * 26.0;
                        let r_c = (dark + sheen * 0.96).clamp(10.0, 210.0) as u8;
                        let g_c = (dark + sheen * 1.00).clamp(10.0, 216.0) as u8;
                        let b_c = (dark + 4.0 + sheen * 1.06).clamp(12.0, 226.0) as u8;
                        [r_c, g_c, b_c, alpha]
                    }
                }
                DecalKind::BulletHoleGlass => {
                    let radial = (angle * 7.0 + 0.25 * (r * 9.0).sin())
                        .cos()
                        .abs()
                        .powf(28.0)
                        * (1.0 - smoothstep(0.18, 0.94, r));
                    let web_ring = ((r * 15.0 + 0.6 * (angle * 7.0).sin()).sin().abs()).powf(18.0)
                        * smoothstep(0.18, 0.26, r)
                        * (1.0 - smoothstep(0.55, 0.82, r));
                    let core = 1.0 - smoothstep(0.12, 0.20, r);
                    let frost = (1.0 - smoothstep(0.16, 0.34, r)) * 0.65;
                    let crack_m = radial.max(web_ring * 0.72);
                    let alpha =
                        (core.max(crack_m * 0.92).max(frost) * 238.0).clamp(0.0, 244.0) as u8;
                    if alpha <= 2 {
                        [0, 0, 0, 0]
                    } else if core > 0.6 {
                        [18, 22, 26, alpha]
                    } else {
                        [218, 228, 238, alpha]
                    }
                }
                DecalKind::ScorchMark => {
                    let wobble = 0.08 * (angle * 5.0).sin()
                        + 0.05 * (angle * 11.0 - 0.7).cos()
                        + 0.03 * (angle * 19.0).sin();
                    let streaks = 0.82 + 0.18 * (angle * 12.0 + 0.4).sin().abs();
                    let eff_r = (r + wobble).clamp(0.0, 1.0);
                    let core = (1.0 - eff_r * eff_r).max(0.0).powf(2.1) * streaks;
                    let alpha = (core * (0.86 + 0.14 * grit) * 232.0).clamp(0.0, 238.0) as u8;
                    if alpha <= 2 {
                        [0, 0, 0, 0]
                    } else {
                        let ash = (12.0 + (1.0 - core) * 18.0 + grit * 8.0).clamp(8.0, 42.0) as u8;
                        [ash, ash.saturating_sub(2), ash.saturating_sub(4), alpha]
                    }
                }
                DecalKind::Footprint => {
                    // Detailed combat-boot sole + heel silhouette with tread lugs.
                    let heel = ((dx * 2.35).powi(2) + ((dy + 0.44) * 3.1).powi(2)).sqrt();
                    let sole = ((dx * 1.95).powi(2) + ((dy - 0.24) * 2.15).powi(2)).sqrt();
                    let d = heel.min(sole);
                    if d > 0.96 {
                        [0, 0, 0, 0]
                    } else {
                        let edge = 1.0 - smoothstep(0.68, 0.96, d);
                        let tread = 0.72 + 0.28 * ((dy * 26.0).sin() * 0.5 + 0.5);
                        let a = (edge * tread * 168.0).clamp(0.0, 178.0) as u8;
                        [38, 33, 28, a]
                    }
                }
                DecalKind::Blood => unreachable!("handled by procedural_blood_decal_image"),
            };
            data.extend_from_slice(&px);
        }
    }
    build_decal_image(SIZE, SIZE, data)
}

/// Maximum accepted width or height for untrusted VFS decal images (#360).
const MAX_DECAL_IMAGE_DIM: u32 = 4096;

fn validate_decal_image_dims(width: u32, height: u32, byte_len: usize) -> bool {
    if width == 0 || height == 0 || width > MAX_DECAL_IMAGE_DIM || height > MAX_DECAL_IMAGE_DIM {
        return false;
    }
    (width as usize)
        .checked_mul(height as usize)
        .and_then(|n| n.checked_mul(4))
        == Some(byte_len)
}

fn load_vfs_image_candidate(
    candidate: &str,
    kind: DecalKind,
    vfs: &MapVfsResource,
    images: &mut Assets<Image>,
) -> Option<Handle<Image>> {
    let resolved = resolve_image_path(candidate, |p| vfs.vfs.exists(p))?;
    let bytes = vfs.vfs.read_bytes(&resolved).ok()?;
    let mut rgba = decode_rgba(&bytes, &resolved)?;
    let (width, height) = rgba.dimensions();
    if !validate_decal_image_dims(width, height, rgba.as_raw().len()) {
        return None;
    }
    prepare_decal_rgba(&mut rgba, kind);
    let raw = rgba.into_raw();
    if !validate_decal_image_dims(width, height, raw.len()) {
        return None;
    }
    Some(images.add(build_decal_image(width, height, raw)))
}

fn load_vfs_decal_texture(
    kind: DecalKind,
    vfs: &MapVfsResource,
    images: &mut Assets<Image>,
) -> Option<Handle<Image>> {
    for candidate in kind.vfs_candidates() {
        if let Some(handle) = load_vfs_image_candidate(candidate, kind, vfs, images) {
            return Some(handle);
        }
    }
    None
}

fn build_blood_material_from_texture(
    texture: Option<Handle<Image>>,
    materials: &mut Assets<StandardMaterial>,
) -> Handle<StandardMaterial> {
    materials.add(StandardMaterial {
        base_color: Color::srgba(1.0, 1.0, 1.0, 0.94),
        base_color_texture: texture,
        // Matte dark crimson matching stock W:ET blood marks; glossy specular highlights on red
        // albedo read as shiny pink under directional/ambient PBR lighting.
        perceptual_roughness: 0.92,
        metallic: 0.0,
        reflectance: 0.08,
        alpha_mode: AlphaMode::Blend,
        ..default()
    })
}

fn build_blood_decal_materials(
    vfs: Option<&MapVfsResource>,
    images: Option<&mut Assets<Image>>,
    materials: &mut Assets<StandardMaterial>,
) -> Vec<Handle<StandardMaterial>> {
    let Some(imgs) = images else {
        return vec![build_blood_material_from_texture(None, materials)];
    };
    let mut out = Vec::new();
    if let Some(vfs) = vfs {
        for candidate in BLOOD_VFS_VARIANTS {
            if let Some(tex) = load_vfs_image_candidate(candidate, DecalKind::Blood, vfs, imgs) {
                out.push(build_blood_material_from_texture(Some(tex), materials));
            }
        }
        if out.is_empty() {
            for candidate in BLOOD_VFS_FALLBACK_VARIANTS {
                if let Some(tex) = load_vfs_image_candidate(candidate, DecalKind::Blood, vfs, imgs)
                {
                    out.push(build_blood_material_from_texture(Some(tex), materials));
                }
            }
        }
    }
    if out.is_empty() {
        for variant in 0..PROCEDURAL_BLOOD_VARIANTS {
            let tex = imgs.add(procedural_blood_decal_image(variant));
            out.push(build_blood_material_from_texture(Some(tex), materials));
        }
    }
    out
}

fn build_decal_material(
    kind: DecalKind,
    vfs: Option<&MapVfsResource>,
    images: Option<&mut Assets<Image>>,
    materials: &mut Assets<StandardMaterial>,
) -> Handle<StandardMaterial> {
    if kind == DecalKind::Blood {
        let tex = images.map(|imgs| {
            vfs.and_then(|v| load_vfs_decal_texture(kind, v, imgs))
                .unwrap_or_else(|| imgs.add(procedural_blood_decal_image(0)))
        });
        return build_blood_material_from_texture(tex, materials);
    }
    let texture = images.map(|imgs| {
        vfs.and_then(|v| load_vfs_decal_texture(kind, v, imgs))
            .unwrap_or_else(|| imgs.add(procedural_decal_image(kind)))
    });
    let (base_color, perceptual_roughness, metallic) = match kind {
        DecalKind::BulletHole | DecalKind::BulletHoleWood => {
            (Color::srgba(1.0, 1.0, 1.0, 0.94), 0.95, 0.0)
        }
        DecalKind::BulletHoleMetal => (Color::srgba(1.0, 1.0, 1.0, 0.95), 0.45, 0.65),
        DecalKind::BulletHoleGlass => (Color::srgba(1.0, 1.0, 1.0, 0.9), 0.1, 0.0),
        DecalKind::ScorchMark => (Color::srgba(1.0, 1.0, 1.0, 0.90), 0.98, 0.0),
        DecalKind::Footprint => (Color::srgba(1.0, 1.0, 1.0, 0.62), 0.90, 0.0),
        DecalKind::Blood => unreachable!(),
    };
    materials.add(StandardMaterial {
        base_color,
        base_color_texture: texture,
        perceptual_roughness,
        metallic,
        alpha_mode: AlphaMode::Blend,
        ..default()
    })
}

/// Computes a surface-offset, normal-aligned [`Transform`] for a unit `+Y` decal quad so it
/// sits cleanly above the BSP face and never z-fights.
#[must_use]
pub fn compute_decal_transform(
    pos: Vec3,
    normal: Vec3,
    radius: f32,
    slot_index: usize,
) -> Transform {
    let n = normal.normalize_or(Vec3::Y);
    let offset = DECAL_SURFACE_OFFSET + ((slot_index % 16) as f32) * DECAL_SLOT_STAGGER;
    let base_rot = Quat::from_rotation_arc(Vec3::Y, n);
    // Deterministic in-plane twist derived from slot index so repeated decals look natural.
    let twist = ((slot_index as f32) * 2.399_963_1) % std::f32::consts::TAU;
    let rotation = Quat::from_axis_angle(n, twist) * base_rot;
    let diameter = (radius.max(0.5)) * 2.0;

    Transform {
        translation: pos + n * offset,
        rotation,
        scale: Vec3::new(diameter, 1.0, diameter),
    }
}

/// Despawns every active and idle pooled decal entity tracked by `pool` and resets the ring buffer.
pub fn clear_decal_pool(commands: &mut Commands, pool: &mut DecalPool) {
    for slot in pool.clear() {
        if let Some(entity) = slot.entity {
            commands.entity(entity).try_despawn();
        }
    }
    for entity in pool.take_free_entities() {
        commands.entity(entity).try_despawn();
    }
}

/// Startup system creating the shared decal quad mesh and cached textured decal materials.
pub fn init_decal_assets(
    mut commands: Commands,
    mut meshes: ResMut<Assets<Mesh>>,
    mut materials: ResMut<Assets<StandardMaterial>>,
    mut images: Option<ResMut<Assets<Image>>>,
    vfs: Option<Res<MapVfsResource>>,
) {
    let quad_mesh = meshes.add(Plane3d::new(Vec3::Y, Vec2::splat(0.5)));
    let vfs_ref = vfs.as_deref();
    let vfs_source = vfs_ref.map(|v| Arc::as_ptr(&v.vfs) as usize);

    let blood_variants =
        build_blood_decal_materials(vfs_ref, images.as_deref_mut(), &mut materials);
    let blood_fade_variants: Vec<_> = blood_variants
        .iter()
        .map(|h| build_fade_material_buckets(h.clone(), &mut materials))
        .collect();
    let blood_mat = blood_variants[0].clone();
    let blood_primary_fade = blood_fade_variants[0].clone();

    let mut cached_materials = HashMap::with_capacity(DecalKind::ALL.len());
    let mut cached_fade_materials = HashMap::with_capacity(DecalKind::ALL.len());
    for kind in DecalKind::ALL {
        let (mat, fade_buckets) = if kind == DecalKind::Blood {
            (blood_mat.clone(), blood_primary_fade.clone())
        } else {
            let mat = build_decal_material(kind, vfs_ref, images.as_deref_mut(), &mut materials);
            let buckets = build_fade_material_buckets(mat.clone(), &mut materials);
            (mat, buckets)
        };
        cached_materials.insert(kind, mat);
        cached_fade_materials.insert(kind, fade_buckets);
    }

    let bullet_hole_mat = cached_materials[&DecalKind::BulletHole].clone();
    let bullet_hole_metal_mat = cached_materials[&DecalKind::BulletHoleMetal].clone();
    let scorch_mark_mat = cached_materials[&DecalKind::ScorchMark].clone();
    let footprint_mat = cached_materials[&DecalKind::Footprint].clone();

    commands.insert_resource(DecalAssets {
        quad_mesh,
        bullet_hole_mat,
        bullet_hole_metal_mat,
        scorch_mark_mat,
        footprint_mat,
        blood_mat,
        blood_variants,
        blood_fade_variants,
        vfs_source,
        cached_materials,
        cached_fade_materials,
    });
}

/// Spawns oriented, surface-offset decal quads and reuses pooled entities in place when
/// [`DecalPool`] wraps or recycles expired slots.
///
/// Every decal is spawned with its full component set ([`PvsCluster`] included) and pooled
/// reuse only overwrites those components in place, so the decal archetype never changes after
/// spawn — including entities spawned earlier in the same frame whose spawn commands have not
/// been applied yet (#215).
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
pub fn handle_spawn_decal_events(
    mut commands: Commands,
    time: Res<Time>,
    mut events: MessageReader<SpawnDecalEvent>,
    mut pool: ResMut<DecalPool>,
    mut assets: Option<ResMut<DecalAssets>>,
    vfs: Option<Res<MapVfsResource>>,
    mut images: Option<ResMut<Assets<Image>>>,
    mut materials: Option<ResMut<Assets<StandardMaterial>>>,
    gore: Option<Res<GoreSettings>>,
    loaded_map: Option<Res<LoadedMapAssets>>,
    mut meshes: Option<ResMut<Assets<Mesh>>>,
    mut patches: Local<PatchCache>,
    mut decals: Query<(
        &mut Transform,
        &mut Visibility,
        &mut MeshMaterial3d<StandardMaterial>,
        &mut PvsCluster,
        &mut PooledDecal,
        &mut Mesh3d,
        &mut bevy::camera::primitives::Aabb,
    )>,
) {
    let Some(assets) = assets.as_deref_mut() else {
        events.clear();
        return;
    };
    if let (Some(imgs), Some(mats)) = (images.as_deref_mut(), materials.as_deref_mut()) {
        assets.sync_vfs(vfs.as_deref(), imgs, mats);
    }
    let gore = gore.map(|g| *g).unwrap_or_default();
    let now = time.elapsed_secs_f64();
    let bsp = loaded_map.as_deref().and_then(|m| m.bsp.as_deref());
    // Decals spawned during this run: their spawn commands are still deferred, so the query
    // cannot see them yet; same-frame reuse overwrites their (identical) components instead.
    let mut spawned_this_run: Vec<Entity> = Vec::new();

    for event in events.read() {
        if !event.pos.is_finite()
            || !event.normal.is_finite()
            || !event.radius.is_finite()
            || event.radius <= 0.0
            || event.rotation.is_some_and(|r| !r.is_finite())
        {
            continue;
        }
        let Some(lifetime) = gore.decal_lifetime_secs(event.kind) else {
            continue;
        };
        let slot_index = pool.write_cursor();
        let mat = assets.material_for_slot(event.kind, slot_index);
        // World-space projected mark mesh (identity transform) with exact bounds, or the shared
        // unit quad when no mesh storage exists (headless tests without `Assets<Mesh>`).
        let (transform, mesh, aabb) = match meshes.as_deref_mut() {
            Some(meshes) => {
                let fragments = project_decal(bsp, &mut patches, event, slot_index);
                let (decal_mesh, aabb) = build_decal_mesh_with_aabb(&fragments, slot_index);
                (
                    Transform::IDENTITY,
                    MeshSlot::Fresh(meshes, Box::new(decal_mesh)),
                    aabb,
                )
            }
            None => (
                compute_decal_transform(event.pos, event.normal, event.radius, slot_index),
                MeshSlot::Shared(assets.quad_mesh.clone()),
                bevy::camera::primitives::Aabb::from_min_max(Vec3::splat(-1.0), Vec3::splat(1.0)),
            ),
        };
        // Cluster `-1` (no BSP loaded) is always PVS-visible, matching an unculled decal while
        // keeping the component (and therefore the archetype) stable.
        let cluster = bsp.map_or(-1, |map| {
            map.point_cluster(bevy_to_et_pos(
                event.pos + event.normal.normalize_or(Vec3::Y),
            ))
        });
        let pvs = PvsCluster::single(cluster);

        let reuse_candidate = pool
            .get(slot_index)
            .and_then(|s| s.entity)
            .or_else(|| pool.pop_free_entity());

        let entity = match reuse_candidate {
            Some(reused) => {
                if let Ok((
                    mut tf,
                    mut vis,
                    mut mat_handle,
                    mut existing_pvs,
                    mut state,
                    mut m,
                    mut existing_aabb,
                )) = decals.get_mut(reused)
                {
                    // Rewrite the pooled entity's own mesh asset in place.
                    let handle = mesh.into_handle_reusing(&m.0, &assets.quad_mesh);
                    if m.0 != handle {
                        m.0 = handle;
                    }
                    *tf = transform;
                    *existing_aabb = aabb;
                    vis.set_if_neq(Visibility::Inherited);
                    if mat_handle.0 != mat {
                        mat_handle.0 = mat;
                    }
                    // Always written so change detection flags the recycled decal for
                    // `Changed<PvsCluster>`-driven PVS updates; never removed/re-inserted.
                    *existing_pvs = pvs;
                    state.set_if_neq(PooledDecal { active: true });
                    reused
                } else if spawned_this_run.contains(&reused) {
                    commands.entity(reused).insert((
                        Mesh3d(mesh.into_handle()),
                        MeshMaterial3d(mat),
                        transform,
                        aabb,
                        Visibility::Inherited,
                        pvs,
                        PooledDecal { active: true },
                    ));
                    reused
                } else {
                    commands.entity(reused).try_despawn();
                    let fresh = spawn_decal_entity(
                        &mut commands,
                        mesh.into_handle(),
                        mat,
                        transform,
                        pvs,
                        aabb,
                    );
                    spawned_this_run.push(fresh);
                    fresh
                }
            }
            None => {
                let fresh = spawn_decal_entity(
                    &mut commands,
                    mesh.into_handle(),
                    mat,
                    transform,
                    pvs,
                    aabb,
                );
                spawned_this_run.push(fresh);
                fresh
            }
        };

        let (pushed, evicted) = pool.push_with_expiry(
            event.pos,
            event.normal,
            event.radius,
            event.kind,
            Some(entity),
            Some(now + f64::from(lifetime)),
        );
        pool.set_fade_start(
            pushed,
            now + f64::from(lifetime - decal_fade_window_secs(lifetime)),
        );
        if let Some(old) = evicted
            && let Some(old_entity) = old.entity
            && old_entity != entity
        {
            if let Ok((_, mut vis, _, _, mut state, _, _)) = decals.get_mut(old_entity) {
                vis.set_if_neq(Visibility::Hidden);
                state.set_if_neq(PooledDecal { active: false });
                pool.push_free_entity(old_entity);
            } else if spawned_this_run.contains(&old_entity) {
                commands
                    .entity(old_entity)
                    .insert((Visibility::Hidden, PooledDecal { active: false }));
                pool.push_free_entity(old_entity);
            } else {
                commands.entity(old_entity).try_despawn();
            }
        }
    }
}

/// Spawns a decal with its complete, archetype-stable component set. Uses a conservative
/// world-space [`Aabb`] (updated on pooled reuse) so off-screen decals are frustum-culled and
/// `NotShadowReceiver` so decals don't redundantly sample 3-cascade CSM shadows.
fn spawn_decal_entity(
    commands: &mut Commands,
    mesh: Handle<Mesh>,
    mat: Handle<StandardMaterial>,
    transform: Transform,
    pvs: PvsCluster,
    aabb: bevy::camera::primitives::Aabb,
) -> Entity {
    commands
        .spawn((
            Mesh3d(mesh),
            MeshMaterial3d(mat),
            transform,
            Visibility::Inherited,
            NotShadowCaster,
            bevy::light::NotShadowReceiver,
            aabb,
            bevy::camera::visibility::NoAutoAabb,
            pvs,
            PooledDecal { active: true },
        ))
        .id()
}

/// Mesh destination for one decal: a freshly built world-space mark, or the shared quad.
enum MeshSlot<'a> {
    Fresh(&'a mut Assets<Mesh>, Box<Mesh>),
    Shared(Handle<Mesh>),
}

impl MeshSlot<'_> {
    /// Stores the mesh as a new asset.
    fn into_handle(self) -> Handle<Mesh> {
        match self {
            Self::Fresh(meshes, mesh) => meshes.add(*mesh),
            Self::Shared(handle) => handle,
        }
    }

    /// Overwrites `current` in place unless it is the shared quad (then adds a new asset).
    fn into_handle_reusing(self, current: &Handle<Mesh>, shared: &Handle<Mesh>) -> Handle<Mesh> {
        match self {
            Self::Fresh(meshes, mesh) if current != shared => {
                if meshes.insert(current, *mesh).is_ok() {
                    current.clone()
                } else {
                    meshes.add(Mesh::from(Plane3d::default()))
                }
            }
            other => other.into_handle(),
        }
    }
}

/// Projects `event` onto the BSP (`R_ProjectDecal`), falling back to a flat quad.
fn project_decal(
    bsp: Option<&etgold_bsp::BspMap>,
    patches: &mut PatchCache,
    event: &SpawnDecalEvent,
    slot_index: usize,
) -> MarkFragments {
    // `CG_ImpactMark` spins marks randomly; footprints keep the player's heading.
    let rotation = event
        .rotation
        .unwrap_or(((slot_index as f32) * 2.399_963_1) % std::f32::consts::TAU);
    let Some(projector) = MarkProjector::new(
        bevy_to_et_pos(event.pos),
        bevy_to_et_pos(event.normal),
        event.radius,
        rotation,
    ) else {
        return MarkFragments::default();
    };
    bsp.map(|map| project_mark(map, patches, &projector))
        .filter(|f| !f.is_empty())
        .unwrap_or_else(|| flat_mark(&projector))
}

/// Bevy mesh and exact world-space [`bevy::camera::primitives::Aabb`] for a projected mark:
/// lifted off the surface (z-fight offset + per-slot stagger), counter-clockwise towards the
/// viewer, uploaded GPU-only (`RenderAssetUsages::RENDER_WORLD`, `#371`).
#[must_use]
pub fn build_decal_mesh_with_aabb(
    fragments: &MarkFragments,
    slot_index: usize,
) -> (Mesh, bevy::camera::primitives::Aabb) {
    let offset = DECAL_SURFACE_OFFSET + ((slot_index % 16) as f32) * DECAL_SLOT_STAGGER;
    let positions: Vec<[f32; 3]> = fragments
        .positions
        .iter()
        .zip(&fragments.normals)
        .map(|(p, n)| et_pos_to_bevy(*p + *n * offset).to_array())
        .collect();
    let aabb = if positions.is_empty() {
        bevy::camera::primitives::Aabb::default()
    } else {
        let mut min = Vec3::splat(f32::INFINITY);
        let mut max = Vec3::splat(f32::NEG_INFINITY);
        for &p in &positions {
            let v = Vec3::from_array(p);
            min = min.min(v);
            max = max.max(v);
        }
        bevy::camera::primitives::Aabb::from_min_max(min, max)
    };
    let normals: Vec<[f32; 3]> = fragments
        .normals
        .iter()
        .map(|n| et_dir_to_bevy(*n).to_array())
        .collect();
    let uvs: Vec<[f32; 2]> = fragments.uvs.iter().map(|uv| uv.to_array()).collect();
    let mut indices = fragments.indices.clone();
    for tri in indices.as_chunks_mut::<3>().0 {
        let [a, b, c] = [tri[0], tri[1], tri[2]].map(|i| Vec3::from_array(positions[i as usize]));
        let n = Vec3::from_array(normals[tri[0] as usize]);
        if (b - a).cross(c - a).dot(n) < 0.0 {
            tri.swap(1, 2);
        }
    }
    let mesh = Mesh::new(
        PrimitiveTopology::TriangleList,
        RenderAssetUsages::RENDER_WORLD,
    )
    .with_inserted_attribute(Mesh::ATTRIBUTE_POSITION, positions)
    .with_inserted_attribute(Mesh::ATTRIBUTE_NORMAL, normals)
    .with_inserted_attribute(Mesh::ATTRIBUTE_UV_0, uvs)
    .with_inserted_indices(Indices::U32(indices));
    (mesh, aabb)
}

/// Bevy mesh for a projected mark (delegates to [`build_decal_mesh_with_aabb`]).
#[must_use]
pub fn build_decal_mesh(fragments: &MarkFragments, slot_index: usize) -> Mesh {
    build_decal_mesh_with_aabb(fragments, slot_index).0
}

/// `Update`: fades marks out over the final 1/16 of their lifetime (`R_ProjectDecal`
/// `fadeTime = lifeTime >> 4`) by swapping cached quantized-alpha materials instead of mutating
/// decal meshes on the CPU (`#371`).
pub fn fade_decals(
    time: Res<Time>,
    mut pool: ResMut<DecalPool>,
    mut decal_materials: Query<&mut MeshMaterial3d<StandardMaterial>, With<PooledDecal>>,
    assets: Option<Res<DecalAssets>>,
) {
    let Some(assets) = assets else {
        return;
    };
    if pool.is_empty() {
        return;
    }
    let now = time.elapsed_secs_f64();
    for (slot_index, slot) in pool.slots_enumerated_mut() {
        let (Some(fade_start), Some(expires), Some(entity)) =
            (slot.fade_start_secs, slot.expires_at_secs, slot.entity)
        else {
            continue;
        };
        if now <= fade_start {
            continue;
        }
        let alpha = decal_fade_alpha(now, fade_start, expires);
        let bucket = (alpha * f32::from(FADE_BUCKETS)).round() as u8;
        if bucket >= slot.fade_bucket {
            continue;
        }
        slot.fade_bucket = bucket;
        let Ok(mut mat) = decal_materials.get_mut(entity) else {
            continue;
        };
        let next = assets.faded_material_for_slot(slot.kind, slot_index, bucket);
        if mat.0 != next {
            mat.0 = next;
        }
    }
}

/// Hides and recycles decals past their `cg_markTime` / `cg_bloodTime` lifetime and clears
/// [`DecalPool`] automatically on map changes (`LoadMapRequest` or [`LoadedMapAssets`] transitions).
#[allow(clippy::too_many_arguments)]
pub fn expire_decals(
    mut commands: Commands,
    time: Res<Time>,
    mut pool: ResMut<DecalPool>,
    map_requests: Option<Res<Messages<LoadMapRequest>>>,
    mut map_req_cursor: Local<MessageCursor<LoadMapRequest>>,
    loaded_map: Option<Res<LoadedMapAssets>>,
    mut last_map_bsp: Local<Option<usize>>,
    mut decal_vis: Query<(&mut Visibility, &mut PooledDecal)>,
) {
    let mut map_changed = false;
    if let Some(requests) = map_requests.as_deref()
        && map_req_cursor.read(requests).next().is_some()
    {
        map_changed = true;
    }
    if let Some(loaded) = loaded_map.as_deref() {
        let bsp_ptr = loaded.bsp.as_ref().map(|b| Arc::as_ptr(b) as usize);
        if bsp_ptr != *last_map_bsp {
            if last_map_bsp.is_some() {
                map_changed = true;
            }
            *last_map_bsp = bsp_ptr;
        }
    }
    if map_changed {
        clear_decal_pool(&mut commands, &mut pool);
        return;
    }

    if pool.is_empty() {
        return;
    }

    for slot in pool.expire(time.elapsed_secs_f64()) {
        if let Some(entity) = slot.entity {
            if let Ok((mut vis, mut state)) = decal_vis.get_mut(entity) {
                vis.set_if_neq(Visibility::Hidden);
                state.set_if_neq(PooledDecal { active: false });
                pool.push_free_entity(entity);
            } else {
                commands.entity(entity).try_despawn();
            }
        }
    }
}

/// Keeps idle pooled decals hidden after `pvs_visibility_system` re-shows their (permanent)
/// [`PvsCluster`]. Only entities whose [`Visibility`] changed since the last run are visited.
pub fn hide_inactive_decals(
    mut decals: Query<(&PooledDecal, &mut Visibility), Changed<Visibility>>,
) {
    for (state, mut vis) in &mut decals {
        if !state.active {
            vis.set_if_neq(Visibility::Hidden);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decals_expire_after_their_lifetime() {
        let mut pool = DecalPool::new(4);
        let gore = GoreSettings {
            mark_time_ms: 5000,
            ..GoreSettings::default()
        };
        let life = f64::from(gore.decal_lifetime_secs(DecalKind::BulletHole).unwrap());
        pool.push_with_expiry(
            Vec3::ZERO,
            Vec3::Y,
            3.0,
            DecalKind::BulletHole,
            None,
            Some(life),
        );
        pool.push(Vec3::ONE, Vec3::Y, 3.0, DecalKind::Footprint, None);
        assert!(pool.expire(4.99).is_empty());
        let removed = pool.expire(5.0);
        assert_eq!(removed.len(), 1);
        assert_eq!(removed[0].kind, DecalKind::BulletHole);
        assert_eq!(pool.len(), 1);
        // Expired slots no longer count as live decals.
        pool.push(Vec3::ONE, Vec3::Y, 3.0, DecalKind::Blood, None);
        pool.push(Vec3::ONE, Vec3::Y, 3.0, DecalKind::Blood, None);
        assert_eq!(pool.len(), 3);
    }

    #[test]
    fn decal_pool_ring_buffer_wraps_and_evicts_oldest() {
        let mut pool = DecalPool::new(4);
        assert_eq!(pool.capacity(), 4);
        assert!(pool.is_empty());

        for i in 0..4 {
            let (slot, evicted) = pool.push(
                Vec3::new(i as f32, 0.0, 0.0),
                Vec3::Y,
                4.0,
                DecalKind::BulletHole,
                None,
            );
            assert_eq!(slot, i);
            assert!(evicted.is_none());
        }
        assert_eq!(pool.len(), 4);
        assert_eq!(pool.write_cursor(), 0);

        // 5th insertion wraps to slot 0 and evicts generation 1.
        let (slot, evicted) = pool.push(
            Vec3::new(99.0, 0.0, 0.0),
            Vec3::X,
            12.0,
            DecalKind::ScorchMark,
            None,
        );
        assert_eq!(slot, 0);
        let evicted = evicted.expect("slot 0 must be evicted on wrap");
        assert_eq!(evicted.generation, 1);
        assert_eq!(evicted.kind, DecalKind::BulletHole);
        assert_eq!(pool.len(), 4);
        assert_eq!(pool.write_cursor(), 1);
        assert_eq!(pool.get(0).expect("slot 0 occupied").generation, 5);
        assert_eq!(
            pool.get(0).expect("slot 0 occupied").kind,
            DecalKind::ScorchMark
        );
    }

    #[test]
    fn decal_transform_offsets_along_normal_and_aligns_quad() {
        let pos = Vec3::new(10.0, 20.0, 30.0);
        let normal = Vec3::new(0.0, 0.0, -1.0);
        let tf = compute_decal_transform(pos, normal, 8.0, 3);

        // Offset strictly along surface normal to prevent z-fighting.
        let delta = tf.translation - pos;
        assert!(delta.dot(normal) >= DECAL_SURFACE_OFFSET);
        assert!((delta - normal * delta.dot(normal)).length() < 1e-5);

        // Local +Y of Plane3d quad must align with surface normal.
        let aligned_up = tf.rotation * Vec3::Y;
        assert!((aligned_up - normal).length() < 1e-4);
        assert!((tf.scale.x - 16.0).abs() < 1e-5);
        assert!((tf.scale.z - 16.0).abs() < 1e-5);
    }

    #[test]
    fn decal_assets_cache_textured_alpha_materials_per_kind() {
        let mut app = App::new();
        app.init_resource::<Assets<Mesh>>()
            .init_resource::<Assets<StandardMaterial>>()
            .init_resource::<Assets<Image>>()
            .add_systems(Startup, init_decal_assets);
        app.update();

        let assets = app.world().resource::<DecalAssets>();
        assert_eq!(assets.cached_material_count(), DecalKind::ALL.len());
        let materials = app.world().resource::<Assets<StandardMaterial>>();
        let images = app.world().resource::<Assets<Image>>();

        for kind in DecalKind::ALL {
            let h1 = assets.material_for(kind);
            let h2 = assets.material_for(kind);
            assert_eq!(h1, h2, "material handle for {kind:?} must be cached");
            let mat = materials.get(&h1).expect("material exists");
            assert_eq!(mat.alpha_mode, AlphaMode::Blend);
            let tex_handle = mat
                .base_color_texture
                .as_ref()
                .expect("decal must carry an alpha-masked texture, not a solid square");
            let img = images.get(tex_handle).expect("texture image exists");
            let data = img.data.as_ref().expect("image pixel buffer");
            // Corner pixel (0, 0) must be transparent so the quad never renders as a flat square.
            assert_eq!(data[3], 0, "corner pixel for {kind:?} must be transparent");
        }

        // Opaque luminance-masked JPEGs (e.g. burn_med_mrk.jpg) convert luminance into alpha.
        let mut jpg = RgbaImage::from_fn(2, 2, |x, _| {
            if x == 0 {
                image::Rgba([0, 0, 0, 255])
            } else {
                image::Rgba([240, 240, 240, 255])
            }
        });
        prepare_decal_rgba(&mut jpg, DecalKind::ScorchMark);
        assert_eq!(jpg.get_pixel(0, 0)[3], 0);
        assert!(jpg.get_pixel(1, 0)[3] > 200);

        // Blood decals expose multiple distinct variants and lift crushed dark-red stock TGAs.
        assert_eq!(assets.blood_variant_count(), PROCEDURAL_BLOOD_VARIANTS);
        assert_ne!(
            assets.material_for_slot(DecalKind::Blood, 0),
            assets.material_for_slot(DecalKind::Blood, 1)
        );
        let blood_img = procedural_blood_decal_image(0);
        assert_eq!(blood_img.texture_descriptor.size.width, 128);
        assert_eq!(blood_img.texture_descriptor.size.height, 128);
        assert_eq!(blood_img.texture_descriptor.mip_level_count, 8);
        match &blood_img.sampler {
            ImageSampler::Descriptor(desc) => assert_eq!(desc.anisotropy_clamp, 4),
            other => panic!("expected anisotropic descriptor sampler, got {other:?}"),
        }
        let blood_px = blood_img.data.as_ref().unwrap();
        assert_eq!(blood_px[3], 0, "blood corner must be transparent");
        let center_idx = ((64 * 128 + 64) * 4) as usize;
        assert!(blood_px[center_idx] > 40 && blood_px[center_idx + 3] > 180);

        let mut dark_tga = RgbaImage::from_fn(4, 4, |x, y| {
            if x == 0 && y == 0 {
                image::Rgba([0, 0, 0, 0])
            } else {
                image::Rgba([18, 0, 0, 240])
            }
        });
        prepare_decal_rgba(&mut dark_tga, DecalKind::Blood);
        assert_eq!(dark_tga.get_pixel(0, 0)[3], 0);
        assert!(
            dark_tga.get_pixel(2, 2)[0] >= 80,
            "crushed stock blood TGA must lift into rich sRGB crimson"
        );
    }

    #[derive(Resource, Default)]
    struct PvsChurn {
        added: usize,
        removed: usize,
    }

    fn count_pvs_churn(
        added: Query<(), Added<PvsCluster>>,
        mut removed: RemovedComponents<PvsCluster>,
        mut churn: ResMut<PvsChurn>,
    ) {
        churn.added += added.iter().count();
        churn.removed += removed.read().count();
    }

    /// Stand-in for `pvs_visibility_system` re-showing every PVS-visible batch.
    fn force_pvs_visible(mut q: Query<&mut Visibility, With<PvsCluster>>) {
        for mut vis in &mut q {
            vis.set_if_neq(Visibility::Inherited);
        }
    }

    fn setup_decal_pool_app(capacity: usize) -> App {
        let mut app = App::new();
        app.init_resource::<Time>()
            .insert_resource(DecalPool::new(capacity))
            .insert_resource(GoreSettings {
                mark_time_ms: 1000,
                ..GoreSettings::default()
            })
            .init_resource::<PvsChurn>()
            .init_resource::<Assets<Mesh>>()
            .init_resource::<Assets<StandardMaterial>>()
            .init_resource::<Assets<Image>>()
            .add_message::<SpawnDecalEvent>()
            .add_message::<LoadMapRequest>()
            .add_systems(Startup, init_decal_assets)
            .add_systems(
                Update,
                (
                    count_pvs_churn,
                    handle_spawn_decal_events,
                    expire_decals,
                    force_pvs_visible,
                    hide_inactive_decals,
                )
                    .chain(),
            );
        app.update();
        app
    }

    fn write_decals(app: &mut App, count: usize) {
        let mut messages = app.world_mut().resource_mut::<Messages<SpawnDecalEvent>>();
        for i in 0..count {
            messages.write(SpawnDecalEvent {
                pos: Vec3::new(i as f32 * 8.0, 0.0, 0.0),
                normal: Vec3::Y,
                radius: 3.0,
                kind: DecalKind::BulletHole,
                rotation: None,
            });
        }
    }

    fn decal_entities(app: &mut App) -> Vec<(Entity, PooledDecal, Visibility, bool)> {
        let mut q = app
            .world_mut()
            .query::<(Entity, &PooledDecal, &Visibility, Option<&PvsCluster>)>();
        q.iter(app.world())
            .map(|(e, state, vis, pvs)| (e, *state, *vis, pvs.is_some()))
            .collect()
    }

    #[test]
    fn pooled_decal_reuse_never_churns_pvs_cluster() {
        let mut app = setup_decal_pool_app(4);
        write_decals(&mut app, 4);
        app.update();
        app.update();
        assert_eq!(app.world().resource::<PvsChurn>().added, 4);

        // Ring wrap reuses the four pooled entities in place for many more gunshots.
        for _ in 0..5 {
            write_decals(&mut app, 3);
            app.update();
        }
        app.update();
        let churn = app.world().resource::<PvsChurn>();
        assert_eq!(churn.added, 4, "pooled reuse must not re-add PvsCluster");
        assert_eq!(churn.removed, 0, "pooled reuse must not remove PvsCluster");
        let decals = decal_entities(&mut app);
        assert_eq!(decals.len(), 4);
        let all_active = decals.iter().all(|(_, s, _, pvs)| s.active && *pvs);
        assert!(all_active);

        // Expired decals stay hidden with PvsCluster attached even after a PVS re-show.
        app.world_mut()
            .resource_mut::<Time>()
            .advance_by(std::time::Duration::from_secs(2));
        app.update();
        app.update();
        let decals = decal_entities(&mut app);
        assert_eq!(decals.len(), 4);
        assert!(app.world().resource::<DecalPool>().is_empty());
        for (_, state, vis, has_pvs) in &decals {
            assert!(!state.active);
            assert_eq!(*vis, Visibility::Hidden);
            assert!(*has_pvs);
        }

        // Re-activating idle pooled decals still avoids any PvsCluster churn.
        write_decals(&mut app, 2);
        app.update();
        app.update();
        let churn = app.world().resource::<PvsChurn>();
        assert_eq!((churn.added, churn.removed), (4, 0));
        let decals = decal_entities(&mut app);
        assert_eq!(decals.len(), 4);
        assert_eq!(decals.iter().filter(|(_, s, _, _)| s.active).count(), 2);
        let idle_hidden = decals
            .iter()
            .all(|(_, s, vis, _)| s.active || *vis == Visibility::Hidden);
        assert!(idle_hidden);
    }

    #[test]
    fn same_frame_decal_wrap_reuses_pending_entities_without_respawn() {
        let mut app = setup_decal_pool_app(2);
        // Five decals in one frame wrap a two-slot ring before any spawn command is applied.
        write_decals(&mut app, 5);
        app.update();
        app.update();
        let decals = decal_entities(&mut app);
        assert_eq!(
            decals.len(),
            2,
            "same-frame wrap must not spawn extra decals"
        );
        let all_live = decals
            .iter()
            .all(|(_, s, vis, pvs)| s.active && *vis == Visibility::Inherited && *pvs);
        assert!(all_live);
        assert_eq!(app.world().resource::<PvsChurn>().added, 2);
        assert_eq!(app.world().resource::<DecalPool>().len(), 2);
    }

    #[test]
    fn decals_clear_across_map_transitions() {
        let mut app = App::new();
        app.init_resource::<Time>()
            .init_resource::<DecalPool>()
            .init_resource::<GoreSettings>()
            .init_resource::<Assets<Mesh>>()
            .init_resource::<Assets<StandardMaterial>>()
            .init_resource::<Assets<Image>>()
            .add_message::<SpawnDecalEvent>()
            .add_message::<LoadMapRequest>()
            .add_systems(Startup, init_decal_assets)
            .add_systems(Update, (handle_spawn_decal_events, expire_decals).chain());

        app.update();
        app.world_mut()
            .resource_mut::<Messages<SpawnDecalEvent>>()
            .write(SpawnDecalEvent {
                pos: Vec3::new(10.0, 2.0, -5.0),
                normal: Vec3::Y,
                radius: 4.0,
                kind: DecalKind::BulletHoleMetal,
                rotation: None,
            });
        app.update();

        assert_eq!(app.world().resource::<DecalPool>().len(), 1);
        let decal_entity = app
            .world()
            .resource::<DecalPool>()
            .get(0)
            .and_then(|s| s.entity)
            .expect("spawned decal entity");
        assert!(app.world().get_entity(decal_entity).is_ok());

        // Switching maps via LoadMapRequest clears the pool and despawns old decal entities.
        app.world_mut()
            .resource_mut::<Messages<LoadMapRequest>>()
            .write(LoadMapRequest::new("goldrush"));
        app.update();

        assert!(app.world().resource::<DecalPool>().is_empty());
        assert!(app.world().get_entity(decal_entity).is_err());
    }

    #[test]
    fn decals_fade_out_over_the_last_sixteenth_of_their_life() {
        assert!((decal_fade_window_secs(20.0) - 1.25).abs() < 1e-6);
        assert_eq!(decal_fade_alpha(10.0, 18.75, 20.0), 1.0);
        assert!((decal_fade_alpha(19.375, 18.75, 20.0) - 0.5).abs() < 1e-4);
        assert_eq!(decal_fade_alpha(20.0, 18.75, 20.0), 0.0);

        let mut app = setup_decal_pool_app(4);
        app.add_systems(Update, fade_decals.after(handle_spawn_decal_events));
        write_decals(&mut app, 1);
        app.update();
        app.update();
        let alpha = |app: &mut App| {
            let mut q = app
                .world_mut()
                .query_filtered::<&MeshMaterial3d<StandardMaterial>, With<PooledDecal>>();
            let handle = q.iter(app.world()).next().expect("decal").0.clone();
            let materials = app.world().resource::<Assets<StandardMaterial>>();
            materials
                .get(&handle)
                .expect("cached decal material")
                .base_color
                .to_srgba()
                .alpha
        };
        let initial = alpha(&mut app);
        assert!(initial > 0.9, "initial opaque mark, got {initial}");
        // `cg_markTime 1000`: the fade starts at 937.5 ms.
        app.world_mut()
            .resource_mut::<Time>()
            .advance_by(std::time::Duration::from_millis(970));
        app.update();
        let a = alpha(&mut app);
        assert!(
            a > 0.2 * initial && a < 0.8 * initial,
            "half-faded mark, got {a} (initial {initial})"
        );
    }

    #[test]
    fn decal_meshes_lie_flush_in_the_impact_plane() {
        let projector =
            MarkProjector::new(glam::Vec3::new(64.0, 0.0, 32.0), glam::Vec3::X, 4.0, 0.3)
                .expect("valid projector");
        let fragments = flat_mark(&projector);
        let (mesh, aabb) = build_decal_mesh_with_aabb(&fragments, 0);
        assert_eq!(mesh.asset_usage, RenderAssetUsages::RENDER_WORLD);
        let Some(bevy::mesh::VertexAttributeValues::Float32x3(pos)) =
            mesh.attribute(Mesh::ATTRIBUTE_POSITION)
        else {
            panic!("positions");
        };
        for p in pos {
            // ET +X wall normal is Bevy +X; the mark floats just off the wall.
            assert!((p[0] - 64.0 - DECAL_SURFACE_OFFSET).abs() < 1e-4);
            let v = Vec3::from_array(*p);
            assert!(
                v.cmpge(Vec3::from(aabb.min()) - Vec3::splat(1e-4)).all()
                    && v.cmple(Vec3::from(aabb.max()) + Vec3::splat(1e-4)).all(),
                "exact decal AABB must enclose every projected vertex"
            );
        }
        assert!(
            aabb.half_extents.x < 0.01,
            "planar wall decal AABB should hug the impact plane (got {:?})",
            aabb.half_extents
        );
    }

    #[test]
    fn decal_validation_rejects_bad_dimensions_and_non_finite_events() {
        assert!(!validate_decal_image_dims(0, 16, 0));
        assert!(!validate_decal_image_dims(16, 0, 0));
        assert!(!validate_decal_image_dims(MAX_DECAL_IMAGE_DIM + 1, 1, 0));
        assert!(!validate_decal_image_dims(4, 4, 60));
        assert!(validate_decal_image_dims(4, 4, 64));

        let mut app = setup_decal_pool_app(4);
        {
            let mut msgs = app.world_mut().resource_mut::<Messages<SpawnDecalEvent>>();
            msgs.write(SpawnDecalEvent {
                pos: Vec3::new(f32::NAN, 0.0, 0.0),
                normal: Vec3::Y,
                radius: 4.0,
                kind: DecalKind::BulletHole,
                rotation: None,
            });
            msgs.write(SpawnDecalEvent {
                pos: Vec3::ZERO,
                normal: Vec3::new(0.0, f32::INFINITY, 0.0),
                radius: 4.0,
                kind: DecalKind::BulletHole,
                rotation: None,
            });
            msgs.write(SpawnDecalEvent {
                pos: Vec3::ZERO,
                normal: Vec3::Y,
                radius: f32::NAN,
                kind: DecalKind::BulletHole,
                rotation: None,
            });
            msgs.write(SpawnDecalEvent {
                pos: Vec3::ZERO,
                normal: Vec3::Y,
                radius: 4.0,
                kind: DecalKind::BulletHole,
                rotation: Some(f32::INFINITY),
            });
        }
        app.update();
        assert!(app.world().resource::<DecalPool>().is_empty());
    }
}
