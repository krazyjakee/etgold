use std::collections::HashMap;
use std::sync::Arc;

use bevy::prelude::*;
use etgold_cgame::vehicles::{VehiclePoseSmoother, VehicleSuspensionFx};
use etgold_models::{EvaluatedMesh, Md3Model};
use etgold_physics::{TANK_SPEC, TRANSPORT_TRUCK_SPEC, VehicleType};

use super::articulation::{AnimatedTrackSurface, VehicleGlbLod, vehicle_glb_path};
use crate::render::coords::et_to_bevy_pos;
use crate::render::egw_world::{glb_standard_material, read_glb_scene};
use crate::render::models::{
    ModelMaterial, Q3ModelAssetCtx, evaluated_static_mesh_to_bevy_mesh,
    glb_primitive_to_bevy_mesh_with_tangents, md3_parts_q3_custom, model_material_q3,
};
use crate::render::presets::VisualPreset;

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
const BLITZ_CENTER_OFFSET_ET: glam::Vec3 = glam::Vec3::new(-140.0, 0.0, 0.0);
const BLITZ_TAG_WFRONT_FALLBACK: glam::Vec3 = glam::Vec3::new(239.5, 0.8, 20.62);
const BLITZ_TAG_WBACK_FALLBACK: glam::Vec3 = glam::Vec3::new(68.66, 0.81, 20.62);

/// Articulated child subtree for one fallback `.glb` vehicle LOD level under
/// [`SpawnedVehicleRig::root`], toggled via [`Visibility`] instead of despawning/respawning.
#[derive(Debug, Clone)]
pub(super) struct GlbLodBranch {
    pub(super) container: Entity,
    pub(super) turret: Option<Entity>,
    pub(super) barrel: Option<Entity>,
    pub(super) top_mg: Option<Entity>,
    pub(super) wheels: [Option<Entity>; 4],
    pub(super) wheel_pivots: [Vec3; 4],
    pub(super) hull_mesh_entities: Vec<Entity>,
}

/// Lazily attached LOD0 / LOD1 fallback `.glb` subtrees for one vehicle rig.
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
    pub(super) vehicle_type: VehicleType,
    /// `true` when spawned from original W:ET `.md3` assets (wreck/team changes respawn the rig
    /// so broken hull models and team camo swap cleanly).
    pub(super) is_stock_md3: bool,
    /// Fallback `.glb` LOD branches toggled via [`Visibility`] (`None` for stock `.md3` or cuboid).
    pub(super) glb_lods: Option<GlbRigLods>,
    pub(super) turret: Option<Entity>,
    /// Pivot offset of the turret in Bevy Y-up hull space (stock Churchill vs GLB/primitive).
    pub(super) turret_pivot_bevy: Vec3,
    pub(super) barrel: Option<Entity>,
    /// Top-MG rotating yaw node (nested under turret).
    pub(super) top_mg: Option<Entity>,
    /// Optional separate pitch node for the stock MG42 / Browning gun mounted on `mg42nest`.
    pub(super) top_mg_gun: Option<Entity>,
    pub(super) wheels: [Option<Entity>; 4],
    /// Hub positions of [`Self::wheels`] in Bevy Y-up hull space (kept planted on the unsprung
    /// chassis while the body bounces).
    pub(super) wheel_pivots: [Vec3; 4],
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

/// Cache key for original W:ET `.md3` vehicle models.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct StockModelKey {
    pub(super) vehicle_type: VehicleType,
    pub(super) is_axis: bool,
    pub(super) destroyed: bool,
}

