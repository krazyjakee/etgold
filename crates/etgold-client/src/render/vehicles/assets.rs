use std::collections::HashMap;
use std::sync::Arc;

use bevy::prelude::*;
use etgold_cgame::vehicles::{VehiclePoseSmoother, VehicleSuspensionFx, builtin_vehicle_registry};
use etgold_models::{EvaluatedMesh, Md3Model};
use etgold_physics::{
    DynamicVehicleSpec, TRANSPORT_TRUCK_SPEC, VehicleDefId, VehicleDefRegistry, VehicleDefinition,
    VehicleRenderDef, VehicleType,
};

use super::articulation::{AnimatedTrackSurface, ResolvedVehicleRenderPaths, VehicleGlbLod};
use super::wreck::VehicleWreckKit;
use crate::render::coords::et_to_bevy_pos;
use crate::render::egw_world::{glb_standard_material, read_glb_scene};
use crate::render::material::{Q3EnhancedMaterial, plain_q3_material};
use crate::render::models::{
    ModelMaterial, Q3ModelAssetCtx, build_glb_standard_material, decode_glb_texture,
    evaluated_static_mesh_to_bevy_mesh, glb_primitive_to_bevy_mesh_with_tangents,
    md3_parts_q3_custom, model_material_q3,
};
use crate::render::presets::{RenderSettings, VisualPreset};

// Original W:ET tank & truck `.md3` asset paths (`pak0.pk3`).
const CHURCHILL_HULL_ALLIES: &str = "models/mapobjects/tanks_sd/churchhill.md3";
const CHURCHILL_TURRET_ALLIES: &str = "models/mapobjects/tanks_sd/churchhill_turret.md3";
const CHURCHILL_BROKEN_ALLIES: &str = "models/mapobjects/tanks_sd/churchhill_broken.md3";
const CHURCHILL_HULL_AXIS: &str = "models/mapobjects/tanks_sd/churchhill_oasis.md3";
const CHURCHILL_TURRET_AXIS: &str = "models/mapobjects/tanks_sd/churchhill_turret_oasis.md3";
const CHURCHILL_BROKEN_AXIS: &str = "models/mapobjects/tanks_sd/churchhill_broken_oasis.md3";

const TANK_MG_BASE_MODEL: &str = "models/mapobjects/tanks_sd/mg42nestbase.md3";
const TANK_MG_NEST_MODEL: &str = "models/mapobjects/tanks_sd/mg42nest.md3";
const TANK_MG_AXIS_GUN_MODEL: &str = "models/mapobjects/tanks_sd/mg42.md3";
const TANK_MG_ALLIES_GUN_MODEL: &str = "models/multiplayer/browning/thirdperson.md3";

const TRACK_SHADER_FWD: &str = "models/mapobjects/tanks_sd/bits_forward";
const TRACK_SHADER_BACK: &str = "models/mapobjects/tanks_sd/bits_backward";
const WHEEL_SHADER_FWD: &str = "models/mapobjects/tanks_sd/wheel_forward";
const WHEEL_SHADER_BACK: &str = "models/mapobjects/tanks_sd/wheel_backward";

const BLITZ_BODY_MODEL: &str = "models/mapobjects/blitz_sd/blitzbody.md3";
const BLITZ_DAMAGED_MODEL: &str = "models/mapobjects/blitz_sd/blitzbody_damaged.MD3";
const BLITZ_WHEELS_FRONT_MODEL: &str = "models/mapobjects/blitz_sd/blitzwheelsf.md3";
const BLITZ_WHEELS_BACK_MODEL: &str = "models/mapobjects/blitz_sd/blitzwheelsb.md3";

/// Churchill hull `.md3` bottom sits at `z = -19.9`; lifting by `+20` plants the treads on `z = 0`.
const CHURCHILL_GROUND_OFFSET_ET: glam::Vec3 = glam::Vec3::new(0.0, 0.0, 20.0);
/// Fallback `tag_turret` on `churchhill.md3` when the tag entry is missing.
const CHURCHILL_TAG_TURRET_FALLBACK: glam::Vec3 = glam::Vec3::new(0.05, 0.45, 48.0);
/// Fallback `tag_player` on `churchhill_turret.md3`.
const CHURCHILL_TAG_PLAYER_FALLBACK: glam::Vec3 = glam::Vec3::new(-9.41, 16.81, 3.75);
/// Fallback `tag_mg42nest` on `mg42nestbase.md3`.
const MG42_NEST_TAG_FALLBACK: glam::Vec3 = glam::Vec3::new(0.03, -1.17, 27.98);
/// Fallback `tag_mg42` on `mg42nest.md3`.
const MG42_GUN_TAG_FALLBACK: glam::Vec3 = glam::Vec3::new(35.42, -3.19, 21.66);

/// `blitzbody.md3` spans `x = -1..281` (origin at rear bumper); `-140` centers it on the hull.
pub(super) const BLITZ_CENTER_OFFSET_ET: glam::Vec3 = glam::Vec3::new(-140.0, 0.0, 0.0);
const BLITZ_TAG_WFRONT_FALLBACK: glam::Vec3 = glam::Vec3::new(239.5, 0.8, 20.62);
const BLITZ_TAG_WBACK_FALLBACK: glam::Vec3 = glam::Vec3::new(68.66, 0.81, 20.62);

/// Client-side active [`VehicleDefRegistry`] synchronized from server configstrings
/// (`CS_VEHICLE_DEFS_BASE..CS_VEHICLE_DEFS_END`) and verified against the `sv_pure`-enforced
/// [`etgold_vfs::Vfs`].
#[derive(Resource, Debug, Clone)]
pub struct ClientVehicleDefs {
    /// Active validated vehicle definition registry (`0 = tank`, `1 = transport_truck`,
    /// `2+ = custom`).
    pub registry: Arc<VehicleDefRegistry>,
    /// Monotonic revision bumped whenever [`Self::registry`] is updated.
    pub revision: u64,
    /// Last `(cgame_vehicle_defs_revision, vfs_ptr)` synchronized from `CGameRuntime`.
    synced_key: Option<(u64, usize)>,
}

impl Default for ClientVehicleDefs {
    fn default() -> Self {
        Self {
            registry: Arc::clone(builtin_vehicle_registry()),
            revision: 0,
            synced_key: None,
        }
    }
}

impl ClientVehicleDefs {
    /// Reset back to built-in `tank` and `transport_truck` definitions (e.g. on disconnect).
    pub fn reset_to_builtins(&mut self) {
        self.registry = Arc::clone(builtin_vehicle_registry());
        self.revision = self.revision.wrapping_add(1);
        self.synced_key = None;
    }

    /// Synchronize vehicle definitions from `cgame` and `vfs` whenever the server's
    /// `CS_VEHICLE_DEFS_*` table or mounted VFS changes.
    ///
    /// Reads each referenced `vehicles/<name>.vehicle.toml` through the active `sv_pure`-enforced
    /// `vfs`, verifying its `canonical_vehicle_def_hash` against the server configstring entry.
    /// Returns `true` when the active registry changed.
    pub fn sync_from_cgame(
        &mut self,
        cgame: &mut etgold_cgame::CGameRuntime,
        vfs: Option<&etgold_vfs::Vfs>,
    ) -> bool {
        let vfs_ptr = vfs.map_or(0, |v| std::ptr::from_ref(v) as usize);
        let key = (cgame.state.vehicle_defs_revision, vfs_ptr);
        if self.synced_key == Some(key) {
            return false;
        }
        if !cgame.state.vehicle_def_wire_entries.is_empty()
            && let Some(vfs) = vfs
        {
            // Stock team vehicles (#172) ship embedded rather than in a `.pk3`.
            let report = cgame.load_vehicle_defs(true, |path| {
                vfs.read_text(path).ok().or_else(|| {
                    etgold_physics::vehicle::definition::stock_team_vehicle_def_toml(path)
                        .map(str::to_owned)
                })
            });
            tracing::info!(
                loaded = report.loaded,
                skipped = report.skipped,
                total = cgame.state.vehicle_defs.len(),
                "synchronized data-driven vehicle definitions from VFS"
            );
        }
        self.registry = Arc::clone(&cgame.state.vehicle_defs);
        self.revision = self.revision.wrapping_add(1);
        self.synced_key = Some((cgame.state.vehicle_defs_revision, vfs_ptr));
        true
    }
}

