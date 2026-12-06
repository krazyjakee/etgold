mod glb;
mod stock_md3;

use std::collections::HashMap;
use std::sync::Arc;

use bevy::prelude::*;
use etgold_cgame::vehicles::{VehiclePoseSmoother, VehicleSuspensionFx, builtin_vehicle_registry};
use etgold_physics::{DynamicVehicleSpec, TRANSPORT_TRUCK_SPEC, VehicleDefId, VehicleDefRegistry};

#[cfg(test)]
pub(super) use glb::classify_glb_node;
pub(super) use glb::{RigGroup, VehicleGlbModel};
pub(super) use stock_md3::{BLITZ_CENTER_OFFSET_ET, StockMd3VehicleModel, StockSurfacePart};

use super::articulation::{AnimatedTrackSurface, VehicleGlbLod};
use super::wreck::VehicleWreckKit;
use crate::render::coords::et_to_bevy_pos;
use crate::render::material::{Q3EnhancedMaterial, plain_q3_material};
use crate::render::presets::{RenderSettings, VisualPreset};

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
            // Stock team vehicles ship embedded rather than in a `.pk3`.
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
