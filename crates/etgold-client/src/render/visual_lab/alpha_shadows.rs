//! Visual Lab alpha-cutout & foliage sun shadows.
//!
//! Dynamic directional sun shadow casting for alpha-tested (`AlphaMode::Mask`) world batches —
//! chain-link fences, grates, barbed wire, tree canopies, and grass/bush foliage — graduated into
//! `VisualPreset::EtGold` by default (`r_expAlphaShadows = 1`).
//!
//! - When `r_expAlphaShadows` is `0`, or when `VisualPreset::Classic` is active,
//!   `r_expDisabledMaps` opts out the map, `r_shadowQuality 0`, or the map has no `q3map_sun`,
//!   every [`AlphaCutoutShadowBatch`] keeps its exact stock [`NotShadowCaster`] state
//!   (`default_casts_shadows`).
//! - When active, PVS-visible batches within [`ALPHA_SHADOW_MAX_DISTANCE`] of an active main 3D
//!   camera cast alpha-masked sun shadows (via `q3_enhanced.wgsl`'s prepass alpha discard), while
//!   far/hidden batches carry [`NotShadowCaster`] to protect the >= 144 FPS shadow-pass budget.

use bevy::light::NotShadowCaster;
use bevy::prelude::*;
use etgold_shader::ShaderDef;

use super::{CachedEffectiveVisualLab, VisualLabConfig, VisualLabRuntimeAssets};
use crate::render::bsp_loader::LoadedMapAssets;
use crate::render::material::map_alpha_mode;
use crate::render::multiview::MultiviewCamera;
use crate::render::presets::RenderSettings;
use crate::render::sky::SkyPortalCamera;

/// Maximum surface distance (Quake units) from the main camera within which `AlphaMode::Mask`
/// world batches cast directional sun shadows under `r_expAlphaShadows`.
const ALPHA_SHADOW_MAX_DISTANCE: f32 = 1800.0;

/// Squared camera travel threshold (`32^2` Quake units) below which steady-state frames skip
/// rescanning all [`AlphaCutoutShadowBatch`] entities when visibility and batch counts are unchanged.
const ALPHA_SHADOW_EYE_CACHE_DIST_SQ: f32 = 32.0 * 32.0;

/// Cached state for [`update_alpha_shadows_system`] to skip redundant O(N_batches) distance scans
/// while the camera stays within [`ALPHA_SHADOW_EYE_CACHE_DIST_SQ`] of its last evaluated position.
#[derive(Default)]
pub struct AlphaShadowSyncCache {
    was_active: bool,
    last_enabled: Option<bool>,
    last_eyes: Vec<Vec3>,
    last_batch_count: usize,
}

/// Tag component attached to eligible `AlphaMode::Mask` world batches (foliage, canopies, fences,
/// grates, barbed wire — excluding decals/`polygonOffset`, sky, water, glass, and translucent
/// `Blend`/`Add`/`Multiply` batches) so [`update_alpha_shadows_system`] can toggle sun shadow
/// casting live.
#[derive(Component, Debug, Clone, Copy)]
pub struct AlphaCutoutShadowBatch {
    /// Whether this batch casts shadows in stock/default mode (`false` for `foliage_only`
    /// grass/bushes, `true` for standard alpha-cutout fences/grates).
    pub default_casts_shadows: bool,
    /// Bounding sphere center of the batch mesh in Bevy world space.
    pub center: Vec3,
    /// Bounding sphere radius of the batch mesh in Quake units.
    pub radius: f32,
}

/// Returns `true` when `shader` is an eligible `AlphaMode::Mask` cutout surface (fences, grates,
/// barbed wire, tree canopies, foliage cards — strictly excluding decals, sky, water, glass, and
/// translucent `Blend`/`Add`/`Multiply` shaders).
#[must_use]
pub fn is_alpha_cutout_shadow_eligible(shader: &ShaderDef) -> bool {
    matches!(map_alpha_mode(shader), AlphaMode::Mask(_))
        && !shader.polygon_offset
        && !shader.is_sky()
        && !shader.pbr_hint.is_water
        && !shader.pbr_hint.is_glass
}

