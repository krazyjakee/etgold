//! Diegetic 3D Territory / Frontline / Conquest capture-point flagpoles, animated stock W:ET
//! cloth flags, and weathered perimeter boundary stakes (#164).
//!
//! Reuses the original W:ET multiplayer flagpole model
//! (`models/multiplayer/flagpole/flagpole.md3`) and its scripted team flag shaders
//! (`american` / `german` / `flagpole`) from the mounted VFS, falling back gracefully to a
//! simple procedural pole when stock game assets are unavailable.
//!
//! All [`etgold_cgame::CapturePointView`] origins arrive in native id Tech 3 right-handed **Z-up**
//! Quake units (`glam::Vec3`) and are converted to Bevy **Y-up** strictly through
//! [`crate::render::coords::et_to_bevy_pos`].

use std::collections::HashMap;
use std::sync::Arc;

use bevy::asset::RenderAssetUsages;
use bevy::camera::primitives::Aabb;
use bevy::camera::visibility::NoAutoAabb;
use bevy::prelude::*;
use etgold_cgame::Team as CgTeam;
use etgold_models::Md3Model;
use etgold_physics::{ClipMap, MASK_SOLID};

use crate::bridge::ClientGameSession;
use crate::bridge::net_loop::LiveFrame;
use crate::render::bsp_loader::MapVfsResource;
use crate::render::coords::et_to_bevy_pos;
use crate::render::material::ModelMaterialCache;
use crate::render::models::{
    ModelMaterial, Q3ModelAssetCtx, Q3ModelAssetParams, evaluated_mesh_to_bevy_mesh_with_options,
    md3_parts_q3_custom,
};

/// Original W:ET capture-and-hold flagpole model (`pak0.pk3`).
pub const STOCK_FLAGPOLE_MODEL: &str = "models/multiplayer/flagpole/flagpole.md3";

/// Stock `flagpole.md3` waving-loop frame ranges (matching `CG_Trap` `multi_flagpoleAnims`).
///
/// The stock "rising" frames (`0..=15` Axis, `490..=505` Allies) are a one-second eased throw
/// that starts underground with the cloth furled, so scrubbing them by capture progress looks
/// stiff and steppy. Instead the unfurled waving loop is played continuously and the whole flag
/// is hoisted along the pole by capture progress (see [`stock_flag_hoist_offset`]).
const AXIS_WAVE_FIRST: usize = 20;
const AXIS_WAVE_COUNT: usize = 211;
const ALLIES_WAVE_FIRST: usize = 255;
const ALLIES_WAVE_COUNT: usize = 211;
/// Stock `multi_flagpoleAnims` playback rate (15 fps).
const FLAG_WAVE_FPS: f32 = 15.0;
/// Pre-baked shared wave-ring frame count for standard stock `flagpole.md3` cloth (~6.8 Hz across
/// the 211-frame loop; smooth without visible stepping and zero per-frame CPU mesh uploads).
const FLAG_WAVE_RING_FRAMES: usize = 96;
/// Capped wave-ring frame count for high-vertex custom `flagpole.md3` replacements to bound VRAM.
const FLAG_WAVE_RING_FRAMES_HIGH_POLY: usize = 32;
/// Vertex threshold above which a custom flagpole cloth uses [`FLAG_WAVE_RING_FRAMES_HIGH_POLY`].
const FLAG_HIGH_POLY_VERT_THRESHOLD: usize = 512;
/// Capture percentage threshold below which the flagpole displays bare metal (no flag raised).
const FLAG_VISIBLE_MIN_PCT: f32 = 0.5;
/// Distance (Quake units) the stock waving flag is lowered at `0%` progress. The raised cloth
/// spans roughly `z = 93..141` in `flagpole.md3`, so this parks it just above the pole base.
const STOCK_FLAG_HOIST_DROP: f32 = 88.0;
/// Exponential follow rate (1/s) of the displayed flag height toward the predicted progress;
/// absorbs snapshot corrections to the client-side extrapolation instead of snapping.
const FLAG_DISPLAY_FOLLOW_RATE: f32 = 6.0;
/// Maximum displayed hoist speed (percent of pole per second), so large corrections and
/// team handovers glide rather than jump.
const FLAG_DISPLAY_MAX_RATE_PCT: f32 = 70.0;

/// Total fallback flagpole height in Quake units (~3.65 m, grounded at capture-point origin).
pub const POLE_HEIGHT: f32 = 144.0;
/// Fallback banner vertical height (local Bevy +Y) at `0%` capture progress.
pub const BANNER_MIN_Y: f32 = 28.0;
/// Fallback banner vertical height (local Bevy +Y) at `100%` capture progress.
pub const BANNER_MAX_Y: f32 = 122.0;
/// Fallback horizontal cloth banner length extending from the pole (Quake units).
const BANNER_LENGTH: f32 = 46.0;
/// Fallback cloth banner height (Quake units).
const BANNER_HEIGHT: f32 = 26.0;
/// Height of low-profile weathered perimeter stakes marking the capture radius.
const STAKE_HEIGHT: f32 = 22.0;
/// Number of low-profile perimeter stakes placed evenly around each capture zone.
pub const PERIMETER_STAKE_COUNT: usize = 8;

/// Root marker for a spawned 3D capture-point flagpole & perimeter stake group.
#[derive(Component, Debug, Clone, Copy, PartialEq, Eq)]
pub struct CapturePointFlagRoot;