/// Cached vehicle visuals (original W:ET `.md3`, fallback `.glb`, and fallback primitive cuboids).
#[derive(Resource, Default)]
pub struct VehicleVisualAssets {
    initialized: bool,
    mat_neutral: Handle<StandardMaterial>,
    mat_axis: Handle<StandardMaterial>,
    mat_allies: Handle<StandardMaterial>,
    mat_wreck: Handle<StandardMaterial>,
    pub(super) mat_dark: Handle<StandardMaterial>,
    pub(super) mat_wood: Handle<StandardMaterial>,
    pub(super) tank_hull_mesh: Handle<Mesh>,
    pub(super) tank_tread_mesh: Handle<Mesh>,
    pub(super) tank_turret_mesh: Handle<Mesh>,
    pub(super) tank_barrel_mesh: Handle<Mesh>,
    pub(super) tank_mg_mesh: Handle<Mesh>,
    pub(super) truck_cab_mesh: Handle<Mesh>,
    pub(super) truck_bed_mesh: Handle<Mesh>,
    pub(super) truck_wheel_mesh: Handle<Mesh>,
    pub(super) spawned: HashMap<i32, SpawnedVehicleRig>,
    /// Original W:ET `.md3` vehicle rigs from `pak0.pk3`, keyed by archetype / team / wreck state.
    pub(super) stock_md3: HashMap<StockModelKey, Option<Arc<StockMd3VehicleModel>>>,
    /// Fallback glTF vehicle models (`*_lod0.glb` / `*_lod1.glb`) per archetype & LOD, read
    /// from the VFS of [`Self::gpu_state`] when `pak0.pk3` is absent.
    pub(super) glb: HashMap<(VehicleType, VehicleGlbLod), Option<Arc<VehicleGlbModel>>>,
    /// `(vfs_key, map_ptr, texture_epoch, preset)` that cached GPU vehicle materials/meshes were
    /// built against; any change clears caches and respawns active rigs.
    gpu_state: Option<(usize, usize, u64, VisualPreset)>,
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
        let next = (vfs_key, map_ptr, texture_epoch, preset);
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
    ) {
        if self.initialized {
            return;
        }
        self.initialized = true;
        self.mat_neutral = materials.add(StandardMaterial {
            base_color: Color::srgb(0.36, 0.38, 0.32),
            metallic: 0.3,
            perceptual_roughness: 0.72,
            ..default()
        });
        self.mat_axis = materials.add(StandardMaterial {
            base_color: Color::srgb(0.34, 0.36, 0.38),
            metallic: 0.35,
            perceptual_roughness: 0.68,
            ..default()
        });
        self.mat_allies = materials.add(StandardMaterial {
            base_color: Color::srgb(0.28, 0.35, 0.24),
            metallic: 0.30,
            perceptual_roughness: 0.74,
            ..default()
        });
        self.mat_wreck = materials.add(StandardMaterial {
            base_color: Color::srgb(0.11, 0.10, 0.10),
            metallic: 0.15,
            perceptual_roughness: 0.94,
            ..default()
        });
        self.mat_dark = materials.add(StandardMaterial {
            base_color: Color::srgb(0.16, 0.17, 0.18),
            metallic: 0.55,
            perceptual_roughness: 0.55,
            ..default()
        });
        self.mat_wood = materials.add(StandardMaterial {
            base_color: Color::srgb(0.42, 0.32, 0.21),
            metallic: 0.05,
            perceptual_roughness: 0.88,
            ..default()
        });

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
    }

    pub(super) fn body_material(&self, team_num: i32, destroyed: bool) -> Handle<StandardMaterial> {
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
}

/// Articulation group a glTF vehicle primitive belongs to (by its node name).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum RigGroup {
    Hull,
    Turret,
    Barrel,
    TopMg,
    Wheel(usize),
}

/// One mesh of a glTF vehicle model, re-centred on its articulation pivot.
#[derive(Debug, Clone)]
pub(super) struct GlbRigPart {
    pub(super) group: RigGroup,
    pub(super) mesh: Handle<Mesh>,
    pub(super) material: Handle<StandardMaterial>,
    /// Painted body panel (team tint / wreck swap).
    pub(super) body: bool,
}

/// A glTF vehicle model split into articulated parts.
#[derive(Debug, Clone, Default)]
pub(super) struct VehicleGlbModel {
    pub(super) parts: Vec<GlbRigPart>,
    /// Wheel pivots (Bevy Y-up, model space) for `wheel_fl, wheel_fr, wheel_rl, wheel_rr`.
    pub(super) wheel_pivots: [Option<Vec3>; 4],
}

impl StockMd3VehicleModel {
    pub(super) fn load(key: StockModelKey, ctx: &mut Q3ModelAssetCtx<'_>) -> Option<Self> {
        let vfs = ctx.vfs?;
        match key.vehicle_type {
            VehicleType::Tank => Self::load_churchill(vfs, key.is_axis, key.destroyed, ctx),
            VehicleType::TransportTruck => Self::load_blitz(vfs, key.destroyed, ctx),
        }
    }