/// One spawned wheel node on a vehicle rig (supporting arbitrary axle counts and steering).
#[derive(Debug, Clone, Copy)]
pub(super) struct SpawnedWheelNode {
    pub(super) entity: Entity,
    pub(super) pivot_bevy: Vec3,
    pub(super) steerable: bool,
}

/// Articulated child subtree for one `.glb` vehicle LOD level under [`SpawnedVehicleRig::root`],
/// toggled via [`Visibility`] instead of despawning/respawning.
#[derive(Debug, Clone)]
pub(super) struct GlbLodBranch {
    pub(super) container: Entity,
    pub(super) turret: Option<Entity>,
    pub(super) barrel: Option<Entity>,
    pub(super) top_mg: Option<Entity>,
    pub(super) wheels: Vec<SpawnedWheelNode>,
    pub(super) hull_mesh_entities: Vec<Entity>,
}

/// Lazily attached LOD0 / LOD1 `.glb` subtrees for one vehicle rig.
#[derive(Debug, Clone)]
pub(super) struct GlbRigLods {
    pub(super) active: VehicleGlbLod,
    pub(super) branches: [Option<GlbLodBranch>; 2],
}

impl GlbRigLods {
    pub(super) const fn slot(lod: VehicleGlbLod) -> usize {
        match lod {
            VehicleGlbLod::Lod0 => 0,
            VehicleGlbLod::Lod1 => 1,
        }
    }

    pub(super) fn active_branch(&self) -> Option<&GlbLodBranch> {
        self.branches[Self::slot(self.active)].as_ref()
    }
}

/// Tracks child entity handles for one spawned Bevy vehicle hierarchy.
#[derive(Debug, Clone)]
pub(super) struct SpawnedVehicleRig {
    pub(super) root: Entity,
    pub(super) def_id: VehicleDefId,
    /// `true` when spawned from `.md3` assets (wreck/team changes respawn the rig so broken hull
    /// models and team camo swap cleanly).
    pub(super) is_stock_md3: bool,
    /// `true` when team changes swap model files.
    pub(super) respawn_on_team: bool,
    /// `.glb` LOD branches toggled via [`Visibility`] (`None` for `.md3` or cuboid).
    pub(super) glb_lods: Option<GlbRigLods>,
    pub(super) turret: Option<Entity>,
    /// Pivot offset of the turret in Bevy Y-up hull space (stock Churchill vs GLB/primitive).
    pub(super) turret_pivot_bevy: Vec3,
    pub(super) barrel: Option<Entity>,
    /// Top-MG rotating yaw node (nested under turret, or directly under hull when hull-mounted /
    /// turretless).
    pub(super) top_mg: Option<Entity>,
    /// `true` when [`Self::top_mg`] is parented directly to [`Self::root`] (hull space) instead of
    /// [`Self::turret`] (e.g. casemate Jagdpanther whose cupola sits on the hull `tag_player`).
    pub(super) top_mg_on_hull: bool,
    /// Optional separate pitch node for the stock MG42 / Browning gun mounted on `mg42nest`.
    pub(super) top_mg_gun: Option<Entity>,
    pub(super) wheels: Vec<SpawnedWheelNode>,
    pub(super) hull_mesh_entities: Vec<Entity>,
    pub(super) track_surfaces: Vec<AnimatedTrackSurface>,
    pub(super) last_hull_yaw: f32,
    pub(super) destroyed: bool,
    pub(super) team_num: i32,
}

/// Presentation-only motion of one rendered vehicle: velocity feed-forward smoothing of
/// its interpolated pose and the cosmetic sprung body hung on it.
#[derive(Debug, Clone, Default)]
pub(super) struct RenderedVehicleMotion {
    pub(super) smoother: VehiclePoseSmoother,
    pub(super) suspension: VehicleSuspensionFx,
}

/// Cached original W:ET `.md3` parts for one `(VehicleType, team_num, destroyed)` variant.
#[derive(Debug, Clone)]
pub(super) struct StockMd3VehicleModel {
    pub(super) hull_parts: Vec<StockSurfacePart>,
    pub(super) hull_offset_bevy: Vec3,
    pub(super) turret_parts: Vec<(Handle<Mesh>, ModelMaterial)>,
    pub(super) turret_pivot_bevy: Vec3,
    pub(super) mg_base_parts: Vec<(Handle<Mesh>, ModelMaterial)>,
    pub(super) mg_base_offset_bevy: Vec3,
    pub(super) mg_nest_parts: Vec<(Handle<Mesh>, ModelMaterial)>,
    pub(super) mg_nest_pivot_bevy: Vec3,
    pub(super) mg_gun_parts: Vec<(Handle<Mesh>, ModelMaterial)>,
    pub(super) mg_gun_pivot_bevy: Vec3,
    /// `true` when the MG base and nest attach directly to the hull root rather than the turret
    /// (e.g. Jagdpanther casemate whose `tag_player` is on the hull roof hatch).
    pub(super) mg_on_hull: bool,
    /// `true` when the turret is a full 360° rotating turret (Churchill) vs a limited-arc
    /// casemate gun mount (Jagdpanther); drives blown-off turret vs slumped-barrel wreck posing.
    pub(super) full_turret: bool,
    /// `[FL, FR, RL, RR]` split wheel meshes & pivots (Opel Blitz).
    pub(super) wheels: [Option<StockWheelPart>; 4],
}

#[derive(Debug, Clone)]
pub(super) struct StockSurfacePart {
    pub(super) mesh: Handle<Mesh>,
    pub(super) material: ModelMaterial,
    /// Optional animated track/cogwheel state `(left_side, forward_mat, backward_mat)`.
    pub(super) track_anim: Option<(bool, ModelMaterial, ModelMaterial)>,
    /// Whether this hull surface casts CSM shadows (`false` for small cogwheels).
    pub(super) casts_shadow: bool,
}

#[derive(Debug, Clone)]
pub(super) struct StockWheelPart {
    pub(super) pivot_bevy: Vec3,
    pub(super) surfaces: Vec<(Handle<Mesh>, ModelMaterial)>,
}

/// Cache key for `.md3` vehicle models (built-in Churchill / Opel Blitz or custom `.md3`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct StockModelKey {
    pub(super) def_id: VehicleDefId,
    pub(super) is_axis: bool,
    pub(super) destroyed: bool,
}

/// Cache key for `.glb` vehicle models per definition, LOD, and intact/wreck state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct GlbModelKey {
    pub(super) def_id: VehicleDefId,
    pub(super) lod: VehicleGlbLod,
    pub(super) destroyed: bool,
}

/// Proportional fallback cuboid meshes generated lazily from a custom [`DynamicVehicleSpec`]'s
/// hull bounds when its declared `.glb`/`.md3` asset is absent from the VFS.
#[derive(Debug, Clone)]
pub(super) struct CustomCuboidMeshes {
    pub(super) hull: Handle<Mesh>,
    pub(super) hull_center_bevy: Vec3,
    pub(super) wheel: Handle<Mesh>,
    pub(super) turret: Option<Handle<Mesh>>,
    pub(super) barrel: Option<Handle<Mesh>>,
}