/// Marker for the animated cloth banner child entity on a capture-point flagpole.
#[derive(Component, Debug, Clone, Copy, PartialEq, Eq)]
pub struct CapturePointBanner {
    /// Parent territory region index.
    pub region_index: usize,
    /// Capture point index within the region.
    pub point_index: usize,
}

/// Converts a capture-point origin from id Tech 3 Z-up (`glam::Vec3`) to Bevy Y-up (`Vec3`).
#[inline]
#[must_use]
pub fn capture_point_world_pos(origin_et: glam::Vec3) -> Vec3 {
    et_to_bevy_pos(origin_et)
}

/// Computes the local Bevy `+Y` height of the fallback cloth banner along the flagpole for a
/// time-interpolated capture percentage (`0.0..=100.0`).
#[must_use]
pub fn banner_height_for_progress(progress_pct: f32) -> f32 {
    let frac = if progress_pct.is_finite() {
        (progress_pct / 100.0).clamp(0.0, 1.0)
    } else {
        0.0
    };
    BANNER_MIN_Y + (BANNER_MAX_Y - BANNER_MIN_Y) * frac
}

/// Resolves which faction cloth banner the flagpole should display (`Axis`, `Allies`, or `Free`).
#[must_use]
pub const fn capture_point_banner_team(
    owner: CgTeam,
    capturing_team: CgTeam,
    progress_pct: f32,
) -> CgTeam {
    if progress_pct > 1.0 && matches!(capturing_team, CgTeam::Axis | CgTeam::Allies) {
        capturing_team
    } else if matches!(owner, CgTeam::Axis | CgTeam::Allies) {
        owner
    } else {
        CgTeam::Free
    }
}

/// Resolves `(old_frame, frame, backlerp)` for the stock `flagpole.md3` waving cloth loop
/// (`20..=230` Axis, `255..=465` Allies) at 15 fps given the elapsed clock `now_secs` and a
/// per-flag phase. Neutral teams resolve to the idle bare-pole frame `(0, 0, 0.0)`.
#[must_use]
pub fn flagpole_wave_frame(team: CgTeam, now_secs: f32, phase: f32) -> (usize, usize, f32) {
    let (wave_first, wave_count) = match team {
        CgTeam::Axis => (AXIS_WAVE_FIRST, AXIS_WAVE_COUNT),
        CgTeam::Allies => (ALLIES_WAVE_FIRST, ALLIES_WAVE_COUNT),
        _ => return (0, 0, 0.0),
    };
    let clock = if now_secs.is_finite() {
        now_secs.max(0.0)
    } else {
        0.0
    };
    let t = (clock * FLAG_WAVE_FPS + phase * 17.0).rem_euclid(wave_count as f32);
    let idx = (t.floor() as usize) % wave_count;
    let next = (idx + 1) % wave_count;
    let backlerp = (1.0 - t.fract()).clamp(0.0, 1.0);
    (wave_first + idx, wave_first + next, backlerp)
}

/// Resolves the pre-baked wave-ring slot index in `0..ring_len` for `team` at `now_secs` with
/// per-flag integer `phase_offset` (`(frame + phase_offset) % ring_len`).
#[must_use]
pub fn flagpole_wave_ring_index(
    team: CgTeam,
    now_secs: f32,
    phase_offset: usize,
    ring_len: usize,
) -> usize {
    let wave_count = match team {
        CgTeam::Axis => AXIS_WAVE_COUNT,
        CgTeam::Allies => ALLIES_WAVE_COUNT,
        _ => return 0,
    };
    if ring_len <= 1 {
        return 0;
    }
    let clock = if now_secs.is_finite() {
        now_secs.max(0.0)
    } else {
        0.0
    };
    let loop_secs = wave_count as f32 / FLAG_WAVE_FPS;
    let frac = (clock / loop_secs).rem_euclid(1.0);
    let frame = ((frac * ring_len as f32).floor() as usize) % ring_len;
    (frame + phase_offset) % ring_len
}

/// Local Bevy `+Y` offset applied to the stock waving flag so it is hoisted linearly from the
/// pole base (`0%`) to the masthead (`100%`) with capture progress.
#[must_use]
pub fn stock_flag_hoist_offset(progress_pct: f32) -> f32 {
    let frac = if progress_pct.is_finite() {
        (progress_pct / 100.0).clamp(0.0, 1.0)
    } else {
        0.0
    };
    -STOCK_FLAG_HOIST_DROP * (1.0 - frac)
}

/// Smoothed on-screen flag state (team + hoist percentage) for one capture point.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FlagDisplayState {
    /// Team whose flag is currently on the pole (`Free` = bare pole / neutral banner).
    pub team: CgTeam,
    /// Displayed hoist percentage (`0.0..=100.0`).
    pub pct: f32,
}

impl FlagDisplayState {
    /// Starts the display directly at the target state (no animation on first sight).
    #[must_use]
    pub fn new(team: CgTeam, pct: f32) -> Self {
        Self {
            team,
            pct: if pct.is_finite() {
                pct.clamp(0.0, 100.0)
            } else {
                0.0
            },
        }
    }

    /// Whether a team flag is visibly hoisted.
    #[must_use]
    pub fn flag_visible(&self) -> bool {
        matches!(self.team, CgTeam::Axis | CgTeam::Allies) && self.pct > FLAG_VISIBLE_MIN_PCT
    }

