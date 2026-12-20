//! Scene spawning for ETGold World (`.egw`) maps: sun lighting, terrain tiles, water volumes,
//! chunked cover brushes, HLOD clusters, GPU-culled scatter batches, impostor chunks, props, and
//! IBSP prefabs.

mod layers;
mod scatter_chunks;
mod world;

use std::sync::Arc;

use bevy::prelude::*;
use etgold_bsp::EgwSurfaceTable;

use super::{
    EgwWorldRenderState, atmosphere, egw_manifest_fingerprint, impostor, lod, probes, stock,
    take_prepared_egw_assets, terrain_material, water,
};
use crate::hardware_profile::HardwareProfileState;
use crate::render::lighting::MapSunLight;
use crate::render::presets::RenderSettings;

/// Asset storage bundle for [`spawn_egw_world_system`] (keeps parameter count under Bevy's 16
/// `SystemParam` limit).
#[derive(bevy::ecs::system::SystemParam)]
pub struct EgwSpawnAssets<'w> {
    meshes: ResMut<'w, Assets<Mesh>>,
    materials: ResMut<'w, Assets<StandardMaterial>>,
    images: ResMut<'w, Assets<Image>>,
    terrain_materials: Option<ResMut<'w, Assets<terrain_material::EgwTerrainMaterial>>>,
    impostor_materials: Option<ResMut<'w, Assets<impostor::EgwImpostorMaterial>>>,
    q3_materials: Option<ResMut<'w, Assets<crate::render::material::Q3EnhancedMaterial>>>,
    sky_ocean_materials: Option<ResMut<'w, Assets<crate::render::sky::SkyOceanMaterial>>>,
}

/// Optional companion subsystem state wired by [`spawn_egw_world_system`] (scaled 3D skybox
/// vistas, translucent water volumes, and `EPV1` interior lighting probes).
#[derive(bevy::ecs::system::SystemParam)]
pub struct EgwSpawnCompanionState<'w, 's> {
    pub(super) vista_state: Option<ResMut<'w, crate::render::sky::Skybox3dVistaState>>,
    pub(super) portal_state: Option<ResMut<'w, crate::render::sky::SkyPortalState>>,
    pub(super) portal_suns: Query<
        'w,
        's,
        (
            Entity,
            &'static mut DirectionalLight,
            &'static mut Transform,
        ),
        (
            With<crate::render::sky::SkyPortalSunLight>,
            Without<MapSunLight>,
        ),
    >,
    pub(super) water_state: Option<ResMut<'w, water::EgwWaterState>>,
    pub(super) fog_state: Option<ResMut<'w, crate::render::fog::GlobalFogState>>,
    pub(super) probe_state: Option<ResMut<'w, probes::EgwProbeGridState>>,
}

pub(super) fn sanitize_linear_rgb(raw: [f32; 3], fallback: [f32; 3]) -> [f32; 3] {
    if !raw.iter().all(|v| v.is_finite()) {
        return fallback;
    }
    let clamped = [raw[0].max(0.0), raw[1].max(0.0), raw[2].max(0.0)];
    let max_c = clamped[0].max(clamped[1]).max(clamped[2]);
    if max_c > 1.0 {
        [clamped[0] / max_c, clamped[1] / max_c, clamped[2] / max_c]
    } else {
        clamped
    }
}

/// Read-only `.run_if(...)` predicate for [`spawn_egw_world_system`]: avoids taking exclusive
/// `ResMut<Assets<*>>` / `ResMut<EgwWorldRenderState>` locks on steady-state gameplay frames when
/// [`crate::render::LoadedMapAssets`] did not change.
pub fn should_run_spawn_egw_world(loaded: Res<crate::render::LoadedMapAssets>) -> bool {
    loaded.is_changed()
}