/// Cached vehicle visuals (original W:ET `.md3`, custom `.md3`/`.glb`, and fallback cuboids).
#[derive(Resource, Default)]
pub struct VehicleVisualAssets {
    initialized: bool,
    mat_neutral: Handle<Q3EnhancedMaterial>,
    mat_axis: Handle<Q3EnhancedMaterial>,
    mat_allies: Handle<Q3EnhancedMaterial>,
    mat_wreck: Handle<Q3EnhancedMaterial>,
    pub(super) mat_dark: Handle<Q3EnhancedMaterial>,
    pub(super) mat_wood: Handle<Q3EnhancedMaterial>,
    pub(super) tank_hull_mesh: Handle<Mesh>,
    pub(super) tank_tread_mesh: Handle<Mesh>,
    pub(super) tank_turret_mesh: Handle<Mesh>,
    pub(super) tank_barrel_mesh: Handle<Mesh>,
    pub(super) tank_mg_mesh: Handle<Mesh>,
    pub(super) truck_cab_mesh: Handle<Mesh>,
    pub(super) truck_bed_mesh: Handle<Mesh>,
    pub(super) truck_wheel_mesh: Handle<Mesh>,
    pub(super) wreck_kit: VehicleWreckKit,
    custom_cuboids: HashMap<VehicleDefId, CustomCuboidMeshes>,
    pub(super) spawned: HashMap<i32, SpawnedVehicleRig>,
    /// Stock or custom `.md3` vehicle rigs from VFS, keyed by `(def_id, is_axis, destroyed)`.
    pub(super) stock_md3: HashMap<StockModelKey, Option<Arc<StockMd3VehicleModel>>>,
    /// glTF vehicle models (`*_lod0.glb` / `*_lod1.glb` / `damaged_model`) per `(def_id, lod,
    /// destroyed)`, read from the VFS of [`Self::gpu_state`].
    pub(super) glb: HashMap<GlbModelKey, Option<Arc<VehicleGlbModel>>>,
    /// `(vfs_key, map_ptr, texture_epoch, preset, defs_ptr)` that cached GPU vehicle
    /// materials/meshes were built against; any change clears caches and respawns active rigs.
    gpu_state: Option<(usize, usize, u64, VisualPreset, usize)>,
    /// Presentation motion per networked vehicle (survives rig respawns / LOD swaps).
    pub(super) motion: HashMap<i32, RenderedVehicleMotion>,
    /// cgame render time (ms, with sub-ms fraction) of the previous synced frame.
    pub(super) last_render_time_ms: Option<f64>,
}

impl VehicleVisualAssets {
    /// Invalidates cached GPU vehicle materials/meshes whenever the VFS, loaded map,
    /// `TextureCache::epoch()` (`vid_restart`), or [`VisualPreset`] changes, returning any
    /// spawned vehicle root entities that must be despawned so they rebuild cleanly.
    pub fn sync_gpu_state(
        &mut self,
        vfs_key: usize,
        map_ptr: usize,
        texture_epoch: u64,
        preset: VisualPreset,
    ) -> Vec<Entity> {
        self.sync_gpu_state_with_defs(vfs_key, map_ptr, texture_epoch, preset, 0)
    }

    /// [`Self::sync_gpu_state`] additionally keyed on the active [`VehicleDefRegistry`] pointer so
    /// newly loaded server vehicle definitions cleanly rebuild vehicle rigs.
    pub fn sync_gpu_state_with_defs(
        &mut self,
        vfs_key: usize,
        map_ptr: usize,
        texture_epoch: u64,
        preset: VisualPreset,
        defs_ptr: usize,
    ) -> Vec<Entity> {
        let next = (vfs_key, map_ptr, texture_epoch, preset, defs_ptr);
        let Some(prev) = self.gpu_state else {
            self.gpu_state = Some(next);
            return Vec::new();
        };
        if prev == next {
            return Vec::new();
        }
        self.gpu_state = Some(next);
        self.stock_md3.clear();
        self.glb.clear();
        self.custom_cuboids.clear();
        if prev.0 != vfs_key || prev.1 != map_ptr {
            self.motion.clear();
            self.last_render_time_ms = None;
        }
        self.spawned.drain().map(|(_, rig)| rig.root).collect()
    }

    pub(super) fn ensure_initialized(
        &mut self,
        meshes: &mut Assets<Mesh>,
        materials: &mut Assets<StandardMaterial>,
        q3_materials: &mut Assets<Q3EnhancedMaterial>,
        settings: &RenderSettings,
    ) {
        if self.initialized {
            return;
        }
        self.initialized = true;
        self.mat_neutral = q3_materials.add(plain_q3_material(
            StandardMaterial {
                base_color: Color::srgb(0.36, 0.38, 0.32),
                metallic: 0.3,
                perceptual_roughness: 0.72,
                reflectance: 0.14,
                ..default()
            },
            settings,
        ));
        self.mat_axis = q3_materials.add(plain_q3_material(
            StandardMaterial {
                base_color: Color::srgb(0.34, 0.36, 0.38),
                metallic: 0.35,
                perceptual_roughness: 0.68,
                reflectance: 0.14,
                ..default()
            },
            settings,
        ));
        self.mat_allies = q3_materials.add(plain_q3_material(
            StandardMaterial {
                base_color: Color::srgb(0.28, 0.35, 0.24),
                metallic: 0.30,
                perceptual_roughness: 0.74,
                reflectance: 0.14,
                ..default()
            },
            settings,
        ));
        self.mat_wreck = q3_materials.add(plain_q3_material(
            StandardMaterial {
                base_color: Color::srgb(0.08, 0.075, 0.075),
                metallic: 0.12,
                perceptual_roughness: 0.96,
                reflectance: 0.06,
                ..default()
            },
            settings,
        ));
        self.mat_dark = q3_materials.add(plain_q3_material(
            StandardMaterial {
                base_color: Color::srgb(0.16, 0.17, 0.18),
                metallic: 0.55,
                perceptual_roughness: 0.55,
                reflectance: 0.18,
                ..default()
            },
            settings,
        ));
        self.mat_wood = q3_materials.add(plain_q3_material(
            StandardMaterial {
                base_color: Color::srgb(0.42, 0.32, 0.21),
                metallic: 0.05,
                perceptual_roughness: 0.88,
                reflectance: 0.10,
                ..default()
            },
            settings,
        ));

        // Dimensions match TANK_SPEC / TRANSPORT_TRUCK_SPEC in Bevy Y-up (+X length, +Y height, +Z width).
        self.tank_hull_mesh = meshes.add(Cuboid::new(186.0, 44.0, 76.0));
        self.tank_tread_mesh = meshes.add(Cuboid::new(184.0, 38.0, 18.0));
        self.tank_turret_mesh = meshes.add(Cuboid::new(82.0, 30.0, 68.0));
        self.tank_barrel_mesh = meshes.add(Cuboid::new(92.0, 9.0, 9.0));
        self.tank_mg_mesh = meshes.add(Cuboid::new(42.0, 6.0, 6.0));

        self.truck_cab_mesh = meshes.add(Cuboid::new(82.0, 50.0, 72.0));
        self.truck_bed_mesh = meshes.add(Cuboid::new(124.0, 28.0, 82.0));
        let r = TRANSPORT_TRUCK_SPEC.wheel_radius;
        self.truck_wheel_mesh = meshes.add(Cuboid::new(r * 2.0, r * 2.0, 15.0));
        self.wreck_kit = VehicleWreckKit::build(meshes, materials);
    }