    /// Advances the displayed flag toward `(target_team, target_pct)` over `dt` seconds.
    ///
    /// Height follows the target with a critically-damped-style exponential ease capped at
    /// [`FLAG_DISPLAY_MAX_RATE_PCT`]. When the banner team changes while a flag is still up, the
    /// old flag is lowered to the base first and only then swapped for the new team's flag.
    pub fn step(&mut self, target_team: CgTeam, target_pct: f32, dt: f32) {
        let target_pct = if target_pct.is_finite() {
            target_pct.clamp(0.0, 100.0)
        } else {
            0.0
        };
        if !self.pct.is_finite() {
            self.pct = 0.0;
        }
        if self.team != target_team && self.pct <= FLAG_VISIBLE_MIN_PCT {
            self.team = target_team;
        }
        let goal = if self.team == target_team {
            target_pct
        } else {
            0.0
        };
        let dt = if dt.is_finite() { dt.max(0.0) } else { 0.0 };
        let ease = 1.0 - (-FLAG_DISPLAY_FOLLOW_RATE * dt).exp();
        let max_step = FLAG_DISPLAY_MAX_RATE_PCT * dt;
        let delta = ((goal - self.pct) * ease).clamp(-max_step, max_step);
        self.pct = (self.pct + delta).clamp(0.0, 100.0);
        // Snap the last sliver so the flag fully settles and handovers complete.
        if (goal - self.pct).abs() < 0.05 {
            self.pct = goal;
        }
        if self.team != target_team && self.pct <= FLAG_VISIBLE_MIN_PCT {
            self.team = target_team;
        }
    }
}

/// Trace straight down in ET Z-up space to find the ground elevation near `(x, y, ref_z)`.
/// Returns `ref_z` unchanged if no clipmap is loaded or no solid surface is within range.
fn ground_z_at(clip: Option<&ClipMap>, x: f32, y: f32, ref_z: f32) -> f32 {
    let Some(clip) = clip else {
        return ref_z;
    };
    let start = glam::Vec3::new(x, y, ref_z + 192.0);
    let mid = glam::Vec3::new(x, y, ref_z - 512.0);
    let tr = clip.box_trace(
        start,
        mid,
        glam::Vec3::ZERO,
        glam::Vec3::ZERO,
        0,
        MASK_SOLID,
    );
    if !tr.start_solid && tr.fraction < 1.0 && tr.end_pos.z.is_finite() {
        return tr.end_pos.z;
    }
    if tr.start_solid {
        return ref_z;
    }
    // Wider downward fallback so elevated capture-point origins (e.g. from older servers)
    // still snap cleanly onto terrain instead of floating in the sky.
    let deep_end = glam::Vec3::new(x, y, ref_z - 4096.0);
    let deep = clip.box_trace(
        mid,
        deep_end,
        glam::Vec3::ZERO,
        glam::Vec3::ZERO,
        0,
        MASK_SOLID,
    );
    if !deep.start_solid && deep.fraction < 1.0 && deep.end_pos.z.is_finite() {
        deep.end_pos.z
    } else {
        ref_z
    }
}

/// Local Bevy Y-up XZ offsets for the low-profile weathered perimeter stakes surrounding a capture
/// zone of horizontal `radius` (clamped to sane bounds for untrusted server payloads).
#[must_use]
pub fn perimeter_stake_offsets(radius: f32) -> [Vec3; PERIMETER_STAKE_COUNT] {
    let r = if radius.is_finite() {
        radius.clamp(32.0, 2048.0)
    } else {
        128.0
    };
    let y = STAKE_HEIGHT * 0.5;
    std::array::from_fn(|i| {
        let angle = (i as f32 / PERIMETER_STAKE_COUNT as f32) * std::f32::consts::TAU;
        Vec3::new(angle.cos() * r, y, angle.sin() * r)
    })
}

/// Grounded local Bevy Y-up offsets for each perimeter stake around `root_origin_et`, snapping
/// each stake individually to the clipmap/terrain surface and sinking its base slightly so stakes
/// never float on sloped ground.
fn grounded_perimeter_stake_offsets(
    clip: Option<&ClipMap>,
    root_origin_et: glam::Vec3,
    radius: f32,
) -> [Vec3; PERIMETER_STAKE_COUNT] {
    let base = perimeter_stake_offsets(radius);
    if clip.is_none() {
        return base;
    }
    std::array::from_fn(|i| {
        let off = base[i];
        // Bevy `(x, y, z)` <-> ET `(x, -z, y)`.
        let stake_et_x = root_origin_et.x + off.x;
        let stake_et_y = root_origin_et.y - off.z;
        let ground_z = ground_z_at(clip, stake_et_x, stake_et_y, root_origin_et.z);
        // Sink stake 3u into the ground so its bottom never hovers on terrain slopes.
        let local_y = (ground_z - root_origin_et.z) + STAKE_HEIGHT * 0.5 - 3.0;
        Vec3::new(off.x, local_y, off.z)
    })
}

/// Pre-baked waving cloth mesh ring + shared material for one team variant of `flagpole.md3`.
struct StockFlagWaveRing {
    frames: Vec<Handle<Mesh>>,
    material: ModelMaterial,
}