    fn load_churchill(
        vfs: &etgold_vfs::Vfs,
        is_axis: bool,
        destroyed: bool,
        ctx: &mut Q3ModelAssetCtx<'_>,
    ) -> Option<Self> {
        let hull_path = match (is_axis, destroyed) {
            (true, false) => CHURCHILL_HULL_AXIS,
            (true, true) => CHURCHILL_BROKEN_AXIS,
            (false, false) => CHURCHILL_HULL_ALLIES,
            (false, true) => CHURCHILL_BROKEN_ALLIES,
        };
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

        let mut hull_parts = Vec::new();
        for (surf_idx, mesh, material) in md3_parts_q3_custom(&hull_md3, 0, None, None, ctx) {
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

        // Destroyed Churchill wreck displays the blown-out broken hull without an active turret.
        if destroyed {
            tracing::info!(%hull_path, parts = hull_parts.len(), "loaded original W:ET tank wreck");
            return Some(Self {
                hull_parts,
                hull_offset_bevy: et_to_bevy_pos(CHURCHILL_GROUND_OFFSET_ET),
                turret_parts: Vec::new(),
                turret_pivot_bevy,
                mg_base_parts: Vec::new(),
                mg_base_offset_bevy: Vec3::ZERO,
                mg_nest_parts: Vec::new(),
                mg_nest_pivot_bevy: Vec3::ZERO,
                mg_gun_parts: Vec::new(),
                mg_gun_pivot_bevy: Vec3::ZERO,
                wheels: [None, None, None, None],
            });
        }

        let turret_path = if is_axis {
            CHURCHILL_TURRET_AXIS
        } else {
            CHURCHILL_TURRET_ALLIES
        };
        let turret_md3 = Md3Model::load_from_vfs(vfs, turret_path)
            .or_else(|_| Md3Model::load_from_vfs(vfs, CHURCHILL_TURRET_ALLIES))
            .ok();
        let tag_player = turret_md3
            .as_ref()
            .and_then(|m| m.tag("tag_player", 0))
            .map_or(CHURCHILL_TAG_PLAYER_FALLBACK, |t| t.origin);
        let turret_parts: Vec<(Handle<Mesh>, ModelMaterial)> = turret_md3
            .as_ref()
            .map(|m| {
                md3_parts_q3_custom(m, 0, None, None, ctx)
                    .into_iter()
                    .map(|(_, mesh, mat)| (mesh, mat))
                    .collect()
            })
            .unwrap_or_default();

        // Top-mounted MG nest (`mg42nestbase` + `mg42nest` + `mg42` / `browning`).
        let base_md3 = Md3Model::load_from_vfs(vfs, TANK_MG_BASE_MODEL).ok();
        let nest_tag = base_md3
            .as_ref()
            .and_then(|m| m.tag("tag_mg42nest", 0))
            .map_or(MG42_NEST_TAG_FALLBACK, |t| t.origin);
        let mg_base_parts: Vec<(Handle<Mesh>, ModelMaterial)> = base_md3
            .as_ref()
            .map(|m| {
                md3_parts_q3_custom(m, 0, None, None, ctx)
                    .into_iter()
                    .map(|(_, mesh, mat)| (mesh, mat))
                    .collect()
            })
            .unwrap_or_default();

        let nest_md3 = Md3Model::load_from_vfs(vfs, TANK_MG_NEST_MODEL).ok();
        let gun_tag = nest_md3
            .as_ref()
            .and_then(|m| m.tag("tag_mg42", 0))
            .map_or(MG42_GUN_TAG_FALLBACK, |t| t.origin);
        let mg_nest_parts: Vec<(Handle<Mesh>, ModelMaterial)> = nest_md3
            .as_ref()
            .map(|m| {
                md3_parts_q3_custom(m, 0, None, None, ctx)
                    .into_iter()
                    .map(|(_, mesh, mat)| (mesh, mat))
                    .collect()
            })
            .unwrap_or_default();

        let gun_path = if is_axis {
            TANK_MG_AXIS_GUN_MODEL
        } else {
            TANK_MG_ALLIES_GUN_MODEL
        };
        let gun_md3 = Md3Model::load_from_vfs(vfs, gun_path)
            .or_else(|_| Md3Model::load_from_vfs(vfs, TANK_MG_AXIS_GUN_MODEL))
            .ok();
        let mg_gun_parts: Vec<(Handle<Mesh>, ModelMaterial)> = gun_md3
            .as_ref()
            .map(|m| {
                md3_parts_q3_custom(m, 0, None, None, ctx)
                    .into_iter()
                    .map(|(_, mesh, mat)| (mesh, mat))
                    .collect()
            })
            .unwrap_or_default();

        tracing::info!(
            %hull_path,
            %turret_path,
            %gun_path,
            hull_surfs = hull_parts.len(),
            turret_surfs = turret_parts.len(),
            "loaded original W:ET Churchill tank model"
        );
        Some(Self {
            hull_parts,
            hull_offset_bevy: et_to_bevy_pos(CHURCHILL_GROUND_OFFSET_ET),
            turret_parts,
            turret_pivot_bevy,
            mg_base_parts,
            mg_base_offset_bevy: et_to_bevy_pos(tag_player),
            mg_nest_parts,
            mg_nest_pivot_bevy: et_to_bevy_pos(tag_player + nest_tag),
            mg_gun_parts,
            mg_gun_pivot_bevy: et_to_bevy_pos(gun_tag),
            wheels: [None, None, None, None],
        })
    }

    fn load_blitz(
        vfs: &etgold_vfs::Vfs,
        destroyed: bool,
        ctx: &mut Q3ModelAssetCtx<'_>,
    ) -> Option<Self> {
        let body_path = if destroyed {
            BLITZ_DAMAGED_MODEL
        } else {
            BLITZ_BODY_MODEL
        };
        let body_md3 = Md3Model::load_from_vfs(vfs, body_path)
            .or_else(|_| Md3Model::load_from_vfs(vfs, BLITZ_BODY_MODEL))
            .ok()?;

        let hull_parts: Vec<StockSurfacePart> = md3_parts_q3_custom(&body_md3, 0, None, None, ctx)
            .into_iter()
            .map(|(_, mesh, material)| StockSurfacePart {
                mesh,
                material,
                track_anim: None,
                casts_shadow: true,
            })
            .collect();
        if hull_parts.is_empty() {
            return None;
        }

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
            ctx,
        );
        let (rl, rr) = load_split_wheel_axle(
            vfs,
            BLITZ_WHEELS_BACK_MODEL,
            tag_wback + BLITZ_CENTER_OFFSET_ET,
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
            wheels: [fl, fr, rl, rr],
        })
    }
}