    pub(super) fn body_material(
        &self,
        team_num: i32,
        destroyed: bool,
    ) -> Handle<Q3EnhancedMaterial> {
        if destroyed {
            self.mat_wreck.clone()
        } else {
            match team_num {
                1 => self.mat_axis.clone(),
                2 => self.mat_allies.clone(),
                _ => self.mat_neutral.clone(),
            }
        }
    }

    pub(super) fn custom_cuboid_meshes(
        &mut self,
        def_id: VehicleDefId,
        spec: &DynamicVehicleSpec,
        meshes: &mut Assets<Mesh>,
    ) -> CustomCuboidMeshes {
        self.custom_cuboids
            .entry(def_id)
            .or_insert_with(|| {
                let ext = (spec.hull_maxs - spec.hull_mins).max(glam::Vec3::splat(16.0));
                let hull_h = (spec.deck_height - spec.ground_clearance)
                    .clamp(14.0, ext.z)
                    .max(14.0);
                let hull_center_et = glam::Vec3::new(
                    (spec.hull_mins.x + spec.hull_maxs.x) * 0.5,
                    (spec.hull_mins.y + spec.hull_maxs.y) * 0.5,
                    spec.ground_clearance + hull_h * 0.5,
                );
                // Bevy Y-up: +X length, +Y height, +Z width.
                let hull = meshes.add(Cuboid::new(ext.x, hull_h, ext.y));
                let r = spec.wheel_radius.clamp(6.0, 48.0);
                let wheel = meshes.add(Cuboid::new(r * 2.0, r * 2.0, (r * 0.75).clamp(6.0, 20.0)));
                let turret = (spec.turret_slew_deg_per_sec > 0.0).then(|| {
                    let t_len = (spec.superstructure_half_length * 1.4).clamp(32.0, ext.x * 0.6);
                    let t_w = (ext.y * 0.55).clamp(24.0, ext.y);
                    let t_h = (spec.hull_maxs.z - spec.deck_height).clamp(16.0, 48.0);
                    meshes.add(Cuboid::new(t_len, t_h, t_w))
                });
                let barrel = (spec.main_cannon_damage > 0).then(|| {
                    let b_len = spec.cannon_muzzle_offset.x.abs().clamp(36.0, 140.0);
                    meshes.add(Cuboid::new(b_len, 8.0, 8.0))
                });
                CustomCuboidMeshes {
                    hull,
                    hull_center_bevy: et_to_bevy_pos(hull_center_et),
                    wheel,
                    turret,
                    barrel,
                }
            })
            .clone()
    }
}

/// Articulation group a glTF vehicle primitive belongs to (by its node name).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum RigGroup {
    Hull,
    Turret,
    Barrel,
    TopMg,
    TrackLeft,
    TrackRight,
    Wheel { index: usize, steerable: bool },
}

/// Classify a glTF node name against a [`VehicleRenderDef`]'s declared articulation node names
/// (falling back to canonical `"turret"`, `"barrel"`, `"top_mg_mount"`, `"wheel_fl/fr/rl/rr"`).
pub(super) fn classify_glb_node(node_name: &str, render: &VehicleRenderDef) -> RigGroup {
    let turret_name = render.turret_node.as_deref().unwrap_or("turret");
    if node_name.eq_ignore_ascii_case(turret_name) {
        return RigGroup::Turret;
    }
    let barrel_name = render.barrel_node.as_deref().unwrap_or("barrel");
    if node_name.eq_ignore_ascii_case(barrel_name) {
        return RigGroup::Barrel;
    }
    let top_mg_name = render.top_mg_node.as_deref().unwrap_or("top_mg_mount");
    if node_name.eq_ignore_ascii_case(top_mg_name) {
        return RigGroup::TopMg;
    }
    if !render.wheel_nodes.is_empty() {
        if let Some(index) = render
            .wheel_nodes
            .iter()
            .position(|w| w.eq_ignore_ascii_case(node_name))
        {
            let steerable = render
                .steerable_wheel_nodes
                .iter()
                .any(|s| s.eq_ignore_ascii_case(node_name));
            return RigGroup::Wheel { index, steerable };
        }
    } else {
        match node_name.to_ascii_lowercase().as_str() {
            "wheel_fl" => {
                return RigGroup::Wheel {
                    index: 0,
                    steerable: true,
                };
            }
            "wheel_fr" => {
                return RigGroup::Wheel {
                    index: 1,
                    steerable: true,
                };
            }
            "wheel_rl" => {
                return RigGroup::Wheel {
                    index: 2,
                    steerable: false,
                };
            }
            "wheel_rr" => {
                return RigGroup::Wheel {
                    index: 3,
                    steerable: false,
                };
            }
            _ => {}
        }
    }
    if render
        .track_nodes
        .iter()
        .any(|t| t.eq_ignore_ascii_case(node_name))
    {
        let lower = node_name.to_ascii_lowercase();
        let left_side = lower.contains("left") || lower.ends_with("_l") || lower.ends_with("-l");
        return if left_side {
            RigGroup::TrackLeft
        } else {
            RigGroup::TrackRight
        };
    }
    RigGroup::Hull
}

/// One mesh of a glTF vehicle model, re-centred on its articulation pivot.
#[derive(Debug, Clone)]
pub(super) struct GlbRigPart {
    pub(super) group: RigGroup,
    pub(super) mesh: Handle<Mesh>,
    pub(super) material: Handle<Q3EnhancedMaterial>,
    /// Painted body panel (team tint / wreck swap).
    pub(super) body: bool,
}

/// One articulated wheel hub extracted from a glTF vehicle model.
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct GlbWheelPivot {
    pub(super) pivot_bevy: Option<Vec3>,
    pub(super) steerable: bool,
}

/// A glTF vehicle model split into articulated parts.
#[derive(Debug, Clone, Default)]
pub(super) struct VehicleGlbModel {
    pub(super) parts: Vec<GlbRigPart>,
    /// Wheel pivots (Bevy Y-up, model space) indexed by `RigGroup::Wheel { index, .. }`.
    pub(super) wheel_pivots: Vec<GlbWheelPivot>,
}

/// Wreck look for a textured vehicle material: heavily charred, soot-blackened and matte.
fn scorch_textured_material(mat: &mut StandardMaterial) {
    let c = mat.base_color.to_linear();
    mat.base_color = Color::linear_rgba(
        c.red * 0.13 + 0.004,
        c.green * 0.115 + 0.003,
        c.blue * 0.105 + 0.003,
        c.alpha,
    );
    mat.metallic = 0.0;
    mat.perceptual_roughness = mat.perceptual_roughness.max(0.94);
    mat.reflectance = mat.reflectance.min(0.08);
}

/// Clones a Q3 / standard [`ModelMaterial`] and scorches it into charred matte soot for destroyed
/// `.md3` vehicle wrecks without mutating the intact cached template.
fn scorch_model_material(mat: &ModelMaterial, ctx: &mut Q3ModelAssetCtx<'_>) -> ModelMaterial {
    match mat {
        ModelMaterial::Standard(h) => {
            if let Some(mut m) = ctx.materials.get(h).cloned() {
                scorch_textured_material(&mut m);
                ModelMaterial::Standard(ctx.materials.add(m))
            } else {
                mat.clone()
            }
        }
        ModelMaterial::Enhanced(h) => {
            if let Some(mut m) = ctx.q3_materials.get(h).cloned() {
                scorch_textured_material(&mut m.base);
                ModelMaterial::Enhanced(ctx.q3_materials.add(m))
            } else {
                mat.clone()
            }
        }
    }
}