/// Computes a conservative bounding sphere `(center, radius)` in mesh space for `positions`.
#[must_use]
pub fn compute_batch_bounds_sphere(positions: &[[f32; 3]]) -> (Vec3, f32) {
    let bounds = positions
        .iter()
        .map(|p| Vec3::from_array(*p))
        .filter(|p| p.is_finite())
        .fold(None, |acc: Option<(Vec3, Vec3)>, p| {
            Some(acc.map_or((p, p), |(lo, hi)| (lo.min(p), hi.max(p))))
        });
    let Some((lo, hi)) = bounds else {
        return (Vec3::ZERO, 0.0);
    };
    let center = (lo + hi) * 0.5;
    let radius = ((hi - lo).length() * 0.5).max(0.0);
    (center, radius)
}

/// Toggles [`NotShadowCaster`] on [`AlphaCutoutShadowBatch`] world batches based on
/// `r_expAlphaShadows`, sun/shadow availability, PVS visibility, and near-cascade distance.
/// Restores each batch's exact stock `default_casts_shadows` state when disabled or
/// auto-bypassed.
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
pub fn update_alpha_shadows_system(
    mut commands: Commands,
    config: Res<VisualLabConfig>,
    settings: Res<RenderSettings>,
    loaded_map: Res<LoadedMapAssets>,
    cached_eff: Option<Res<CachedEffectiveVisualLab>>,
    runtime: Option<ResMut<VisualLabRuntimeAssets>>,
    cameras: Query<
        (&Camera, &GlobalTransform),
        (
            With<Camera3d>,
            Without<SkyPortalCamera>,
            Without<MultiviewCamera>,
        ),
    >,
    batches: Query<(
        Entity,
        &AlphaCutoutShadowBatch,
        Option<&Visibility>,
        Has<NotShadowCaster>,
    )>,
    changed_batches: Query<
        (),
        (
            With<AlphaCutoutShadowBatch>,
            Or<(Added<AlphaCutoutShadowBatch>, Changed<Visibility>)>,
        ),
    >,
    mut eyes: Local<Vec<Vec3>>,
    mut cache: Local<AlphaShadowSyncCache>,
) {
    let eff =
        CachedEffectiveVisualLab::resolve(cached_eff.as_deref(), &config, &settings, &loaded_map);
    let profile = settings.profile();
    let has_sun = runtime.as_deref().is_some_and(|rt| rt.has_sun);
    let active = eff.active
        && eff.alpha_shadows
        && has_sun
        && profile.directional_shadows
        && settings.overrides.shadow_quality != Some(0);
    if !active && !cache.was_active {
        let total_batches = batches.iter().len();
        if let Some(mut rt) = runtime
            && (rt.alpha_shadow_batches != total_batches || rt.alpha_shadow_active != 0)
        {
            rt.alpha_shadow_batches = total_batches;
            rt.alpha_shadow_active = 0;
        }
        cache.last_enabled = Some(false);
        cache.last_eyes.clear();
        cache.last_batch_count = total_batches;
        return;
    }

    eyes.clear();
    if active {
        eyes.extend(
            cameras
                .iter()
                .filter(|(cam, _)| cam.is_active)
                .map(|(_, tf)| tf.translation()),
        );
    }

    let batch_count = batches.iter().len();
    if active
        && cache.last_enabled == Some(true)
        && batch_count == cache.last_batch_count
        && changed_batches.is_empty()
        && eyes.len() == cache.last_eyes.len()
        && eyes
            .iter()
            .zip(&cache.last_eyes)
            .all(|(a, b)| a.distance_squared(*b) <= ALPHA_SHADOW_EYE_CACHE_DIST_SQ)
    {
        return;
    }
    cache.was_active = active;
    cache.last_enabled = Some(active);
    cache.last_eyes.clone_from(&eyes);
    cache.last_batch_count = batch_count;

    let mut total_batches = 0usize;
    let mut active_casters = 0usize;

    // Distance hysteresis prevents `NotShadowCaster` archetype thrashing when the camera hovers
    // near `ALPHA_SHADOW_MAX_DISTANCE`.
    const ALPHA_SHADOW_HYSTERESIS: f32 = 120.0;
    for (entity, batch, vis, has_not_caster) in &batches {
        total_batches += 1;
        let want_cast = if active {
            let pvs_visible = !matches!(vis, Some(Visibility::Hidden));
            let dist_limit = if has_not_caster {
                ALPHA_SHADOW_MAX_DISTANCE
            } else {
                ALPHA_SHADOW_MAX_DISTANCE + ALPHA_SHADOW_HYSTERESIS
            };
            let max_d = dist_limit + batch.radius.max(0.0);
            let max_d_sq = max_d * max_d;
            let in_range = eyes.is_empty()
                || eyes
                    .iter()
                    .any(|&eye| eye.distance_squared(batch.center) <= max_d_sq);
            let cast = pvs_visible && in_range;
            if cast {
                active_casters += 1;
            }
            cast
        } else {
            batch.default_casts_shadows
        };

        if want_cast && has_not_caster {
            commands.entity(entity).remove::<NotShadowCaster>();
        } else if !want_cast && !has_not_caster {
            commands.entity(entity).insert(NotShadowCaster);
        }
    }

    if let Some(mut rt) = runtime
        && (rt.alpha_shadow_batches != total_batches || rt.alpha_shadow_active != active_casters)
    {
        rt.alpha_shadow_batches = total_batches;
        rt.alpha_shadow_active = active_casters;
    }
}