/// Spawn the ETGold World scene (terrain tiles, chunked cover brushes, translucent water volumes,
/// scaled 3D skybox vista, HLOD cluster proxies, GPU-culled static scatter chunks, flat static
/// glTF props + LOD chains + baked hemi-octahedral impostor chunks, directional sun, `EPV1`
/// interior probes, and IBSP prefabs) when a new `.egw` map becomes current. The entities carry
/// `MapEntity` so the next map load despawns them with the rest of the map.
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
pub fn spawn_egw_world_system(
    mut commands: Commands,
    loaded: Res<crate::render::LoadedMapAssets>,
    vfs_res: Option<Res<crate::render::MapVfsResource>>,
    hw_profile: Option<Res<HardwareProfileState>>,
    render_settings: Option<Res<RenderSettings>>,
    render_cvars: Option<Res<crate::render::image_quality::RenderCvarState>>,
    assets: EgwSpawnAssets,
    mut companion: EgwSpawnCompanionState,
    mut state: ResMut<EgwWorldRenderState>,
    mut clear_color: Option<ResMut<ClearColor>>,
    mut ambient: Option<ResMut<GlobalAmbientLight>>,
    mut existing_suns: Query<
        (&mut DirectionalLight, &mut Transform, &mut MapSunLight),
        Without<crate::render::sky::SkyPortalSunLight>,
    >,
    mut stock_assets: Option<ResMut<stock::EgwStockAssets>>,
    mut last: Local<Option<usize>>,
    mut saved_clear: Local<Option<Color>>,
) {
    let EgwSpawnAssets {
        mut meshes,
        mut materials,
        mut images,
        mut terrain_materials,
        mut impostor_materials,
        mut q3_materials,
        mut sky_ocean_materials,
    } = assets;
    if !loaded.is_changed() {
        return;
    }
    let Some(egw) = loaded.egw.as_ref() else {
        state.manifest = None;
        state.reset_world_state();
        if let Some(vs) = companion.vista_state.as_deref_mut() {
            vs.clear();
        }
        if let Some(ws) = companion.water_state.as_deref_mut() {
            water::reset_egw_water_state(ws, companion.fog_state.as_deref_mut());
        }
        if let Some(ps) = companion.probe_state.as_deref_mut() {
            ps.clear();
        }
        *last = None;
        if let (Some(previous), Some(cc)) = (saved_clear.take(), clear_color.as_deref_mut()) {
            cc.0 = previous;
        }
        return;
    };
    // ETGold Worlds have no sky shader surfaces: clear to the open-air haze the distance fog
    // fades into (`atmosphere::egw_atmosphere_fog`), so the horizon has no seam.
    if let Some(cc) = clear_color.as_deref_mut() {
        if saved_clear.is_none() {
            *saved_clear = Some(cc.0);
        }
        let haze = atmosphere::egw_haze_color(&egw.manifest.sun);
        cc.0 = Color::srgb(haze.x, haze.y, haze.z);
    }
    let key = Arc::as_ptr(egw) as usize;
    if *last == Some(key) {
        return;
    }
    *last = Some(key);
    let started = std::time::Instant::now();
    let tier = hw_profile.as_deref().map(|hp| hp.recommendation.tier);
    let limits = state.server_view_limits;
    state.sync_budget_for_settings_tier_and_limits(render_settings.as_deref(), tier, limits);
    state.manifest = Some(egw.manifest.clone());
    state.reset_world_state();

    let gate_tile_size = egw.manifest.tiles.first().map_or(2048.0, |t| t.tile_size);
    // Tile residency, patch splits and prop LOD all depend on position alone. Bevy handles
    // per-view frustum culling, so neither scan needs to run on mouse look.
    state.streaming_gate =
        lod::CameraStreamingGate::new(lod::DEFAULT_STREAMING_MOVE_THRESHOLD, -1.0, gate_tile_size);
    state.instance_lod_gate = state.streaming_gate;

    let fingerprint = egw_manifest_fingerprint(&egw.manifest, egw.tiles.len());
    let mut prepared = take_prepared_egw_assets(fingerprint);
    state.shared_world_key = Some(key);
    state.world_tile_grid = Some(prepared.as_ref().map_or_else(
        || Arc::new(super::terrain_normals::WorldTileGrid::build(&egw.tiles)),
        |p| Arc::clone(&p.world_tile_grid),
    ));
    if let Some(p) = prepared.as_mut() {
        state.grass_mask = p.grass_mask.take();
        state.grass_mask_loaded = true;
    }

    if let Some(vs) = companion.vista_state.as_deref_mut() {
        vs.clear();
    }
    if let Some(ws) = companion.water_state.as_deref_mut() {
        water::reset_egw_water_state(ws, companion.fog_state.as_deref_mut());
    }
    if let Some(ps) = companion.probe_state.as_deref_mut() {
        ps.clear();
    }

    let profile = render_settings
        .as_deref()
        .map(RenderSettings::profile)
        .unwrap_or_else(|| RenderSettings::default().profile());
    let map_name = loaded
        .map_name
        .as_deref()
        .unwrap_or(egw.manifest.name.as_str());

    world::apply_egw_sun_light(
        &mut commands,
        &egw.manifest.sun,
        render_settings.as_deref(),
        ambient.as_deref_mut(),
        &mut existing_suns,
    );

    let vista_parts_spawned = world::spawn_skybox_vista(
        &mut commands,
        &egw.manifest,
        map_name,
        profile.sun_illuminance_scale,
        profile.ambient_brightness,
        prepared.as_mut(),
        vfs_res.as_deref(),
        &mut companion,
        &mut meshes,
        &mut materials,
        &mut images,
        sky_ocean_materials.as_deref_mut(),
    );

    let loaded_probe_grid = prepared
        .as_mut()
        .and_then(|p| p.probe_grid.take())
        .or_else(|| {
            vfs_res
                .as_deref()
                .and_then(|vfs| probes::load_egw_probe_grid(&vfs.vfs, &egw.manifest, map_name))
        });
    if let (Some(grid), Some(ps)) = (
        loaded_probe_grid.as_ref(),
        companion.probe_state.as_deref_mut(),
    ) {
        let egw_ambient = if profile.hdr_enabled {
            crate::render::presets::EGW_IBL_AMBIENT_BRIGHTNESS
        } else {
            crate::render::presets::EGW_FLAT_AMBIENT_BRIGHTNESS
        };
        ps.set(grid.clone(), &egw.manifest.sun, egw_ambient);
    }

    let is_classic = render_settings
        .as_deref()
        .is_some_and(|s| s.preset == crate::render::presets::VisualPreset::Classic);
    let texture_quality = render_cvars
        .as_deref()
        .map_or_else(Default::default, |c| c.texture);
    let state = &mut *state;
    let terrain_started = std::time::Instant::now();
    let splat_tiles = world::spawn_terrain_tiles(
        &mut commands,
        egw,
        map_name,
        tier,
        is_classic,
        texture_quality,
        prepared.as_mut(),
        vfs_res.as_deref(),
        state,
        &mut meshes,
        &mut materials,
        &mut images,
        terrain_materials.as_deref_mut(),
    );
    let terrain_ms = terrain_started.elapsed().as_millis();

    let surface_table = prepared
        .as_mut()
        .and_then(|p| p.surface_table.take())
        .or_else(|| {
            vfs_res
                .as_deref()
                .and_then(|vfs| EgwSurfaceTable::load_from_vfs(&vfs.vfs, map_name))
                .and_then(Result::ok)
                .map(Arc::new)
        });
    let (water_volumes_count, water_surfaces) = world::spawn_water_volumes(
        &mut commands,
        &egw.manifest,
        surface_table.as_deref(),
        vfs_res.as_deref(),
        render_settings.as_deref(),
        stock_assets.as_deref(),
        &mut companion,
        &mut meshes,
        &mut images,
        q3_materials.as_deref_mut(),
    );

    let (brushes, cover_brush_chunks) = world::spawn_cover_brushes(
        &mut commands,
        &egw.manifest,
        prepared.as_mut(),
        stock_assets.as_deref(),
        &mut meshes,
        &mut materials,
        &mut images,
    );

    let layer_stats = layers::spawn_instances_and_layers(
        &mut commands,
        &egw.manifest,
        tier,
        prepared.as_mut(),
        vfs_res.as_deref(),
        loaded_probe_grid.as_ref(),
        stock_assets.as_deref_mut(),
        state,
        &mut meshes,
        &mut materials,
        &mut images,
        impostor_materials.as_deref_mut(),
        q3_materials.as_deref(),
    );
    tracing::info!(
        total_ms = started.elapsed().as_millis(),
        terrain_ms,
        tiles = egw.tiles.len(),
        initial_resident = state.resident_tiles.len(),
        splat_tiles,
        cutout_tiles = state.tile_cutouts.len(),
        brushes,
        cover_brush_chunks,
        water_volumes = water_volumes_count,
        water_surfaces,
        vista_parts = vista_parts_spawned,
        has_probes = loaded_probe_grid.is_some(),
        hlod_clusters = layer_stats.hlod_clusters,
        scatter_batched = layer_stats.batched_scatter_instances,
        scatter_chunks = layer_stats.scatter_chunk_entities,
        impostor_chunks = layer_stats.impostor_chunk_entities,
        props = layer_stats.prop_count,
        prefabs = layer_stats.prefabs,
        "spawned ETGold World scene"
    );
}
