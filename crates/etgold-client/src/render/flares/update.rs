use std::collections::HashMap;

use bevy::prelude::*;
use etgold_physics::ClipMap;

use super::fade::{
    FLARE_FULL_INTENSITY, FlareFade, FlareFadePalette, FlareKind, MAX_BULB_PULL,
    cone_weight_from_cos, corona_distance_weight, flare_base_color, flare_billboard_half_size,
    flare_visibility_fraction, quantized_flare_color, view_cone_cos_bounds,
};
use super::spawn::{FlareBillboard, FlareFixtureAnchor, FlareFollowsParent};
use crate::render::PresentationClock;
use crate::render::bsp_loader::{LoadedMapAssets, PvsCluster};
use crate::render::coords::{bevy_to_et_pos, et_to_bevy_pos};
use crate::render::fog::MapCollision;
use crate::render::image_quality::RenderCvarState;
use crate::render::multiview::MultiviewCamera;
use crate::render::night::{NIGHT_CORONA_BOOST, NightLighting};
use crate::render::sky::SkyPortalCamera;
use crate::vfx::smoke::{ActiveSmokePlume, smoke_occludes_sightline};
use crate::vfx::sorted_smoke::{SmokeSightlinePuff, SortedSmokePool, smoke_puffs_transmittance};

/// Maximum number of flares that execute world occlusion `ClipMap::box_trace` clusters per frame
/// (round-robin across all flares; bypassed when `PresentationClock` is frozen for deterministic
/// captures).
pub(super) const MAX_FLARE_TRACES_PER_FRAME: usize = 8;

/// Releases a flare's temporary private fading material once it returns to hidden or steady-state
/// full intensity, pointing `MeshMaterial3d` back at `flare.shared` without tripping change
/// detection when no private material is held.
fn release_private_fade_material(
    flare: &mut Mut<'_, FlareBillboard>,
    mesh_material: Option<&mut Mut<'_, MeshMaterial3d<StandardMaterial>>>,
    applied: f32,
) {
    let current: &FlareBillboard = flare;
    if current.material == Handle::default() {
        return;
    }
    let Some(shared) = current.shared.clone() else {
        return;
    };
    if let Some(mesh_material) = mesh_material {
        let cur_mat: &MeshMaterial3d<StandardMaterial> = mesh_material;
        if cur_mat.0 != shared {
            mesh_material.0 = shared;
        }
    }
    flare.material = Handle::default();
    flare.applied = applied;
}

/// Shared read-only camera / world state for one frame of [`update_flares_system`].
struct FlareFrameCtx<'a> {
    cvars: &'a RenderCvarState,
    clip: Option<&'a ClipMap>,
    bsp: Option<&'a etgold_bsp::BspMap>,
    plumes: &'a [ActiveSmokePlume],
    smoke_puffs: &'a [SmokeSightlinePuff],
    smoke_puffs_bounds: Option<(Vec3, Vec3)>,
    eye_bevy: Vec3,
    eye: Vec3,
    forward_norm: Vec3,
    cone_cos_inner: f32,
    cone_cos_outer: f32,
    cam_rotation: Quat,
    fov_x: f32,
    dt: f32,
    cam_cluster: i32,
    epoch_reset: bool,
    frozen_clock: bool,
    night_multiplier: f32,
    gain_bits: u32,
    trace_budget: usize,
}