/// Stock texture for a glTF material named with a Q3 shader / texture path (`textures/...`,
/// `models/...`): the shader's first image stage, else the name itself as a texture path.
fn vehicle_q3_named_texture(
    m: &etgold_models::GlbMaterial,
    ctx: &mut Q3ModelAssetCtx<'_>,
) -> Option<Handle<Image>> {
    let name = m
        .name
        .as_deref()
        .map(str::trim)
        .filter(|n| crate::render::egw_world::stock::is_q3_material_name(n))?;
    let vfs = ctx.vfs?;
    let path = ctx
        .shaders
        .and_then(|shaders| crate::render::egw_world::stock::shader_image_path(shaders, name))
        .unwrap_or_else(|| name.to_owned());
    ctx.textures.load_diffuse_if_present(
        vfs,
        ctx.images,
        &path,
        false,
        crate::render::image_quality::TextureLoadFlags::default(),
    )
}

impl StockMd3VehicleModel {
    pub(super) fn load_for_paths(
        paths: &ResolvedVehicleRenderPaths,
        spec: &DynamicVehicleSpec,
        is_axis: bool,
        destroyed: bool,
        ctx: &mut Q3ModelAssetCtx<'_>,
    ) -> Option<Self> {
        let vfs = ctx.vfs?;
        if let Some(legacy) = paths.legacy_stock_type {
            let hull = paths.stock_rig_hull.as_deref();
            return match legacy {
                VehicleType::Tank => Self::load_churchill(
                    vfs,
                    is_axis,
                    destroyed,
                    hull,
                    paths.stock_rig_turret.as_deref(),
                    ctx,
                ),
                VehicleType::TransportTruck => Self::load_blitz(vfs, destroyed, hull, ctx),
            };
        }
        let hull_path = paths.custom_md3_hull.as_deref()?;
        Self::load_custom_md3(
            vfs,
            hull_path,
            paths.custom_md3_turret.as_deref(),
            spec,
            is_axis,
            destroyed,
            ctx,
        )
    }

    fn load_custom_md3(
        vfs: &etgold_vfs::Vfs,
        hull_path: &str,
        turret_path: Option<&str>,
        spec: &DynamicVehicleSpec,
        is_axis: bool,
        destroyed: bool,
        ctx: &mut Q3ModelAssetCtx<'_>,
    ) -> Option<Self> {
        let hull_md3 = Md3Model::load_from_vfs(vfs, hull_path).ok()?;
        let raw_hull_parts: Vec<_> = md3_parts_q3_custom(&hull_md3, 0, None, None, ctx);
        let hull_parts: Vec<StockSurfacePart> = raw_hull_parts
            .into_iter()
            .map(|(_, mesh, material)| {
                let material = if destroyed {
                    scorch_model_material(&material, ctx)
                } else {
                    material
                };
                StockSurfacePart {
                    mesh,
                    material,
                    track_anim: None,
                    casts_shadow: true,
                }
            })
            .collect();
        if hull_parts.is_empty() {
            return None;
        }
        let tag_turret = hull_md3
            .tag("tag_turret", 0)
            .map_or(spec.turret_pivot_local, |t| t.origin);
        let turret_pivot_bevy = et_to_bevy_pos(tag_turret);
        let turret_md3 = turret_path.and_then(|tp| Md3Model::load_from_vfs(vfs, tp).ok());
        let raw_turret_parts: Vec<_> = turret_md3
            .as_ref()
            .map(|m| md3_parts_q3_custom(m, 0, None, None, ctx))
            .unwrap_or_default();
        let turret_parts: Vec<(Handle<Mesh>, ModelMaterial)> = raw_turret_parts
            .into_iter()
            .map(|(_, mesh, mat)| {
                let mat = if destroyed {
                    scorch_model_material(&mat, ctx)
                } else {
                    mat
                };
                (mesh, mat)
            })
            .collect();
        // Top MG nest (`mg42nestbase` + `mg42nest` + `mg42` / `browning`): prefer `tag_player` on
        // the turret when present, else `tag_player` on the hull (casemate tank destroyer like the
        // stock W:ET Jagdpanther whose cupola sits on the roof hatch instead of the front gun
        // mantlet), falling back to `[weapons.top_mg] pivot_offset`.
        let mg = if !destroyed && spec.top_mg_damage > 0 {
            StockMgNest::load(vfs, is_axis, ctx)
        } else {
            StockMgNest::default()
        };
        let turret_tag_player = turret_md3
            .as_ref()
            .and_then(|m| m.tag("tag_player", 0))
            .map(|t| t.origin);
        let hull_tag_player = hull_md3.tag("tag_player", 0).map(|t| t.origin);
        let spec_mg_on_hull = spec
            .seats
            .iter()
            .find(|s| s.role == etgold_physics::SeatRole::Gunner)
            .is_some_and(|s| !s.attached_to_turret);
        let (mg_on_hull, mg_base_et, mg_nest_pivot_et) = if let Some(tp) = turret_tag_player {
            (false, tp, tp + mg.nest_tag)
        } else if let Some(tp) = hull_tag_player {
            (true, tp, tp + mg.nest_tag)
        } else {
            let pivot = spec.top_mg_pivot_offset;
            (
                spec_mg_on_hull || turret_parts.is_empty(),
                pivot - mg.nest_tag,
                pivot,
            )
        };
        tracing::info!(
            %hull_path,
            hull_surfs = hull_parts.len(),
            turret_surfs = turret_parts.len(),
            mg_surfs = mg.gun_parts.len(),
            mg_on_hull,
            "loaded custom .md3 vehicle model"
        );
        Some(Self {
            hull_parts,
            hull_offset_bevy: Vec3::ZERO,
            turret_parts,
            turret_pivot_bevy,
            mg_base_parts: mg.base_parts,
            mg_base_offset_bevy: et_to_bevy_pos(mg_base_et),
            mg_nest_parts: mg.nest_parts,
            mg_nest_pivot_bevy: et_to_bevy_pos(mg_nest_pivot_et),
            mg_gun_parts: mg.gun_parts,
            mg_gun_pivot_bevy: et_to_bevy_pos(mg.gun_tag),
            mg_on_hull,
            full_turret: !spec_mg_on_hull && spec.turret_slew_deg_per_sec > 0.0,
            wheels: [None, None, None, None],
        })
    }