#[cfg(test)]
mod tests {
    use etgold_shader::{ShaderLibrary, SurfaceParms};

    use super::*;
    use crate::render::presets::VisualPreset;

    fn test_app() -> App {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins)
            .insert_resource(RenderSettings::with_preset(VisualPreset::EtGold))
            .init_resource::<LoadedMapAssets>()
            .init_resource::<VisualLabConfig>()
            .init_resource::<VisualLabRuntimeAssets>()
            .add_systems(Update, update_alpha_shadows_system);
        app
    }

    #[test]
    fn eligibility_accepts_alpha_mask_and_rejects_decals_glass_water_blends() {
        let mut lib = ShaderLibrary::default();
        lib.add_script(
            r#"
            textures/test/fence
            {
                {
                    map textures/test/fence.tga
                    alphaFunc GE128
                }
            }
            textures/test/decal_mask
            {
                polygonOffset
                {
                    map textures/test/decal.tga
                    alphaFunc GE128
                }
            }
            textures/test/blended_smoke
            {
                {
                    map textures/test/smoke.tga
                    blendFunc blend
                }
            }
            textures/test/glass_mask
            {
                surfaceparm glass
                {
                    map textures/test/glass.tga
                    alphaFunc GE128
                }
            }
            "#,
        );
        let fence = lib.get("textures/test/fence").expect("fence");
        let decal = lib.get("textures/test/decal_mask").expect("decal");
        let smoke = lib.get("textures/test/blended_smoke").expect("smoke");
        let glass = lib.get("textures/test/glass_mask").expect("glass");

        assert!(is_alpha_cutout_shadow_eligible(fence));
        assert!(!is_alpha_cutout_shadow_eligible(decal));
        assert!(!is_alpha_cutout_shadow_eligible(smoke));
        assert!(!is_alpha_cutout_shadow_eligible(glass));
        assert!(!glass.surface_parms.contains(SurfaceParms::WATER));
    }

    #[test]
    fn alpha_shadows_toggle_not_shadow_caster_with_distance_pvs_and_bypass() {
        let mut app = test_app();
        app.world_mut()
            .resource_mut::<VisualLabRuntimeAssets>()
            .has_sun = true;

        // Camera at origin.
        app.world_mut()
            .spawn((Camera3d::default(), GlobalTransform::IDENTITY));

        // 1. Near foliage batch (stock default: NotShadowCaster).
        let near_foliage = app
            .world_mut()
            .spawn((
                AlphaCutoutShadowBatch {
                    default_casts_shadows: false,
                    center: Vec3::new(200.0, 0.0, 0.0),
                    radius: 32.0,
                },
                Visibility::Inherited,
                NotShadowCaster,
            ))
            .id();
        // 2. Far foliage batch beyond ALPHA_SHADOW_MAX_DISTANCE.
        let far_foliage = app
            .world_mut()
            .spawn((
                AlphaCutoutShadowBatch {
                    default_casts_shadows: false,
                    center: Vec3::new(3200.0, 0.0, 0.0),
                    radius: 32.0,
                },
                Visibility::Inherited,
                NotShadowCaster,
            ))
            .id();
        // 3. PVS-hidden fence batch (stock default: casts shadows).
        let hidden_fence = app
            .world_mut()
            .spawn((
                AlphaCutoutShadowBatch {
                    default_casts_shadows: true,
                    center: Vec3::new(150.0, 0.0, 0.0),
                    radius: 24.0,
                },
                Visibility::Hidden,
            ))
            .id();

        // Default ET Gold (with `r_expEnabled = 0`): near visible foliage casts; far & PVS-hidden
        // get NotShadowCaster.
        app.update();
        assert!(!app.world().resource::<VisualLabConfig>().enabled);
        assert!(
            !app.world()
                .entity(near_foliage)
                .contains::<NotShadowCaster>()
        );
        assert!(
            app.world()
                .entity(far_foliage)
                .contains::<NotShadowCaster>()
        );
        assert!(
            app.world()
                .entity(hidden_fence)
                .contains::<NotShadowCaster>()
        );
        {
            let rt = app.world().resource::<VisualLabRuntimeAssets>();
            assert_eq!(rt.alpha_shadow_batches, 3);
            assert_eq!(rt.alpha_shadow_active, 1);
        }

        // Disabling `r_expAlphaShadows` restores exact stock NotShadowCaster state.
        app.world_mut()
            .resource_mut::<VisualLabConfig>()
            .alpha_shadows = false;
        app.update();
        assert!(
            app.world()
                .entity(near_foliage)
                .contains::<NotShadowCaster>()
        );
        assert!(
            app.world()
                .entity(far_foliage)
                .contains::<NotShadowCaster>()
        );
        assert!(
            !app.world()
                .entity(hidden_fence)
                .contains::<NotShadowCaster>()
        );
        {
            let rt = app.world().resource::<VisualLabRuntimeAssets>();
            assert_eq!(rt.alpha_shadow_batches, 3);
            assert_eq!(rt.alpha_shadow_active, 0);
        }

        // Re-enable `r_expAlphaShadows`: near visible foliage casts again.
        app.world_mut()
            .resource_mut::<VisualLabConfig>()
            .alpha_shadows = true;
        app.update();
        assert!(
            !app.world()
                .entity(near_foliage)
                .contains::<NotShadowCaster>()
        );
        assert_eq!(
            app.world()
                .resource::<VisualLabRuntimeAssets>()
                .alpha_shadow_active,
            1
        );

        // Auto-bypass when `r_shadowQuality 0`: exact stock state restored.
        app.world_mut()
            .resource_mut::<RenderSettings>()
            .overrides
            .shadow_quality = Some(0);
        app.update();
        assert!(
            app.world()
                .entity(near_foliage)
                .contains::<NotShadowCaster>()
        );
        assert!(
            !app.world()
                .entity(hidden_fence)
                .contains::<NotShadowCaster>()
        );
        assert_eq!(
            app.world()
                .resource::<VisualLabRuntimeAssets>()
                .alpha_shadow_active,
            0
        );

        // Restore shadow quality -> active again; then test Classic & no-sun bypass.
        app.world_mut()
            .resource_mut::<RenderSettings>()
            .overrides
            .shadow_quality = None;
        app.update();
        assert!(
            !app.world()
                .entity(near_foliage)
                .contains::<NotShadowCaster>()
        );

        app.world_mut()
            .insert_resource(RenderSettings::with_preset(VisualPreset::Classic));
        app.update();
        assert!(
            app.world()
                .entity(near_foliage)
                .contains::<NotShadowCaster>()
        );
        assert!(
            !app.world()
                .entity(hidden_fence)
                .contains::<NotShadowCaster>()
        );

        app.world_mut()
            .insert_resource(RenderSettings::with_preset(VisualPreset::EtGold));
        app.world_mut()
            .resource_mut::<VisualLabRuntimeAssets>()
            .has_sun = false;
        app.update();
        assert!(
            app.world()
                .entity(near_foliage)
                .contains::<NotShadowCaster>()
        );
        assert_eq!(
            app.world()
                .resource::<VisualLabRuntimeAssets>()
                .alpha_shadow_active,
            0
        );
    }
}