/// Split a dual-wheel Opel Blitz axle `.md3` (`blitzwheelsf.md3` / `blitzwheelsb.md3`) across
/// `et_y = 0` into independent left (`y > 0`) and right (`y <= 0`) wheel meshes re-centered on
/// their respective wheel hubs so front wheels can steer and spin independently.
fn load_split_wheel_axle(
    vfs: &etgold_vfs::Vfs,
    path: &str,
    axle_origin_et: glam::Vec3,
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
    pub(super) fn load(
        vfs: &etgold_vfs::Vfs,
        vtype: VehicleType,
        lod: VehicleGlbLod,
        meshes: &mut Assets<Mesh>,
        materials: &mut Assets<StandardMaterial>,
    ) -> Option<Self> {
        let path = vehicle_glb_path(vtype, lod);
        let scene = read_glb_scene(vfs, path)?;
        let mats: Vec<(Handle<StandardMaterial>, bool, bool)> = scene
            .materials
            .iter()
            .map(|m| {
                let body = m
                    .name
                    .as_deref()
                    .is_some_and(|n| n.ends_with("_armor") || n.ends_with("_body"));
                let has_normal = m.normal_texture.is_some();
                (materials.add(glb_standard_material(m)), body, has_normal)
            })
            .collect();
        let default_mat = materials.add(StandardMaterial::default());
        let turret_pivot = TANK_SPEC.turret_pivot_local;
        let mg_pivot = turret_pivot + TANK_SPEC.top_mg_pivot_offset;
        let mut model = Self::default();
        for prim in &scene.primitives {
            let group = match prim.node_name.as_deref().unwrap_or("") {
                "turret" => RigGroup::Turret,
                "barrel" => RigGroup::Barrel,
                "top_mg_mount" => RigGroup::TopMg,
                "wheel_fl" => RigGroup::Wheel(0),
                "wheel_fr" => RigGroup::Wheel(1),
                "wheel_rl" => RigGroup::Wheel(2),
                "wheel_rr" => RigGroup::Wheel(3),
                _ => RigGroup::Hull,
            };
            let pivot = match group {
                RigGroup::Hull => glam::Vec3::ZERO,
                RigGroup::Turret | RigGroup::Barrel => turret_pivot,
                RigGroup::TopMg => mg_pivot,
                RigGroup::Wheel(i) => {
                    let (lo, hi) = prim.positions.iter().fold(
                        (glam::Vec3::splat(f32::MAX), glam::Vec3::splat(f32::MIN)),
                        |(lo, hi), p| (lo.min(*p), hi.max(*p)),
                    );
                    let center = (lo + hi) * 0.5;
                    model.wheel_pivots[i] = Some(et_to_bevy_pos(center));
                    center
                }
            };
            let mut local = prim.clone();
            for p in &mut local.positions {
                *p -= pivot;
            }
            let (material, body, has_normal) = prim
                .material
                .and_then(|i| mats.get(i).cloned())
                .unwrap_or_else(|| (default_mat.clone(), false, false));
            let mesh = meshes.add(glb_primitive_to_bevy_mesh_with_tangents(&local, has_normal));
            model.parts.push(GlbRigPart {
                group,
                mesh,
                material,
                body,
            });
        }
        tracing::info!(
            %path,
            ?lod,
            parts = model.parts.len(),
            "loaded fallback glTF vehicle model"
        );
        (!model.parts.is_empty()).then_some(model)
    }
}