/// Cached stock W:ET `flagpole.md3` surfaces, pre-baked wave mesh rings, and resolved Q3 materials.
struct StockFlagpoleAssets {
    /// Static metal pole surfaces shared across all capture points.
    pole_parts: Vec<(Handle<Mesh>, ModelMaterial)>,
    /// Axis flag shared wave ring and Q3 material template.
    axis_flag: Option<StockFlagWaveRing>,
    /// Allies flag shared wave ring and Q3 material template.
    allies_flag: Option<StockFlagWaveRing>,
}

impl StockFlagpoleAssets {
    fn bake_flag_ring(
        model: &Md3Model,
        surf_idx: usize,
        wave_first: usize,
        wave_count: usize,
        material: ModelMaterial,
        ctx: &mut Q3ModelAssetCtx<'_>,
    ) -> Option<StockFlagWaveRing> {
        let surface = model.surfaces.get(surf_idx)?;
        if surface.num_frames == 0 {
            return None;
        }
        let ring_len = if surface.num_verts > FLAG_HIGH_POLY_VERT_THRESHOLD {
            FLAG_WAVE_RING_FRAMES_HIGH_POLY
        } else {
            FLAG_WAVE_RING_FRAMES
        };
        let needs_tangents = material.needs_tangents(ctx.materials, ctx.q3_materials);
        let max_f = surface.num_frames.saturating_sub(1);
        let mut frames = Vec::with_capacity(ring_len);
        for slot in 0..ring_len {
            let t = (slot as f32 / ring_len as f32) * (wave_count as f32);
            let idx = (t.floor() as usize) % wave_count;
            let next = (idx + 1) % wave_count;
            let backlerp = (1.0 - t.fract()).clamp(0.0, 1.0);
            let f0 = (wave_first + idx).min(max_f);
            let f1 = (wave_first + next).min(max_f);
            let eval = model.evaluate_surface(surf_idx, f0, f1, backlerp).ok()?;
            let mesh = evaluated_mesh_to_bevy_mesh_with_options(
                &eval,
                RenderAssetUsages::RENDER_WORLD,
                true,
                needs_tangents,
            );
            frames.push(ctx.meshes.add(mesh));
        }
        (!frames.is_empty()).then_some(StockFlagWaveRing { frames, material })
    }

    fn try_load(vfs: &MapVfsResource, ctx: &mut Q3ModelAssetCtx<'_>) -> Option<Self> {
        let model = Md3Model::load_from_vfs(&vfs.vfs, STOCK_FLAGPOLE_MODEL).ok()?;
        let parts = md3_parts_q3_custom(&model, 0, None, None, ctx);
        if parts.is_empty() {
            return None;
        }
        let mut pole_parts = Vec::new();
        let mut axis_raw = None;
        let mut allies_raw = None;

        for (surf_idx, mesh, material) in parts {
            let sname = model
                .surfaces
                .get(surf_idx)
                .map_or("", |s| s.name.as_str())
                .to_ascii_lowercase();
            let shader = model
                .resolve_shader(surf_idx, None)
                .unwrap_or("")
                .to_ascii_lowercase();
            if sname.contains("american") || shader.contains("american") {
                allies_raw = Some((surf_idx, material));
            } else if sname.contains("nazi")
                || sname.contains("german")
                || shader.contains("german")
            {
                axis_raw = Some((surf_idx, material));
            } else {
                pole_parts.push((mesh, material));
            }
        }

        let axis_flag = axis_raw.and_then(|(surf_idx, mat)| {
            Self::bake_flag_ring(&model, surf_idx, AXIS_WAVE_FIRST, AXIS_WAVE_COUNT, mat, ctx)
        });
        let allies_flag = allies_raw.and_then(|(surf_idx, mat)| {
            Self::bake_flag_ring(
                &model,
                surf_idx,
                ALLIES_WAVE_FIRST,
                ALLIES_WAVE_COUNT,
                mat,
                ctx,
            )
        });

        if pole_parts.is_empty() && axis_flag.is_none() && allies_flag.is_none() {
            return None;
        }
        Some(Self {
            pole_parts,
            axis_flag,
            allies_flag,
        })
    }
}

/// Procedural fallback assets used only when `pak0.pk3` / `flagpole.md3` is unavailable, plus the
/// shared perimeter boundary stake geometry.
pub struct CapturePointFallbackAssets {
    pole_mesh: Handle<Mesh>,
    finial_mesh: Handle<Mesh>,
    base_mesh: Handle<Mesh>,
    banner_mesh: Handle<Mesh>,
    stake_mesh: Handle<Mesh>,
    pole_mat: Handle<StandardMaterial>,
    finial_mat: Handle<StandardMaterial>,
    stake_mat: Handle<StandardMaterial>,
    axis_mat: Handle<StandardMaterial>,
    allies_mat: Handle<StandardMaterial>,
    neutral_mat: Handle<StandardMaterial>,
}