    /// Articulated stock Churchill; `hull_override` / `turret_override` are the definition's team
    /// (or wreck) `.md3` paths (identical to the stock ones for the built-in `tank`).
    fn load_churchill(
        vfs: &etgold_vfs::Vfs,
        is_axis: bool,
        destroyed: bool,
        hull_override: Option<&str>,
        turret_override: Option<&str>,
        ctx: &mut Q3ModelAssetCtx<'_>,
    ) -> Option<Self> {
        let hull_path = hull_override.unwrap_or(match (is_axis, destroyed) {
            (true, false) => CHURCHILL_HULL_AXIS,
            (true, true) => CHURCHILL_BROKEN_AXIS,
            (false, false) => CHURCHILL_HULL_ALLIES,
            (false, true) => CHURCHILL_BROKEN_ALLIES,
        });
        let hull_md3 = Md3Model::load_from_vfs(vfs, hull_path)
            .or_else(|_| {
                Md3Model::load_from_vfs(
                    vfs,
                    if destroyed {
                        CHURCHILL_BROKEN_ALLIES
                    } else {
                        CHURCHILL_HULL_ALLIES
                    },
                )
            })
            .ok()?;

        let tag_turret = hull_md3
            .tag("tag_turret", 0)
            .map_or(CHURCHILL_TAG_TURRET_FALLBACK, |t| t.origin);
        let turret_pivot_bevy = et_to_bevy_pos(tag_turret + CHURCHILL_GROUND_OFFSET_ET);

        let track_fwd = model_material_q3(ctx, TRACK_SHADER_FWD);
        let track_back = model_material_q3(ctx, TRACK_SHADER_BACK);
        let wheel_fwd = model_material_q3(ctx, WHEEL_SHADER_FWD);
        let wheel_back = model_material_q3(ctx, WHEEL_SHADER_BACK);

        let raw_hull_parts = md3_parts_q3_custom(&hull_md3, 0, None, None, ctx);
        let mut hull_parts = Vec::new();
        for (surf_idx, mesh, material) in raw_hull_parts {
            let sname = hull_md3
                .surfaces
                .get(surf_idx)
                .map_or("", |s| s.name.as_str())
                .to_ascii_lowercase();
            let track_anim = if !destroyed && sname.contains("tracks") {
                let left = sname.ends_with("-l") || sname.contains("left");
                track_fwd
                    .clone()
                    .zip(track_back.clone())
                    .map(|(f, b)| (left, f, b))
            } else if !destroyed && sname.contains("cogwheels") {
                let left = sname.ends_with("-l") || sname.contains("left");
                wheel_fwd
                    .clone()
                    .zip(wheel_back.clone())
                    .map(|(f, b)| (left, f, b))
            } else {
                None
            };
            let material = if destroyed {
                scorch_model_material(&material, ctx)
            } else {
                material
            };
            let casts_shadow = !sname.contains("cogwheels");
            hull_parts.push(StockSurfacePart {
                mesh,
                material,
                track_anim,
                casts_shadow,
            });
        }
        if hull_parts.is_empty() {
            return None;
        }

        let turret_path = turret_override.unwrap_or(if is_axis {
            CHURCHILL_TURRET_AXIS
        } else {
            CHURCHILL_TURRET_ALLIES
        });
        let turret_md3 = Md3Model::load_from_vfs(vfs, turret_path)
            .or_else(|_| Md3Model::load_from_vfs(vfs, CHURCHILL_TURRET_ALLIES))
            .ok();
        let raw_turret_parts: Vec<_> = turret_md3
            .as_ref()
            .map(|m| md3_parts_q3_custom(m, 0, None, None, ctx))
            .unwrap_or_default();
        let turret_parts: Vec<(Handle<Mesh>, ModelMaterial)> = raw_turret_parts
            .into_iter()
            .map(|(_, mesh, mat)| {
                let mat = if destroyed {
                    scorch_model_material(&mat, ctx)
                } else {
                    mat
                };
                (mesh, mat)
            })
            .collect();

        // Destroyed Churchill wreck displays the scorched broken hull with its charred turret
        // blown askew off the turret ring (no active MG nest).
        if destroyed {
            tracing::info!(
                %hull_path,
                parts = hull_parts.len(),
                turret_surfs = turret_parts.len(),
                "loaded scorched W:ET tank wreck"
            );
            return Some(Self {
                hull_parts,
                hull_offset_bevy: et_to_bevy_pos(CHURCHILL_GROUND_OFFSET_ET),
                turret_parts,
                turret_pivot_bevy,
                mg_base_parts: Vec::new(),
                mg_base_offset_bevy: Vec3::ZERO,
                mg_nest_parts: Vec::new(),
                mg_nest_pivot_bevy: Vec3::ZERO,
                mg_gun_parts: Vec::new(),
                mg_gun_pivot_bevy: Vec3::ZERO,
                mg_on_hull: false,
                full_turret: true,
                wheels: [None, None, None, None],
            });
        }

        let tag_player = turret_md3
            .as_ref()
            .and_then(|m| m.tag("tag_player", 0))
            .map_or(CHURCHILL_TAG_PLAYER_FALLBACK, |t| t.origin);

        // Top-mounted MG nest (`mg42nestbase` + `mg42nest` + `mg42` / `browning`).
        let mg = StockMgNest::load(vfs, is_axis, ctx);

        tracing::info!(
            %hull_path,
            %turret_path,
            gun_path = mg.gun_path,
            hull_surfs = hull_parts.len(),
            turret_surfs = turret_parts.len(),
            "loaded original W:ET Churchill tank model"
        );
        Some(Self {
            hull_parts,
            hull_offset_bevy: et_to_bevy_pos(CHURCHILL_GROUND_OFFSET_ET),
            turret_parts,
            turret_pivot_bevy,
            mg_base_parts: mg.base_parts,
            mg_base_offset_bevy: et_to_bevy_pos(tag_player),
            mg_nest_parts: mg.nest_parts,
            mg_nest_pivot_bevy: et_to_bevy_pos(tag_player + mg.nest_tag),
            mg_gun_parts: mg.gun_parts,
            mg_gun_pivot_bevy: et_to_bevy_pos(mg.gun_tag),
            mg_on_hull: false,
            full_turret: true,
            wheels: [None, None, None, None],
        })
    }

    /// Articulated stock Opel Blitz; `body_override` is the definition's team (or wreck) body
    /// `.md3` (e.g. the flatbed `blitzbody2.md3` of the Allied truck, #172).
    fn load_blitz(
        vfs: &etgold_vfs::Vfs,
        destroyed: bool,
        body_override: Option<&str>,
        ctx: &mut Q3ModelAssetCtx<'_>,
    ) -> Option<Self> {
        let body_path = body_override.unwrap_or(if destroyed {
            BLITZ_DAMAGED_MODEL
        } else {
            BLITZ_BODY_MODEL
        });
        let body_md3 = Md3Model::load_from_vfs(vfs, body_path)
            .or_else(|_| Md3Model::load_from_vfs(vfs, BLITZ_BODY_MODEL))
            .ok()?;

        // Original `blitz_sd_windows` is an opaque envmap+diffuse shader because 2003 W:ET never
        // had a seated driver or cab interior. Swap it to translucent tinted automotive glass on
        // intact trucks (and omit shattered glass on destroyed wrecks), then add the cab interior
        // (`blitz_cab_interior.glb`: liner, dash, gauges, steering wheel, controls, bench seat) so
        // a seated driver is clearly visible through the windshield and side windows.
        let glass_mat = (!destroyed).then(|| {
            ModelMaterial::Enhanced(ctx.q3_materials.add(plain_q3_material(
                StandardMaterial {
                    // Subtle WWII automotive glass tint with restrained specular reflectance so
                    // HDR sky IBL doesn't wash out the cab interior or seated driver while still
                    // catching a crisp grazing glass sheen from outside and inside.
                    base_color: Color::srgba(0.32, 0.44, 0.48, 0.13),
                    perceptual_roughness: 0.10,
                    metallic: 0.0,
                    reflectance: 0.18,
                    alpha_mode: AlphaMode::Blend,
                    cull_mode: None,
                    double_sided: true,
                    ..default()
                },
                ctx.settings,
            )))
        });

        let mut hull_parts: Vec<StockSurfacePart> = Vec::new();
        let mut window_parts: Vec<StockSurfacePart> = Vec::new();
        let mut cab_liner_eval: Option<EvaluatedMesh> = None;

        let raw_body_parts = md3_parts_q3_custom(&body_md3, 0, None, None, ctx);
        for (surf_idx, mesh, material) in raw_body_parts {
            let surf_name = body_md3
                .surfaces
                .get(surf_idx)
                .map_or("", |s| s.name.as_str());
            if surf_name.eq_ignore_ascii_case("windows") {
                if let Some(glass) = &glass_mat {
                    window_parts.push(StockSurfacePart {
                        mesh,
                        material: glass.clone(),
                        track_anim: None,
                        casts_shadow: false,
                    });
                }
                continue;
            }
            if destroyed
                && surf_name.eq_ignore_ascii_case("cab")
                && let Ok(eval) = body_md3.evaluate_surface(surf_idx, 0, 0, 0.0)
            {
                cab_liner_eval = super::blitz_cab::build_blitz_cab_liner(&eval);
            }
            let material = if destroyed {
                scorch_model_material(&material, ctx)
            } else {
                material
            };
            hull_parts.push(StockSurfacePart {
                mesh,
                material,
                track_anim: None,
                casts_shadow: true,
            });
        }
        if hull_parts.is_empty() {
            return None;
        }

        super::blitz_cab::append_blitz_cab_interior(
            &mut hull_parts,
            cab_liner_eval.as_ref(),
            destroyed,
            ctx,
        );
        hull_parts.extend(window_parts);

        let tag_wfront = body_md3
            .tag("tag_wfront", 0)
            .map_or(BLITZ_TAG_WFRONT_FALLBACK, |t| t.origin);
        let tag_wback = body_md3
            .tag("tag_wback", 0)
            .map_or(BLITZ_TAG_WBACK_FALLBACK, |t| t.origin);

        let (fl, fr) = load_split_wheel_axle(
            vfs,
            BLITZ_WHEELS_FRONT_MODEL,
            tag_wfront + BLITZ_CENTER_OFFSET_ET,
            destroyed,
            ctx,
        );
        let (rl, rr) = load_split_wheel_axle(
            vfs,
            BLITZ_WHEELS_BACK_MODEL,
            tag_wback + BLITZ_CENTER_OFFSET_ET,
            destroyed,
            ctx,
        );

        tracing::info!(
            %body_path,
            hull_surfs = hull_parts.len(),
            "loaded original W:ET Opel Blitz truck model"
        );
        Some(Self {
            hull_parts,
            hull_offset_bevy: et_to_bevy_pos(BLITZ_CENTER_OFFSET_ET),
            turret_parts: Vec::new(),
            turret_pivot_bevy: Vec3::ZERO,
            mg_base_parts: Vec::new(),
            mg_base_offset_bevy: Vec3::ZERO,
            mg_nest_parts: Vec::new(),
            mg_nest_pivot_bevy: Vec3::ZERO,
            mg_gun_parts: Vec::new(),
            mg_gun_pivot_bevy: Vec3::ZERO,
            mg_on_hull: false,
            full_turret: false,
            wheels: [fl, fr, rl, rr],
        })
    }
}