#[allow(clippy::too_many_arguments, clippy::type_complexity)]
fn step_flare(
    idx: usize,
    ctx: &FlareFrameCtx<'_>,
    entity: Entity,
    mut flare: Mut<'_, FlareBillboard>,
    mut transform: Mut<'_, Transform>,
    global: Option<Mut<'_, GlobalTransform>>,
    mut visibility: Mut<'_, Visibility>,
    pvs: Option<&PvsCluster>,
    mut mesh_material: Option<Mut<'_, MeshMaterial3d<StandardMaterial>>>,
    follows: Option<&FlareFollowsParent>,
    anchor: Option<&FlareFixtureAnchor>,
    commands: &mut Commands,
    parents: &Query<&GlobalTransform, (Without<FlareBillboard>, Without<Camera3d>)>,
    materials: &mut ResMut<Assets<StandardMaterial>>,
    material_gain: &mut HashMap<AssetId<StandardMaterial>, u32>,
    fade_palette: &mut FlareFadePalette,
    traces_used: &mut usize,
    next_cursor: &mut usize,
) {
    // Dynamic coronas are root entities tracking their `LiveEntity` via `FlareFollowsParent`;
    // despawn as soon as the tracked parent disappears, even when `cg_coronas 0`.
    if let Some(follows) = follows {
        let Ok(parent_tf) = parents.get(follows.0) else {
            commands.entity(entity).try_despawn();
            return;
        };
        let translation = parent_tf.translation();
        let scale_x = parent_tf.affine().matrix3.x_axis.length();
        let origin = bevy_to_et_pos(translation);
        if !origin.is_finite() || !scale_x.is_finite() {
            visibility.set_if_neq(Visibility::Hidden);
            release_private_fade_material(&mut flare, mesh_material.as_mut(), 0.0);
            return;
        }
        if flare.source.origin != origin || flare.source.scale != scale_x {
            flare.source.origin = origin;
            flare.source.scale = scale_x;
            flare.last_trace = None;
        }
    }

    let kind = flare.source.kind;
    let enabled = match kind {
        FlareKind::Corona => ctx.cvars.coronas > 0,
        FlareKind::Surface { .. } => ctx.cvars.flares,
    };
    let trace_all = ctx.cvars.coronas == 2 && kind == FlareKind::Corona;
    let pvs_visible = trace_all
        || match (ctx.bsp, pvs) {
            (Some(b), Some(c)) => c.is_visible_from(b, ctx.cam_cluster),
            _ => true,
        };
    if !enabled || !pvs_visible {
        if flare.fade != FlareFade::default() {
            flare.fade.reset();
        }
        visibility.set_if_neq(Visibility::Hidden);
        release_private_fade_material(&mut flare, mesh_material.as_mut(), 0.0);
        return;
    }

    let source = flare.source;
    let to_flare = source.origin - ctx.eye;
    let dist = to_flare.length();
    let dist_weight = if matches!(source.kind, FlareKind::Corona) && !trace_all {
        corona_distance_weight(dist, ctx.cvars.corona_far_dist)
    } else {
        1.0
    };
    if !trace_all && dist_weight <= 0.0 && flare.fade == FlareFade::default() {
        visibility.set_if_neq(Visibility::Hidden);
        release_private_fade_material(&mut flare, mesh_material.as_mut(), 0.0);
        return;
    }
    let to_flare_dir = to_flare.normalize_or_zero();
    let cone_weight = if trace_all {
        1.0
    } else {
        cone_weight_from_cos(
            to_flare_dir,
            ctx.forward_norm,
            ctx.cone_cos_inner,
            ctx.cone_cos_outer,
        )
    };
    // Surfaces fade out as they turn away from the viewer (ET `RB_AddFlare`).
    let facing = match source.kind {
        FlareKind::Surface { normal } => (-to_flare_dir).dot(normal).max(0.0),
        FlareKind::Corona => 1.0,
    };

    let mut fade = if ctx.epoch_reset {
        FlareFade::default()
    } else {
        flare.fade
    };
    let mut last_trace = if ctx.epoch_reset {
        None
    } else {
        flare.last_trace
    };
    if !trace_all && (cone_weight <= 0.0 || dist_weight <= 0.0) {
        // Smoothly fade out across view-cone and far-distance edges instead of popping.
        if fade.intensity > 0.0 || fade.visible {
            if ctx.frozen_clock {
                fade.snap_to(0.0);
            } else {
                fade.step_toward(0.0, ctx.dt, ctx.cvars.flare_fade);
            }
        }
    } else if facing > 0.0 {
        let world_vis = match (ctx.clip, last_trace) {
            (None, _) => Some(1.0),
            // Reuse the cached static-world occlusion trace while the eye stays within 8u
            // (or 16u when already occluded) to avoid firing up to 6 `ClipMap::box_trace`s
            // per flare on every frame while running.
            (Some(_), Some((at, vis)))
                if at.distance_squared(ctx.eye) < if vis <= 0.0 { 256.0 } else { 64.0 } =>
            {
                Some(vis)
            }
            (Some(clip), _) if *traces_used < ctx.trace_budget => {
                let vis = flare_visibility_fraction(clip, ctx.eye, source);
                last_trace = Some((ctx.eye, vis));
                *traces_used += 1;
                *next_cursor = idx + 1;
                Some(vis)
            }
            // Per-frame trace budget exhausted: reuse the last cached visibility or hold until
            // this flare's round-robin turn arrives on a subsequent frame.
            (Some(_), Some((_, vis))) => Some(vis),
            (Some(_), None) => None,
        };
        if let Some(world_vis) = world_vis {
            let mut target = world_vis;
            if target > 0.0 {
                let emitter_bevy = et_to_bevy_pos(FlareFixtureAnchor::emitter(anchor, &flare));
                if !ctx.plumes.is_empty()
                    && smoke_occludes_sightline(ctx.plumes, ctx.eye_bevy, emitter_bevy)
                {
                    target = 0.0;
                } else if let Some(bounds) = ctx.smoke_puffs_bounds {
                    target *= smoke_puffs_transmittance(
                        ctx.smoke_puffs,
                        bounds,
                        ctx.eye_bevy,
                        emitter_bevy,
                    );
                }
            }
            if ctx.frozen_clock {
                fade.snap_to(target);
            } else {
                fade.step_toward(target, ctx.dt, ctx.cvars.flare_fade);
            }
        }
    }
    // A back-facing flare surface draws nothing: skip its trace and hold the fade.
    if fade != flare.fade || last_trace != flare.last_trace {
        flare.fade = fade;
        flare.last_trace = last_trace;
    }

    let intensity = fade.intensity * facing * cone_weight * dist_weight;
    let target_vis = if intensity > 1e-3 {
        Visibility::Inherited
    } else {
        Visibility::Hidden
    };
    visibility.set_if_neq(target_vis);
    if target_vis == Visibility::Hidden {
        release_private_fade_material(&mut flare, mesh_material.as_mut(), 0.0);
        return;
    }

    let full_shared = (intensity >= FLARE_FULL_INTENSITY)
        .then(|| flare.shared.clone())
        .flatten();
    let target_material = if let Some(shared) = full_shared {
        if flare.material != Handle::default() {
            flare.material = Handle::default();
            flare.applied = 1.0;
        }
        shared
    } else if intensity >= FLARE_FULL_INTENSITY && flare.material != Handle::default() {
        flare.material.clone()
    } else {
        // Reuse a shared quantized fading `StandardMaterial` from `fade_palette` while
        // `0 < intensity < 1` so fading flares never allocate private per-entity materials or
        // mutate `Assets<StandardMaterial>` on every fade step.
        let base_texture = flare
            .shared
            .as_ref()
            .or((flare.material != Handle::default()).then_some(&flare.material))
            .and_then(|h| materials.get(h))
            .and_then(|m| m.base_color_texture.clone());
        let (handle, applied) = fade_palette.get_or_insert(
            base_texture.as_ref(),
            source.color,
            intensity,
            ctx.night_multiplier,
            materials,
        );
        if flare.material != handle || (flare.applied - applied).abs() > 1e-6 {
            flare.material = handle.clone();
            flare.applied = applied;
        }
        material_gain.insert(handle.id(), ctx.gain_bits);
        handle
    };
    if material_gain.get(&target_material.id()) != Some(&ctx.gain_bits) {
        let is_shared = flare.shared.as_ref() == Some(&target_material);
        let color = if is_shared {
            flare_base_color(
                quantized_flare_color(source.color),
                1.0,
                ctx.night_multiplier,
            )
        } else {
            flare_base_color(source.color, flare.applied, ctx.night_multiplier)
        };
        let stale = materials
            .get(&target_material)
            .is_some_and(|m| m.base_color != color);
        if stale && let Some(mut mat) = materials.get_mut(&target_material) {
            mat.base_color = color;
        }
        material_gain.insert(target_material.id(), ctx.gain_bits);
    }
    if let Some(mut mesh_material) = mesh_material
        && mesh_material.0 != target_material
    {
        mesh_material.0 = target_material;
    }

    // Camera-facing halo. A corona that belongs to a lamp fixture model is centred on the
    // fixture and left to the depth test, so the housing stays crisp in front of a glow that
    // spills around it. Anything else keeps a small clearance pull toward the eye so it
    // clears its brush-built bulb without floating detached in mid-air at close range.
    let depth = to_flare.dot(ctx.forward_norm).max(1.0);
    let half = flare_billboard_half_size(depth, ctx.cvars.flare_size, source.scale, ctx.fov_x);
    let pos = match (anchor, source.kind) {
        (Some(anchor), _) => anchor.0,
        (None, kind) => {
            let surface_offset = match kind {
                FlareKind::Surface { normal } => normal.normalize_or_zero() * 2.0,
                FlareKind::Corona => Vec3::ZERO,
            };
            let pull = (dist * 0.12).min(MAX_BULB_PULL);
            source.origin + surface_offset - to_flare_dir * pull
        }
    };
    let billboard = Transform {
        translation: et_to_bevy_pos(pos),
        rotation: ctx.cam_rotation,
        scale: Vec3::splat(half),
    };
    transform.set_if_neq(billboard);
    // Runs after transform propagation: flares are root entities, so mirror the
    // billboard into its `GlobalTransform` for this frame's culling and draw.
    if let Some(mut global) = global {
        global.set_if_neq(GlobalTransform::from(billboard));
    }
}