impl CapturePointFallbackAssets {
    fn create(meshes: &mut Assets<Mesh>, materials: &mut Assets<StandardMaterial>) -> Self {
        let cloth_mat = |color: Color| StandardMaterial {
            base_color: color,
            perceptual_roughness: 0.88,
            metallic: 0.0,
            double_sided: true,
            cull_mode: None,
            ..default()
        };
        Self {
            pole_mesh: meshes.add(Cylinder::new(2.2, POLE_HEIGHT)),
            finial_mesh: meshes.add(Sphere::new(3.6)),
            base_mesh: meshes.add(Cylinder::new(8.5, 6.0)),
            banner_mesh: meshes.add(Cuboid::new(BANNER_LENGTH, BANNER_HEIGHT, 1.4)),
            stake_mesh: meshes.add(Cylinder::new(2.0, STAKE_HEIGHT)),
            pole_mat: materials.add(StandardMaterial {
                base_color: Color::srgb_u8(0x3a, 0x40, 0x38),
                perceptual_roughness: 0.82,
                metallic: 0.35,
                ..default()
            }),
            finial_mat: materials.add(StandardMaterial {
                base_color: Color::srgb_u8(0xb5, 0x95, 0x48),
                perceptual_roughness: 0.45,
                metallic: 0.7,
                ..default()
            }),
            stake_mat: materials.add(StandardMaterial {
                base_color: Color::srgb_u8(0x52, 0x46, 0x36),
                perceptual_roughness: 0.92,
                metallic: 0.0,
                ..default()
            }),
            axis_mat: materials.add(cloth_mat(Color::srgb_u8(0xb8, 0x22, 0x1e))),
            allies_mat: materials.add(cloth_mat(Color::srgb_u8(0x3d, 0x7e, 0xc7))),
            neutral_mat: materials.add(cloth_mat(Color::srgb_u8(0xa6, 0x9c, 0x84))),
        }
    }

    fn banner_material(&self, team: CgTeam) -> Handle<StandardMaterial> {
        match team {
            CgTeam::Axis => self.axis_mat.clone(),
            CgTeam::Allies => self.allies_mat.clone(),
            CgTeam::Free | CgTeam::Spectator => self.neutral_mat.clone(),
        }
    }
}

/// Local asset cache owned by [`sync_capture_point_flags_system`].
#[derive(Default)]
pub struct CapturePointAssetCache {
    fallback: Option<CapturePointFallbackAssets>,
    stock_vfs_key: Option<usize>,
    stock: Option<StockFlagpoleAssets>,
}

enum SpawnedFlagVisual {
    Stock {
        axis_entity: Option<Entity>,
        allies_entity: Option<Entity>,
        last_slot: Option<(CgTeam, usize)>,
    },
    Fallback {
        banner: Entity,
        banner_team: CgTeam,
    },
}

pub struct SpawnedCapturePoint {
    root: Entity,
    origin_et: glam::Vec3,
    radius: f32,
    using_stock: bool,
    grounded: bool,
    display: FlagDisplayState,
    visual: SpawnedFlagVisual,
}

/// Generous local AABB (Bevy Y-up) covering every raised/waving pose of `flagpole.md3`.
fn stock_flag_aabb() -> Aabb {
    Aabb::from_min_max(Vec3::new(-72.0, -48.0, -72.0), Vec3::new(72.0, 156.0, 72.0))
}