/// Stock W:ET top-MG nest parts (`mg42nestbase` + `mg42nest` + `mg42` / `browning`).
#[derive(Default)]
struct StockMgNest {
    base_parts: Vec<(Handle<Mesh>, ModelMaterial)>,
    /// `tag_mg42nest` on the base: nest yaw pivot relative to the base origin (ET Z-up).
    nest_tag: glam::Vec3,
    nest_parts: Vec<(Handle<Mesh>, ModelMaterial)>,
    /// `tag_mg42` on the nest: gun pitch pivot relative to the nest pivot (ET Z-up).
    gun_tag: glam::Vec3,
    gun_parts: Vec<(Handle<Mesh>, ModelMaterial)>,
    gun_path: &'static str,
}

impl StockMgNest {
    fn load(vfs: &etgold_vfs::Vfs, is_axis: bool, ctx: &mut Q3ModelAssetCtx<'_>) -> Self {
        let base_md3 = Md3Model::load_from_vfs(vfs, TANK_MG_BASE_MODEL).ok();
        let nest_tag = base_md3
            .as_ref()
            .and_then(|m| m.tag("tag_mg42nest", 0))
            .map_or(MG42_NEST_TAG_FALLBACK, |t| t.origin);
        let base_parts = md3_mesh_parts(base_md3.as_ref(), ctx);

        let nest_md3 = Md3Model::load_from_vfs(vfs, TANK_MG_NEST_MODEL).ok();
        let gun_tag = nest_md3
            .as_ref()
            .and_then(|m| m.tag("tag_mg42", 0))
            .map_or(MG42_GUN_TAG_FALLBACK, |t| t.origin);
        let nest_parts = md3_mesh_parts(nest_md3.as_ref(), ctx);

        let gun_path = if is_axis {
            TANK_MG_AXIS_GUN_MODEL
        } else {
            TANK_MG_ALLIES_GUN_MODEL
        };
        let gun_md3 = Md3Model::load_from_vfs(vfs, gun_path)
            .or_else(|_| Md3Model::load_from_vfs(vfs, TANK_MG_AXIS_GUN_MODEL))
            .ok();
        let gun_parts = md3_mesh_parts(gun_md3.as_ref(), ctx);

        Self {
            base_parts,
            nest_tag,
            nest_parts,
            gun_tag,
            gun_parts,
            gun_path,
        }
    }
}

/// Frame-0 meshes and Q3 materials of an optional `.md3`.
fn md3_mesh_parts(
    md3: Option<&Md3Model>,
    ctx: &mut Q3ModelAssetCtx<'_>,
) -> Vec<(Handle<Mesh>, ModelMaterial)> {
    md3.map(|m| {
        md3_parts_q3_custom(m, 0, None, None, ctx)
            .into_iter()
            .map(|(_, mesh, mat)| (mesh, mat))
            .collect()
    })
    .unwrap_or_default()
}

/// Split a dual-wheel Opel Blitz axle `.md3` (`blitzwheelsf.md3` / `blitzwheelsb.md3`) across
/// `et_y = 0` into independent left (`y > 0`) and right (`y <= 0`) wheel meshes re-centered on
/// their respective wheel hubs so front wheels can steer and spin independently.
fn load_split_wheel_axle(
    vfs: &etgold_vfs::Vfs,
    path: &str,
    axle_origin_et: glam::Vec3,
    destroyed: bool,
    ctx: &mut Q3ModelAssetCtx<'_>,
) -> (Option<StockWheelPart>, Option<StockWheelPart>) {
    let Ok(md3) = Md3Model::load_from_vfs(vfs, path) else {
        return (None, None);
    };
    let mut left_surfs: Vec<(EvaluatedMesh, ModelMaterial)> = Vec::new();
    let mut right_surfs: Vec<(EvaluatedMesh, ModelMaterial)> = Vec::new();

    for idx in 0..md3.surfaces.len() {
        let Ok(eval) = md3.evaluate_surface(idx, 0, 0, 0.0) else {
            continue;
        };
        let Some(shader) = md3.resolve_shader(idx, None) else {
            continue;
        };
        let Some(material) = model_material_q3(ctx, shader) else {
            continue;
        };
        let material = if destroyed {
            scorch_model_material(&material, ctx)
        } else {
            material
        };
        let (l_mesh, r_mesh) = split_evaluated_mesh_by_y(&eval);
        if !l_mesh.indices.is_empty() {
            left_surfs.push((l_mesh, material.clone()));
        }
        if !r_mesh.indices.is_empty() {
            right_surfs.push((r_mesh, material));
        }
    }

    let build_side = |surfs: Vec<(EvaluatedMesh, ModelMaterial)>,
                      ctx: &mut Q3ModelAssetCtx<'_>|
     -> Option<StockWheelPart> {
        if surfs.is_empty() {
            return None;
        }
        let mut lo = glam::Vec3::splat(f32::INFINITY);
        let mut hi = glam::Vec3::splat(f32::NEG_INFINITY);
        for (eval, _) in &surfs {
            for &p in &eval.positions {
                lo = lo.min(p);
                hi = hi.max(p);
            }
        }
        if !lo.is_finite() || !hi.is_finite() {
            return None;
        }
        let center = (lo + hi) * 0.5;
        let surfaces = surfs
            .into_iter()
            .map(|(mut eval, mat)| {
                for p in &mut eval.positions {
                    *p -= center;
                }
                let needs_tangents = mat.needs_tangents(ctx.materials, ctx.q3_materials);
                let mesh = evaluated_static_mesh_to_bevy_mesh(&eval, needs_tangents);
                (ctx.meshes.add(mesh), mat)
            })
            .collect();
        Some(StockWheelPart {
            pivot_bevy: et_to_bevy_pos(axle_origin_et + center),
            surfaces,
        })
    };

    let left = build_side(left_surfs, ctx);
    let right = build_side(right_surfs, ctx);
    (left, right)
}