/// Per-frame occlusion test, fade and billboard placement of flares.
///
/// `PostUpdate`, after `TransformSystems::Propagate` and before visibility propagation:
/// reads the propagated main-camera pose of this frame.
///
/// Steady state writes nothing: fade / trace cache, visibility, transforms and material
/// handles are only written when they change, back-facing flare surfaces (which draw nothing)
/// skip the occlusion trace, world occlusion traces are round-robin budgeted to
/// [`MAX_FLARE_TRACES_PER_FRAME`] flares per frame, fading flares share a quantized
/// material palette, and fully faded-in flares share one material per colour.
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
pub fn update_flares_system(
    mut commands: Commands,
    (time, clock, night): (
        Res<Time>,
        Option<Res<PresentationClock>>,
        Option<Res<NightLighting>>,
    ),
    cvars: Res<RenderCvarState>,
    collision: Res<MapCollision>,
    loaded_map: Option<Res<LoadedMapAssets>>,
    cameras: Query<
        (&GlobalTransform, &Projection),
        (
            With<Camera3d>,
            Without<SkyPortalCamera>,
            Without<MultiviewCamera>,
        ),
    >,
    (smoke_plumes, sorted_smoke): (Query<&ActiveSmokePlume>, Option<Res<SortedSmokePool>>),
    mut flares: Query<
        (
            Entity,
            &mut FlareBillboard,
            &mut Transform,
            Option<&mut GlobalTransform>,
            &mut Visibility,
            Option<&PvsCluster>,
            Option<&mut MeshMaterial3d<StandardMaterial>>,
            Option<&FlareFollowsParent>,
            Option<&FlareFixtureAnchor>,
        ),
        (Without<Camera3d>, With<FlareBillboard>),
    >,
    parents: Query<&GlobalTransform, (Without<FlareBillboard>, Without<Camera3d>)>,
    mut materials: ResMut<Assets<StandardMaterial>>,
    (
        mut plumes,
        mut smoke_puffs,
        mut material_gain,
        mut last_clock_epoch,
        mut fade_palette,
        mut trace_cursor,
    ): (
        Local<Vec<ActiveSmokePlume>>,
        Local<Vec<SmokeSightlinePuff>>,
        Local<HashMap<AssetId<StandardMaterial>, u32>>,
        Local<u64>,
        Local<FlareFadePalette>,
        Local<usize>,
    ),
) {
    if flares.is_empty() {
        return;
    }
    let epoch_reset = PresentationClock::take_epoch_reset(clock.as_deref(), &mut last_clock_epoch);
    let frozen_clock = clock.as_deref().is_some_and(PresentationClock::is_frozen);
    // Night corona gain: every material drawn this frame is re-tinted once
    // whenever the night multiplier differs from the one it was built with.
    let night_multiplier = night.as_deref().map_or(1.0, |n| {
        let m = 1.0 + n.effective_amount() * NIGHT_CORONA_BOOST;
        if m.is_finite() {
            m.clamp(1.0, 16.0)
        } else {
            1.0
        }
    });
    let gain_bits = night_multiplier.to_bits();
    if material_gain.len() > 4096 {
        material_gain.clear();
    }
    if fade_palette.last_gain_bits != gain_bits {
        fade_palette.sync_night_gain(night_multiplier, &mut materials);
    }
    let Some((cam, projection)) = cameras.iter().next() else {
        // Still reap orphaned dynamic coronas even while no main camera is active.
        for (entity, _, _, _, _, _, _, follows, _) in &flares {
            if let Some(follows) = follows
                && parents.get(follows.0).is_err()
            {
                commands.entity(entity).try_despawn();
            }
        }
        return;
    };
    let (fov_y, aspect) = match projection {
        Projection::Perspective(p) => (p.fov, p.aspect_ratio),
        _ => (std::f32::consts::FRAC_PI_2, 1.0),
    };
    let fov_x = 2.0 * ((fov_y * 0.5).tan() * aspect.max(0.1)).atan();
    let eye_bevy = cam.translation();
    let eye = bevy_to_et_pos(eye_bevy);
    let forward = bevy_to_et_pos(eye_bevy + *cam.forward()) - eye;
    let forward_norm = forward.normalize_or_zero();
    let (cone_cos_inner, cone_cos_outer) = view_cone_cos_bounds(fov_x, fov_y);
    let cam_rotation = cam.rotation();
    let dt = PresentationClock::resolve_delta_secs(clock.as_deref(), &time);
    let bsp = loaded_map.as_deref().and_then(|m| m.bsp.as_deref());
    let cam_cluster = bsp.map_or(-1, |b| b.point_cluster(eye));
    plumes.clear();
    plumes.extend(smoke_plumes.iter().copied());
    let smoke_puffs_bounds = sorted_smoke
        .as_deref()
        .and_then(|pool| pool.collect_sightline_puffs(&mut smoke_puffs));
    if smoke_puffs_bounds.is_none() {
        smoke_puffs.clear();
    }

    let ctx = FlareFrameCtx {
        cvars: &cvars,
        clip: collision.clip.as_deref(),
        bsp,
        plumes: &plumes,
        smoke_puffs: &smoke_puffs,
        smoke_puffs_bounds,
        eye_bevy,
        eye,
        forward_norm,
        cone_cos_inner,
        cone_cos_outer,
        cam_rotation,
        fov_x,
        dt,
        cam_cluster,
        epoch_reset,
        frozen_clock,
        night_multiplier,
        gain_bits,
        trace_budget: if frozen_clock {
            usize::MAX
        } else {
            MAX_FLARE_TRACES_PER_FRAME
        },
    };

    let start = *trace_cursor;
    let mut total_seen = 0usize;
    let mut traces_used = 0usize;
    let mut next_cursor = start;

    for (idx, item) in flares.iter_mut().enumerate().skip(start) {
        let (entity, flare, transform, global, visibility, pvs, mesh_material, follows, anchor) =
            item;
        total_seen = total_seen.max(idx + 1);
        step_flare(
            idx,
            &ctx,
            entity,
            flare,
            transform,
            global,
            visibility,
            pvs,
            mesh_material,
            follows,
            anchor,
            &mut commands,
            &parents,
            &mut materials,
            &mut material_gain,
            &mut fade_palette,
            &mut traces_used,
            &mut next_cursor,
        );
    }
    for (idx, item) in flares.iter_mut().enumerate().take(start) {
        let (entity, flare, transform, global, visibility, pvs, mesh_material, follows, anchor) =
            item;
        total_seen = total_seen.max(idx + 1);
        step_flare(
            idx,
            &ctx,
            entity,
            flare,
            transform,
            global,
            visibility,
            pvs,
            mesh_material,
            follows,
            anchor,
            &mut commands,
            &parents,
            &mut materials,
            &mut material_gain,
            &mut fade_palette,
            &mut traces_used,
            &mut next_cursor,
        );
    }
    *trace_cursor = if total_seen == 0 {
        0
    } else {
        next_cursor % total_seen
    };
}