/// Spawns, reconciles, and animates diegetic 3D capture-point flagpoles (reusing the stock W:ET
/// `models/multiplayer/flagpole/flagpole.md3` when VFS assets are available) and weathered
/// perimeter stakes from `CGameState::territory.capture_points()`.
#[allow(clippy::too_many_arguments)]
pub fn sync_capture_point_flags_system(
    mut commands: Commands,
    session: Option<Res<ClientGameSession>>,
    frame: Option<Res<LiveFrame>>,
    time: Option<Res<Time<Real>>>,
    vfs: Option<Res<MapVfsResource>>,
    mut model_assets: Q3ModelAssetParams,
    mut mat_cache: Option<ResMut<ModelMaterialCache>>,
    mut cache: Local<CapturePointAssetCache>,
    mut spawned: Local<HashMap<(usize, usize), SpawnedCapturePoint>>,
    mut point_lookup: Local<HashMap<(usize, usize), (glam::Vec3, f32)>>,
    mut transforms: Query<&mut Transform>,
    mut visibilities: Query<&mut Visibility>,
    mut mesh_handles: Query<&mut Mesh3d>,
    mut mat_handles: Query<&mut MeshMaterial3d<StandardMaterial>>,
) {
    let active_frame = frame.as_deref().filter(|f| f.active);
    let active_ter = session
        .as_deref()
        .map(|s| &s.cgame.state.territory)
        .filter(|t| t.is_active());

    let (Some(live_frame), Some(territory)) = (active_frame, active_ter) else {
        if !spawned.is_empty() {
            for (_, entry) in spawned.drain() {
                commands.entity(entry.root).try_despawn();
            }
        }
        return;
    };

    let points = territory.capture_points();
    if points.is_empty() {
        if !spawned.is_empty() {
            for (_, entry) in spawned.drain() {
                commands.entity(entry.root).try_despawn();
            }
        }
        return;
    }

    // Load or refresh stock `flagpole.md3` whenever `MapVfsResource` becomes available or changes.
    let cache = &mut *cache;
    let vfs_key = vfs.as_deref().map(|v| Arc::as_ptr(&v.vfs) as usize);
    if cache.stock_vfs_key != vfs_key {
        cache.stock_vfs_key = vfs_key;
        cache.stock = vfs.as_deref().and_then(|v| {
            let mut ctx = model_assets.ctx(Some(v), mat_cache.as_deref_mut());
            StockFlagpoleAssets::try_load(v, &mut ctx)
        });
    }
    let has_stock = cache.stock.is_some();

    let fallback = cache.fallback.get_or_insert_with(|| {
        CapturePointFallbackAssets::create(&mut model_assets.meshes, &mut model_assets.materials)
    });

    let clip = session.as_deref().and_then(|s| s.link.clipmap.as_deref());
    let has_clip = clip.is_some();

    // Despawn capture points that disappeared, moved/resized, can upgrade to the stock model,
    // or can now snap cleanly to terrain once collision loads.
    point_lookup.clear();
    point_lookup.extend(
        points
            .iter()
            .map(|pt| ((pt.region_index, pt.point_index), (pt.origin, pt.radius))),
    );
    spawned.retain(|&key, entry| {
        let still_matches = entry.using_stock == has_stock
            && (!has_clip || entry.grounded)
            && point_lookup.get(&key).is_some_and(|&(origin, radius)| {
                origin.distance_squared(entry.origin_et) < 1.0
                    && (radius - entry.radius).abs() < 1.0
            });
        if !still_matches {
            commands.entity(entry.root).try_despawn();
        }
        still_matches
    });

    let now_secs = time.as_deref().map_or(0.0, Time::elapsed_secs_f64) as f32;
    let dt = time.as_deref().map_or(0.0, Time::delta_secs);

    for pt in points {
        if !pt.origin.is_finite() {
            continue;
        }
        let key = (pt.region_index, pt.point_index);
        let pct = pt.predicted_progress_pct(live_frame.cg_time_ms);
        let banner_team = capture_point_banner_team(pt.owner, pt.capturing_team, pct);
        let phase = (pt.region_index as f32 * 1.37) + (pt.point_index as f32 * 0.83);
        let phase_offset = pt
            .region_index
            .wrapping_mul(13)
            .wrapping_add(pt.point_index.wrapping_mul(7));

        if let Some(entry) = spawned.get_mut(&key) {
            entry.display.step(banner_team, pct, dt);
            let display = entry.display;
            match &mut entry.visual {
                SpawnedFlagVisual::Stock {
                    axis_entity,
                    allies_entity,
                    last_slot,
                } => {
                    if let Some(stock) = cache.stock.as_ref() {
                        let visible = display.flag_visible();
                        let show_axis = visible && display.team == CgTeam::Axis;
                        let show_allies = visible && display.team == CgTeam::Allies;
                        let hoist_y = stock_flag_hoist_offset(display.pct);
                        for (flag_ent, show) in
                            [(*axis_entity, show_axis), (*allies_entity, show_allies)]
                        {
                            let Some(ent) = flag_ent else {
                                continue;
                            };
                            if let Ok(mut vis) = visibilities.get_mut(ent) {
                                vis.set_if_neq(if show {
                                    Visibility::Inherited
                                } else {
                                    Visibility::Hidden
                                });
                            }
                            if show
                                && let Ok(mut tf) = transforms.get_mut(ent)
                                && (tf.translation.y - hoist_y).abs() > 1e-4
                            {
                                tf.translation.y = hoist_y;
                            }
                        }

                        let active_ring = if show_axis {
                            axis_entity
                                .zip(stock.axis_flag.as_ref())
                                .map(|(ent, ring)| (ent, ring))
                        } else if show_allies {
                            allies_entity
                                .zip(stock.allies_flag.as_ref())
                                .map(|(ent, ring)| (ent, ring))
                        } else {
                            None
                        };
                        if let Some((ent, ring)) = active_ring {
                            let slot = flagpole_wave_ring_index(
                                display.team,
                                now_secs,
                                phase_offset,
                                ring.frames.len(),
                            );
                            if *last_slot != Some((display.team, slot)) {
                                *last_slot = Some((display.team, slot));
                                if let Some(handle) = ring.frames.get(slot)
                                    && let Ok(mut mesh3d) = mesh_handles.get_mut(ent)
                                    && mesh3d.0 != *handle
                                {
                                    mesh3d.0 = handle.clone();
                                }
                            }
                        } else {
                            *last_slot = None;
                        }
                    }
                }
                SpawnedFlagVisual::Fallback {
                    banner,
                    banner_team: prev_team,
                } => {
                    let banner_y = banner_height_for_progress(display.pct);
                    let flutter_yaw = (now_secs * 2.4 + phase).sin() * 0.085;
                    if let Ok(mut tf) = transforms.get_mut(*banner) {
                        let half_len = BANNER_LENGTH * 0.5 + 2.2;
                        tf.translation = Vec3::new(
                            half_len * flutter_yaw.cos(),
                            banner_y,
                            -half_len * flutter_yaw.sin(),
                        );
                        tf.rotation = Quat::from_rotation_y(flutter_yaw);
                    }
                    if *prev_team != display.team {
                        *prev_team = display.team;
                        if let Ok(mut mat) = mat_handles.get_mut(*banner) {
                            mat.0 = fallback.banner_material(display.team);
                        }
                    }
                }
            }
            continue;
        }

        let grounded_z = ground_z_at(clip, pt.origin.x, pt.origin.y, pt.origin.z);
        let grounded_origin_et = glam::Vec3::new(
            pt.origin.x,
            pt.origin.y,
            if has_clip {
                grounded_z - 1.5
            } else {
                pt.origin.z
            },
        );
        let world_pos = capture_point_world_pos(grounded_origin_et);
        let display = FlagDisplayState::new(banner_team, pct);
        let root = commands
            .spawn((
                CapturePointFlagRoot,
                Transform::from_translation(world_pos),
                Visibility::Inherited,
            ))
            .id();

        let visual = if let Some(stock) = cache.stock.as_ref() {
            // Original W:ET `models/multiplayer/flagpole/flagpole.md3`:
            // shared static pole + per-point animated Axis/Allies cloth surfaces.
            for (pole_mesh, pole_mat) in &stock.pole_parts {
                pole_mat.spawn_mesh(&mut commands, pole_mesh.clone(), Transform::IDENTITY, root);
            }

            let show_axis = display.flag_visible() && display.team == CgTeam::Axis;
            let show_allies = display.flag_visible() && display.team == CgTeam::Allies;
            let hoist = Transform::from_xyz(0.0, stock_flag_hoist_offset(display.pct), 0.0);

            let mut init_slot = None;
            let axis_entity = stock.axis_flag.as_ref().and_then(|ring| {
                let slot = if show_axis {
                    let s = flagpole_wave_ring_index(
                        CgTeam::Axis,
                        now_secs,
                        phase_offset,
                        ring.frames.len(),
                    );
                    init_slot = Some((CgTeam::Axis, s));
                    s
                } else {
                    0
                };
                let mesh = ring.frames.get(slot)?.clone();
                let mut ec = ring.material.spawn_mesh(&mut commands, mesh, hoist, root);
                ec.insert((
                    CapturePointBanner {
                        region_index: pt.region_index,
                        point_index: pt.point_index,
                    },
                    stock_flag_aabb(),
                    NoAutoAabb,
                    if show_axis {
                        Visibility::Inherited
                    } else {
                        Visibility::Hidden
                    },
                ));
                Some(ec.id())
            });

            let allies_entity = stock.allies_flag.as_ref().and_then(|ring| {
                let slot = if show_allies {
                    let s = flagpole_wave_ring_index(
                        CgTeam::Allies,
                        now_secs,
                        phase_offset,
                        ring.frames.len(),
                    );
                    init_slot = Some((CgTeam::Allies, s));
                    s
                } else {
                    0
                };
                let mesh = ring.frames.get(slot)?.clone();
                let mut ec = ring.material.spawn_mesh(&mut commands, mesh, hoist, root);
                ec.insert((
                    CapturePointBanner {
                        region_index: pt.region_index,
                        point_index: pt.point_index,
                    },
                    stock_flag_aabb(),
                    NoAutoAabb,
                    if show_allies {
                        Visibility::Inherited
                    } else {
                        Visibility::Hidden
                    },
                ));
                Some(ec.id())
            });

            SpawnedFlagVisual::Stock {
                axis_entity,
                allies_entity,
                last_slot: init_slot,
            }
        } else {
            // Graceful procedural fallback when stock `pak0.pk3` is absent.
            let banner_y = banner_height_for_progress(display.pct);
            commands.spawn((
                Mesh3d(fallback.base_mesh.clone()),
                MeshMaterial3d(fallback.pole_mat.clone()),
                Transform::from_xyz(0.0, 3.0, 0.0),
                ChildOf(root),
            ));
            commands.spawn((
                Mesh3d(fallback.pole_mesh.clone()),
                MeshMaterial3d(fallback.pole_mat.clone()),
                Transform::from_xyz(0.0, POLE_HEIGHT * 0.5, 0.0),
                ChildOf(root),
            ));
            commands.spawn((
                Mesh3d(fallback.finial_mesh.clone()),
                MeshMaterial3d(fallback.finial_mat.clone()),
                Transform::from_xyz(0.0, POLE_HEIGHT + 2.0, 0.0),
                ChildOf(root),
            ));
            let banner = commands
                .spawn((
                    CapturePointBanner {
                        region_index: pt.region_index,
                        point_index: pt.point_index,
                    },
                    Mesh3d(fallback.banner_mesh.clone()),
                    MeshMaterial3d(fallback.banner_material(display.team)),
                    Transform::from_xyz(BANNER_LENGTH * 0.5 + 2.2, banner_y, 0.0),
                    ChildOf(root),
                ))
                .id();
            SpawnedFlagVisual::Fallback {
                banner,
                banner_team: display.team,
            }
        };

        // Subtle low-profile weathered perimeter stakes around the capture radius, each
        // individually snapped to terrain elevation so none float on slopes.
        for offset in grounded_perimeter_stake_offsets(clip, grounded_origin_et, pt.radius) {
            commands.spawn((
                Mesh3d(fallback.stake_mesh.clone()),
                MeshMaterial3d(fallback.stake_mat.clone()),
                Transform::from_translation(offset),
                ChildOf(root),
            ));
        }

        spawned.insert(
            key,
            SpawnedCapturePoint {
                root,
                origin_et: pt.origin,
                radius: pt.radius,
                using_stock: has_stock,
                grounded: has_clip,
                display,
                visual,
            },
        );
    }
}