/// Partition an evaluated ET-space mesh into `y > 0` (left) and `y <= 0` (right) triangles.
fn split_evaluated_mesh_by_y(eval: &EvaluatedMesh) -> (EvaluatedMesh, EvaluatedMesh) {
    let mut left = EvaluatedMesh {
        positions: Vec::new(),
        normals: Vec::new(),
        uvs: Vec::new(),
        indices: Vec::new(),
    };
    let mut right = EvaluatedMesh {
        positions: Vec::new(),
        normals: Vec::new(),
        uvs: Vec::new(),
        indices: Vec::new(),
    };
    let mut l_map: HashMap<u32, u32> = HashMap::new();
    let mut r_map: HashMap<u32, u32> = HashMap::new();

    for tri in eval.indices.as_chunks::<3>().0 {
        let i0 = tri[0] as usize;
        let i1 = tri[1] as usize;
        let i2 = tri[2] as usize;
        if i0 >= eval.positions.len() || i1 >= eval.positions.len() || i2 >= eval.positions.len() {
            continue;
        }
        let avg_y = (eval.positions[i0].y + eval.positions[i1].y + eval.positions[i2].y) / 3.0;
        let (dst, map) = if avg_y > 0.0 {
            (&mut left, &mut l_map)
        } else {
            (&mut right, &mut r_map)
        };
        for &src in tri {
            let new_idx = *map.entry(src).or_insert_with(|| {
                let id = dst.positions.len() as u32;
                let s = src as usize;
                dst.positions.push(eval.positions[s]);
                dst.normals
                    .push(eval.normals.get(s).copied().unwrap_or(glam::Vec3::Z));
                dst.uvs.push(eval.uvs.get(s).copied().unwrap_or_default());
                id
            });
            dst.indices.push(new_idx);
        }
    }

    (left, right)
}

impl VehicleGlbModel {
    /// Load a glTF vehicle model. Materials named with a stock Q3 texture path or carrying
    /// embedded textures (or non-opaque alpha) build glTF-correct PBR materials (linear
    /// `baseColorFactor` x texture), scorched at load time when `destroyed`; plain untextured
    /// opaque materials keep the legacy factor-only look and `_body` / `_armor` team swap.
    pub(super) fn load_for_def(
        vfs: &etgold_vfs::Vfs,
        path: &str,
        def: &VehicleDefinition,
        spec: &DynamicVehicleSpec,
        lod: VehicleGlbLod,
        destroyed: bool,
        ctx: &mut Q3ModelAssetCtx<'_>,
    ) -> Option<Self> {
        let scene = read_glb_scene(vfs, path)?;
        let mut decoded = HashMap::new();
        let mut mats: Vec<(Handle<Q3EnhancedMaterial>, bool, bool, bool)> =
            Vec::with_capacity(scene.materials.len());
        for m in &scene.materials {
            let q3_texture = vehicle_q3_named_texture(m, ctx);
            let has_embedded_texture = [
                m.base_color_texture,
                m.metallic_roughness_texture,
                m.normal_texture,
                m.occlusion_texture,
                m.emissive_texture,
            ]
            .iter()
            .any(Option::is_some);
            let full_pbr = q3_texture.is_some()
                || has_embedded_texture
                || m.alpha_mode != etgold_models::GlbAlphaMode::Opaque;
            if !full_pbr {
                let body = m
                    .name
                    .as_deref()
                    .is_some_and(|n| n.ends_with("_armor") || n.ends_with("_body"));
                let mut std_mat = glb_standard_material(m);
                if destroyed && !body {
                    scorch_textured_material(&mut std_mat);
                }
                let q3_mat = ctx
                    .q3_materials
                    .add(plain_q3_material(std_mat, ctx.settings));
                mats.push((q3_mat, body, false, false));
                continue;
            }
            let (mut std_mat, has_normal) = build_glb_standard_material(m, |tex_ref, role| {
                decode_glb_texture(&scene, tex_ref, role, &mut decoded, ctx)
            });
            if let Some(texture) = q3_texture {
                std_mat.base_color_texture = Some(texture);
            }
            let is_glass = std_mat.alpha_mode == AlphaMode::Blend;
            if !is_glass && destroyed {
                scorch_textured_material(&mut std_mat);
            }
            let q3_mat = ctx
                .q3_materials
                .add(plain_q3_material(std_mat, ctx.settings));
            mats.push((q3_mat, false, has_normal, is_glass));
        }
        let default_mat = ctx.q3_materials.add(plain_q3_material(
            StandardMaterial {
                perceptual_roughness: 0.85,
                reflectance: 0.12,
                ..default()
            },
            ctx.settings,
        ));
        let mg_on_turret = spec.turret_slew_deg_per_sec > 0.0
            && spec
                .seats
                .iter()
                .find(|s| s.role == etgold_physics::SeatRole::Gunner)
                .is_none_or(|s| s.attached_to_turret);
        let turret_pivot = spec.turret_pivot_local;
        let mg_pivot = if mg_on_turret {
            turret_pivot + spec.top_mg_pivot_offset
        } else {
            spec.top_mg_pivot_offset
        };
        let mut model = Self::default();
        for prim in &scene.primitives {
            let group = classify_glb_node(prim.node_name.as_deref().unwrap_or(""), &def.render);
            let pivot = match group {
                RigGroup::Hull | RigGroup::TrackLeft | RigGroup::TrackRight => glam::Vec3::ZERO,
                RigGroup::Turret | RigGroup::Barrel => turret_pivot,
                RigGroup::TopMg => mg_pivot,
                RigGroup::Wheel { index, steerable } => {
                    let (lo, hi) = prim.positions.iter().fold(
                        (glam::Vec3::splat(f32::MAX), glam::Vec3::splat(f32::MIN)),
                        |(lo, hi), p| (lo.min(*p), hi.max(*p)),
                    );
                    let center = if lo.is_finite() && hi.is_finite() {
                        (lo + hi) * 0.5
                    } else {
                        glam::Vec3::ZERO
                    };
                    if model.wheel_pivots.len() <= index {
                        model
                            .wheel_pivots
                            .resize(index + 1, GlbWheelPivot::default());
                    }
                    model.wheel_pivots[index] = GlbWheelPivot {
                        pivot_bevy: Some(et_to_bevy_pos(center)),
                        steerable,
                    };
                    center
                }
            };
            let mut local = prim.clone();
            for p in &mut local.positions {
                *p -= pivot;
            }
            let (material, body, has_normal, is_glass) = prim
                .material
                .and_then(|i| mats.get(i).cloned())
                .unwrap_or_else(|| (default_mat.clone(), false, false, false));
            // Omit windshields / glass panes on destroyed wrecks so windows read as blown out.
            if destroyed && is_glass {
                continue;
            }
            let mesh = ctx
                .meshes
                .add(glb_primitive_to_bevy_mesh_with_tangents(&local, has_normal));
            model.parts.push(GlbRigPart {
                group,
                mesh,
                material,
                body,
            });
        }
        tracing::info!(
            %path,
            vehicle = %def.name,
            ?lod,
            parts = model.parts.len(),
            wheels = model.wheel_pivots.len(),
            "loaded glTF vehicle model"
        );
        (!model.parts.is_empty()).then_some(model)
    }
}