/// Bevy plugin wiring the diegetic 3D capture-point flagpoles and perimeter stakes (#164).
pub struct CapturePointsRenderPlugin;

impl Plugin for CapturePointsRenderPlugin {
    fn build(&self, app: &mut App) {
        app.add_systems(Update, sync_capture_point_flags_system);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flag_banner_height_interpolates_and_clamps_capture_progress() {
        assert!((banner_height_for_progress(0.0) - BANNER_MIN_Y).abs() < 1e-4);
        assert!((banner_height_for_progress(100.0) - BANNER_MAX_Y).abs() < 1e-4);
        let mid = (BANNER_MIN_Y + BANNER_MAX_Y) * 0.5;
        assert!((banner_height_for_progress(50.0) - mid).abs() < 1e-4);
        assert!((banner_height_for_progress(-25.0) - BANNER_MIN_Y).abs() < 1e-4);
        assert!((banner_height_for_progress(150.0) - BANNER_MAX_Y).abs() < 1e-4);
        assert!((banner_height_for_progress(f32::NAN) - BANNER_MIN_Y).abs() < 1e-4);
    }

    #[test]
    fn stock_flag_waves_continuously_and_hoists_linearly() {
        assert_eq!(flagpole_wave_frame(CgTeam::Free, 0.0, 0.0), (0, 0, 0.0));

        let (aw0, aw1, _) = flagpole_wave_frame(CgTeam::Axis, 3.25, 0.5);
        assert!((AXIS_WAVE_FIRST..(AXIS_WAVE_FIRST + AXIS_WAVE_COUNT)).contains(&aw0));
        assert!((AXIS_WAVE_FIRST..(AXIS_WAVE_FIRST + AXIS_WAVE_COUNT)).contains(&aw1));

        let (lw0, lw1, _) = flagpole_wave_frame(CgTeam::Allies, 3.25, 0.5);
        assert!((ALLIES_WAVE_FIRST..(ALLIES_WAVE_FIRST + ALLIES_WAVE_COUNT)).contains(&lw0));
        assert!((ALLIES_WAVE_FIRST..(ALLIES_WAVE_FIRST + ALLIES_WAVE_COUNT)).contains(&lw1));

        assert_eq!(flagpole_wave_ring_index(CgTeam::Free, 1.5, 7, 32), 0);
        let r0 = flagpole_wave_ring_index(CgTeam::Axis, 1.5, 0, 32);
        let r1 = flagpole_wave_ring_index(CgTeam::Axis, 1.5, 5, 32);
        assert!(r0 < 32 && r1 < 32);
        assert_eq!(r1, (r0 + 5) % 32);

        assert!(stock_flag_hoist_offset(100.0).abs() < 1e-4);
        assert!((stock_flag_hoist_offset(0.0) + STOCK_FLAG_HOIST_DROP).abs() < 1e-4);
        assert!((stock_flag_hoist_offset(50.0) + STOCK_FLAG_HOIST_DROP * 0.5).abs() < 1e-4);
        assert!((stock_flag_hoist_offset(f32::NAN) + STOCK_FLAG_HOIST_DROP).abs() < 1e-4);
    }

    #[test]
    fn flag_display_eases_toward_target_without_jumping() {
        let mut d = FlagDisplayState::new(CgTeam::Axis, 40.0);
        // A 30% snapshot correction is absorbed over several frames, never in one step.
        d.step(CgTeam::Axis, 70.0, 1.0 / 60.0);
        assert!(d.pct > 40.0 && d.pct < 42.0);
        for _ in 0..240 {
            d.step(CgTeam::Axis, 70.0, 1.0 / 60.0);
        }
        assert!((d.pct - 70.0).abs() < 1e-3);
    }

    #[test]
    fn flag_display_lowers_old_team_before_raising_new_team() {
        let mut d = FlagDisplayState::new(CgTeam::Allies, 100.0);
        d.step(CgTeam::Axis, 20.0, 1.0 / 60.0);
        assert_eq!(d.team, CgTeam::Allies);
        assert!(d.pct < 100.0);
        let mut saw_handover = false;
        for _ in 0..600 {
            let prev = d;
            d.step(CgTeam::Axis, 20.0, 1.0 / 60.0);
            if prev.team == CgTeam::Allies && d.team == CgTeam::Axis {
                assert!(prev.pct <= 1.0);
                saw_handover = true;
            }
        }
        assert!(saw_handover);
        assert_eq!(d.team, CgTeam::Axis);
        assert!((d.pct - 20.0).abs() < 1e-3);

        let mut bad = FlagDisplayState::new(CgTeam::Axis, 50.0);
        bad.step(CgTeam::Axis, f32::NAN, f32::INFINITY);
        assert!(bad.pct.is_finite());
    }

    #[test]
    fn capture_point_coords_map_z_up_to_bevy_y_up_and_perimeter_stakes_ring_radius() {
        // id Tech 3 Z-up (x, y, z) -> Bevy Y-up (x, z, -y).
        let pos = capture_point_world_pos(glam::Vec3::new(120.0, 340.0, 64.0));
        assert_eq!(pos, Vec3::new(120.0, 64.0, -340.0));

        let stakes = perimeter_stake_offsets(256.0);
        assert_eq!(stakes.len(), PERIMETER_STAKE_COUNT);
        for offset in stakes {
            let horiz = Vec2::new(offset.x, offset.z).length();
            assert!((horiz - 256.0).abs() < 1e-3);
            assert!((offset.y - STAKE_HEIGHT * 0.5).abs() < 1e-4);
        }

        // Banner color prefers active capturing team when progress > 1%, else owner/neutral.
        assert_eq!(
            capture_point_banner_team(CgTeam::Free, CgTeam::Axis, 40.0),
            CgTeam::Axis
        );
        assert_eq!(
            capture_point_banner_team(CgTeam::Allies, CgTeam::Free, 0.0),
            CgTeam::Allies
        );
        assert_eq!(
            capture_point_banner_team(CgTeam::Free, CgTeam::Free, 0.0),
            CgTeam::Free
        );
    }
}
