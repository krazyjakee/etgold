//! Live entity visual descriptors, shared model/effect caches (`LiveAssets`), and entity spawning.

use std::borrow::Cow;
use std::collections::HashMap;
use std::f32::consts::FRAC_PI_2;
use std::sync::Arc;

use bevy::light::NotShadowCaster;
use bevy::prelude::*;
use etgold_cgame::Team as CgTeam;
use etgold_models::{Md3LodSet, Md3Model, MdsModel, TagFile, TagPose};
use tracing::debug;

use super::LiveEntity;
use super::anim::{MdsModelInstance, ModelFrameLerp, VertexModelInstance};
use super::classify::{
    beam_ribbon_mesh, cabinet_assets, character_fallback_team, is_mds_model_path, is_tag_file_path,
    resolve_stand_tag, team_color, team_key, tint_beam_material,
};
use crate::render::bsp_loader::PvsCluster;
use crate::render::characters::player_capsule_material;
use crate::render::flares::{FLARE_TEXTURE, FlareMaterials, corona_billboard_bundle};
use crate::render::gamemodels::ModelLods;
use crate::render::lighting::LightgridLit;
use crate::render::models::{
    ModelMaterial, Q3ModelAssetCtx, evaluated_mesh_to_bevy_mesh, md3_parts_q3_custom, mds_parts_q3,
    model_material_q3, tag_pose_to_bevy,
};
use crate::render::weapons::WeaponAssetCache;
use crate::render::{
    CharacterCache, et_to_bevy_pos, spawn_player_character, tag_transform_to_bevy,
};

/// Player placeholder radius (bbox is 36 units wide).
const PLAYER_RADIUS: f32 = 15.0;
/// Capsule cylinder length so the total height is 72 units (`mins.z = -24`, `maxs.z = 48`).
const PLAYER_CAPSULE_LENGTH: f32 = 72.0 - 2.0 * PLAYER_RADIUS;
/// Capsule center above the entity origin (`(48 + -24) / 2`).
const PLAYER_CENTER_HEIGHT: f32 = 12.0;

/// Upper cap on concurrent dynamic `SpotLight` emitters spawned for `ET_EF_SPOTLIGHT`.
pub(super) const MAX_DYNAMIC_SPOTLIGHTS: usize = 8;

/// Upper cap on cached quantized beam / spotlight cone [`StandardMaterial`]s.
const MAX_CACHED_EFFECT_MATERIALS: usize = 64;

/// Quantizes an RGB8 colour to 5 bits per channel (`0..=248`) so animated beam and spotlight cone
/// colour jitter shares cached [`StandardMaterial`] handles.
#[inline]
pub(super) const fn quantize_rgb5(rgb: [u8; 3]) -> [u8; 3] {
    [rgb[0] & !0x7, rgb[1] & !0x7, rgb[2] & !0x7]
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum LiveVisual {
    Player(CgTeam),
    /// Skeletal character (`.char` path + military rank, `undressedCorpseModel` body);
    /// falls back to the team capsule.
    Character {
        path: String,
        rank: u8,
        undressed: bool,
    },
    /// Projectile model (a small sphere when the model is missing), optionally with a team `.skin`
    /// (`missileAxisSkin` / `missileAlliedSkin`) or `customShader` (`CONSTRUCTION_SHADER` for
    /// `LandmineLook::Ghost`).
    Missile {
        path: Option<String>,
        skin: Option<String>,
        shader: Option<&'static str>,
    },
    /// Vertex model (`.md3` / `.mdc`) with an optional `customSkin` (`CS_SKINS`),
    /// `customShader` (`CONSTRUCTION_SHADER` or `WP_AMMO` upgraded pickup shader), and whether
    /// the entity requires per-entity frame animation (`VertexModelInstance`) rather than shared
    /// static LOD meshes.
    Model {
        path: String,
        skin: Option<String>,
        shader: Option<String>,
        animated: bool,
    },
    /// Legacy skeletal `.mds` model.
    MdsModel(String),
    /// Dropped weapon positioned on its stand model's `tag_stand` / `tag_stand{frame}` (`CG_Item`).
    OnStand {
        model: String,
        stand: String,
        stand_frame: i32,
    },
    /// Health (`true`) or ammo (`false`) supply cabinet stand plus `0..=6` stocked packs
    /// attached to the stand's tags (`CG_Cabinet`).
    Cabinet {
        health: bool,
        stock: u8,
    },
    /// `ET_BEAM` / `ET_BEAM_2` cable or energy beam (`CS_SHADERS` / `ropeShader` / `railCore`,
    /// `angles2` RGB tint, and quantized `DoRailCore` lengthwise UV repeat).
    Beam {
        shader: Option<String>,
        color_rgb: [u8; 3],
        tile_u: u16,
    },
    /// `ET_EF_SPOTLIGHT` volumetric light cone + optional dynamic spotlight emitter.
    Spotlight {
        color_rgb: [u8; 3],
        radius_q: u16,
        length_q: u16,
        emit_light: bool,
    },
    /// Dynamic / scripted `ET_CORONA` additive glow halo.
    Corona {
        color_rgb: [u8; 3],
    },
}

/// Borrowed counterpart of [`LiveVisual`] used during per-frame entity reconciliation to avoid
/// cloning model paths purely for equality checks.
pub(super) enum LiveVisualRef<'a> {
    Player(CgTeam),
    Character {
        path: Cow<'a, str>,
        rank: u8,
        undressed: bool,
    },
    Missile {
        path: Option<&'a str>,
        skin: Option<&'a str>,
        shader: Option<&'static str>,
    },
    Model {
        path: &'a str,
        skin: Option<&'a str>,
        shader: Option<&'a str>,
        animated: bool,
    },
    MdsModel(&'a str),
    OnStand {
        model: &'a str,
        stand: &'a str,
        stand_frame: i32,
    },
    Cabinet {
        health: bool,
        stock: u8,
    },
    Beam {
        shader: Option<&'a str>,
        color_rgb: [u8; 3],
        tile_u: u16,
    },
    Spotlight {
        color_rgb: [u8; 3],
        radius_q: u16,
        length_q: u16,
        emit_light: bool,
    },
    Corona {
        color_rgb: [u8; 3],
    },
}

impl LiveVisual {
    pub(super) fn matches(&self, other: &LiveVisualRef<'_>) -> bool {
        match (self, other) {
            (Self::Player(a), LiveVisualRef::Player(b)) => a == b,
            (
                Self::Character {
                    path: a,
                    rank: ra,
                    undressed: ua,
                },
                LiveVisualRef::Character {
                    path: b,
                    rank: rb,
                    undressed: ub,
                },
            ) => ra == rb && ua == ub && a.as_str() == b.as_ref(),
            (
                Self::Missile {
                    path: a,
                    skin: ka,
                    shader: sa,
                },
                LiveVisualRef::Missile {
                    path: b,
                    skin: kb,
                    shader: sb,
                },
            ) => a.as_deref() == *b && ka.as_deref() == *kb && sa == sb,
            (
                Self::Model {
                    path: a,
                    skin: ka,
                    shader: sa,
                    animated: anim_a,
                },
                LiveVisualRef::Model {
                    path: b,
                    skin: kb,
                    shader: sb,
                    animated: anim_b,
                },
            ) => {
                a.as_str() == *b
                    && ka.as_deref() == *kb
                    && sa.as_deref() == *sb
                    && (*anim_a || !*anim_b)
            }
            (Self::MdsModel(a), LiveVisualRef::MdsModel(b)) => a.as_str() == *b,
            (
                Self::OnStand {
                    model: am,
                    stand: ast,
                    stand_frame: af,
                },
                LiveVisualRef::OnStand {
                    model: bm,
                    stand: bst,
                    stand_frame: bf,
                },
            ) => am.as_str() == *bm && ast.as_str() == *bst && af == bf,
            (
                Self::Cabinet {
                    health: ah,
                    stock: as_,
                },
                LiveVisualRef::Cabinet {
                    health: bh,
                    stock: bs,
                },
            ) => ah == bh && as_ == bs,
            (
                Self::Beam {
                    shader: sa,
                    color_rgb: ca,
                    tile_u: ta,
                },
                LiveVisualRef::Beam {
                    shader: sb,
                    color_rgb: cb,
                    tile_u: tb,
                },
            ) => sa.as_deref() == *sb && ca == cb && ta == tb,
            (
                Self::Spotlight {
                    color_rgb: ac,
                    radius_q: ar,
                    length_q: al,
                    emit_light: ae,
                },
                LiveVisualRef::Spotlight {
                    color_rgb: bc,
                    radius_q: br,
                    length_q: bl,
                    emit_light: be,
                },
            ) => ac == bc && ar == br && al == bl && ae == be,
            (Self::Corona { color_rgb: a }, LiveVisualRef::Corona { color_rgb: b }) => a == b,
            _ => false,
        }
    }
}

impl<'a> LiveVisualRef<'a> {
    /// A plain vertex model (no custom skin / shader).
    pub(super) const fn model(path: &'a str) -> Self {
        Self::Model {
            path,
            skin: None,
            shader: None,
            animated: false,
        }
    }

    pub(super) fn into_owned(self) -> LiveVisual {
        match self {
            Self::Player(team) => LiveVisual::Player(team),
            Self::Character {
                path,
                rank,
                undressed,
            } => LiveVisual::Character {
                path: path.into_owned(),
                rank,
                undressed,
            },
            Self::Missile { path, skin, shader } => LiveVisual::Missile {
                path: path.map(str::to_owned),
                skin: skin.map(str::to_owned),
                shader,
            },
            Self::Model {
                path,
                skin,
                shader,
                animated,
            } => LiveVisual::Model {
                path: path.to_owned(),
                skin: skin.map(str::to_owned),
                shader: shader.map(str::to_owned),
                animated,
            },
            Self::MdsModel(p) => LiveVisual::MdsModel(p.to_owned()),
            Self::OnStand {
                model,
                stand,
                stand_frame,
            } => LiveVisual::OnStand {
                model: model.to_owned(),
                stand: stand.to_owned(),
                stand_frame,
            },
            Self::Cabinet { health, stock } => LiveVisual::Cabinet { health, stock },
            Self::Beam {
                shader,
                color_rgb,
                tile_u,
            } => LiveVisual::Beam {
                shader: shader.map(str::to_owned),
                color_rgb,
                tile_u,
            },
            Self::Spotlight {
                color_rgb,
                radius_q,
                length_q,
                emit_light,
            } => LiveVisual::Spotlight {
                color_rgb,
                radius_q,
                length_q,
                emit_light,
            },
            Self::Corona { color_rgb } => LiveVisual::Corona { color_rgb },
        }
    }
}

#[derive(Default)]
pub(super) struct LiveAssets {
    vfs_id: usize,
    /// Address of the loaded map's `BspMap` (0 = none); a change drops map-scoped models.
    pub(super) map_id: usize,
    /// Last observed `TextureCache::epoch` (`vid_restart` GPU handle invalidation).
    texture_epoch: u64,
    player_mesh: Option<Handle<Mesh>>,
    missile_mesh: Option<Handle<Mesh>>,
    missile_fallback_material: Option<Handle<StandardMaterial>>,
    beam_meshes: HashMap<u16, Handle<Mesh>>,
    pub(super) beam_materials: HashMap<[u8; 3], Handle<StandardMaterial>>,
    beam_tinted_materials: HashMap<(String, [u8; 3]), ModelMaterial>,
    spotlight_cone_mesh: Option<Handle<Mesh>>,
    pub(super) spotlight_materials: HashMap<[u8; 3], Handle<StandardMaterial>>,
    corona_quad_mesh: Option<Handle<Mesh>>,
    pub(super) corona_texture: Option<Handle<Image>>,
    /// Shared full-intensity [`StandardMaterial`] cache for dynamic `ET_CORONA` billboards.
    corona_materials: FlareMaterials,
    mds_models: HashMap<String, Option<Arc<MdsModel>>>,
    /// Parsed `.md3` / `.mdc` models whose tags carry `CS_TAGCONNECTS` children.
    tag_models: HashMap<String, Option<Arc<Md3Model>>>,
    /// Parsed `.tag` files carrying `CS_TAGCONNECTS` vehicle tags (e.g. `churchhill.tag`).
    tag_files: HashMap<String, Option<Arc<TagFile>>>,
    /// Cached frame-0 static MD3/MDC LOD meshes and template materials keyed by
    /// `(lowercase_model_path, lowercase_skin_path)`.
    static_models: HashMap<(String, String), Arc<LiveModelParts>>,
    /// Cached per-VFS availability of external `.md3` / `.mdc` / `.mds` models with drawable
    /// surfaces (graceful fallback on missing art).
    pub(super) model_available: HashMap<String, bool>,
}

/// Frame-0 meshes and shared template materials of a vertex model and its `_1` / `_2` LODs.
#[derive(Debug, Default)]
pub(super) struct LiveModelParts {
    /// Parts per LOD (`lods[0]` = full detail); empty when the model failed to load.
    pub(super) lods: Vec<Vec<(Handle<Mesh>, ModelMaterial)>>,
    /// Unscaled frame-0 bounding radius of the full-detail model (`R_ComputeLOD`).
    pub(super) radius: f32,
}

impl LiveAssets {
    pub(super) fn sync_vfs(&mut self, vfs: &Arc<etgold_vfs::Vfs>) {
        let id = Arc::as_ptr(vfs) as usize;
        if id != self.vfs_id {
            self.vfs_id = id;
            self.mds_models.clear();
            self.tag_models.clear();
            self.tag_files.clear();
            self.static_models.clear();
            self.model_available.clear();
            self.corona_texture = None;
            self.corona_materials.clear();
            self.beam_materials.clear();
            self.beam_tinted_materials.clear();
            self.spotlight_materials.clear();
        }
    }

    /// Drops cached map-scoped models and effect materials when the map changes or unloads, so
    /// their meshes and materials can be freed with the old map.
    pub(super) fn sync_map(&mut self, bsp: Option<&Arc<etgold_bsp::BspMap>>) {
        let id = bsp.map_or(0, |b| Arc::as_ptr(b) as usize);
        if id != self.map_id {
            self.map_id = id;
            self.static_models.clear();
            self.mds_models.clear();
            self.beam_materials.clear();
            self.beam_tinted_materials.clear();
            self.spotlight_materials.clear();
            self.corona_materials.clear();
        }
    }

    /// Drops cached GPU handles whenever `TextureCache::epoch` bumps (`vid_restart`).
    pub(super) fn sync_texture_epoch(&mut self, epoch: u64) {
        if epoch != self.texture_epoch {
            self.texture_epoch = epoch;
            self.static_models.clear();
            self.corona_texture = None;
            self.corona_materials.clear();
            self.beam_materials.clear();
            self.beam_tinted_materials.clear();
            self.spotlight_materials.clear();
        }
    }

    pub(super) fn mds_model(&mut self, vfs: &etgold_vfs::Vfs, path: &str) -> Option<Arc<MdsModel>> {
        self.mds_models
            .entry(path.to_ascii_lowercase())
            .or_insert_with(|| {
                MdsModel::load_from_vfs(vfs, path)
                    .map_err(|err| debug!(path, %err, "failed to load .mds model"))
                    .ok()
                    .map(Arc::new)
            })
            .clone()
    }

    fn tag_file(&mut self, vfs: &etgold_vfs::Vfs, path: &str) -> Option<Arc<TagFile>> {
        self.tag_files
            .entry(path.to_ascii_lowercase())
            .or_insert_with(|| {
                TagFile::load_from_vfs(vfs, path)
                    .map_err(|err| debug!(path, %err, "failed to load .tag file"))
                    .ok()
                    .map(Arc::new)
            })
            .clone()
    }

    /// `trap_R_LerpTag`: `tag` of `path` (`.md3` / `.mdc` / `.mds` / `.tag`) lerped between the
    /// `(old_frame, frame, backlerp)` the parent is drawn with, in model space (`None` when the
    /// model or the tag is missing). Also falls back to a sibling `.tag` file when an `.md3`/`.mdc`
    /// vehicle model does not embed the requested tag (e.g. `tag_player`).
    pub(super) fn tag_pose(
        &mut self,
        vfs: &etgold_vfs::Vfs,
        path: &str,
        (old_frame, frame, backlerp): (i32, i32, f32),
        tag: &str,
    ) -> Option<(glam::Vec3, glam::Mat3)> {
        if tag.is_empty() {
            return None;
        }
        if is_tag_file_path(path) {
            let file = self.tag_file(vfs, path)?;
            let found = file.get(tag)?;
            return Some((found.origin, found.axis));
        }
        let old_frame = old_frame.max(0) as usize;
        let frame = frame.max(0) as usize;
        if is_mds_model_path(path) {
            let model = self.mds_model(vfs, path)?;
            let f = frame.min(model.frames.len().saturating_sub(1));
            let pose = model
                .evaluate_pose(f, f, 0.0, f, f, 0.0, glam::Vec3::ZERO)
                .ok()?;
            let tag = model.evaluate_tag_pose(tag, &pose)?;
            return Some((tag.origin, tag.axis));
        }
        let model = self
            .tag_models
            .entry(path.to_ascii_lowercase())
            .or_insert_with(|| {
                Md3Model::load_from_vfs(vfs, path)
                    .map_err(|err| debug!(path, %err, "failed to load tag model"))
                    .ok()
                    .map(Arc::new)
            })
            .clone();
        if let Some(model) = model {
            let last = model.frames.len().saturating_sub(1);
            if let Some(pose) =
                model.interpolate_tag_pose(tag, old_frame.min(last), frame.min(last), backlerp)
            {
                return Some((pose.origin, pose.axis));
            }
        }
        // Fallback: companion `.tag` file sharing the model's stem (`churchhill.md3` -> `.tag`).
        let stem = path.rsplit_once('.').map_or(path, |(s, _)| s);
        let sibling = format!("{stem}.tag");
        let file = self.tag_file(vfs, &sibling)?;
        let found = file.get(tag)?;
        Some((found.origin, found.axis))
    }
}

/// Static frame-0 meshes of `path` and its LODs (`Md3LodSet`) routed through
/// `Q3EnhancedMaterial` when scripted in `ShaderLibrary`, cached per `(model_path, skin_path)`
/// in [`LiveAssets`] so projectiles, pickups, and props share GPU vertex buffers and the shared
/// `ModelMaterialCache` template materials. Lightgrid lighting swaps in shared variants from one
/// [`LightgridLit`] on the entity root, so templates are never cloned per instance.
fn model_parts_q3(
    assets: &mut LiveAssets,
    weapons: &mut WeaponAssetCache,
    ctx: &mut Q3ModelAssetCtx<'_>,
    path: &str,
    skin: Option<&str>,
    shader: Option<&str>,
) -> Arc<LiveModelParts> {
    let Some(vfs) = ctx.vfs else {
        return Arc::default();
    };
    let mut look = skin.unwrap_or_default().to_ascii_lowercase();
    if let Some(shader) = shader {
        look.push('#');
        look.push_str(&shader.to_ascii_lowercase());
    }
    let key = (path.to_ascii_lowercase(), look);
    if let Some(parts) = assets.static_models.get(&key) {
        return Arc::clone(parts);
    }
    let built = Md3LodSet::load_from_vfs(vfs, path)
        .map_err(|err| debug!(path, %err, "failed to load live entity model"))
        .ok()
        .map(|set| {
            let skin_map = skin.and_then(|s| weapons.skin(vfs, s));
            let mut lods: Vec<_> = set
                .lods
                .iter()
                .map(|model| {
                    let parts: Vec<_> =
                        md3_parts_q3_custom(model, 0, skin_map.as_deref(), shader, ctx)
                            .into_iter()
                            .map(|(_, mesh, material)| (mesh, material))
                            .collect();
                    if parts.is_empty() && shader.is_some() {
                        md3_parts_q3_custom(model, 0, skin_map.as_deref(), None, ctx)
                            .into_iter()
                            .map(|(_, mesh, material)| (mesh, material))
                            .collect()
                    } else {
                        parts
                    }
                })
                .collect();
            // A LOD without drawable surfaces would make the model vanish at that distance.
            if let Some(empty) = lods.iter().position(Vec::is_empty) {
                lods.truncate(empty);
            }
            LiveModelParts {
                lods,
                radius: set.radius(0, glam::Vec3::ONE),
            }
        })
        .unwrap_or_default();
    let built = Arc::new(built);
    assets.static_models.insert(key, Arc::clone(&built));
    built
}

/// Spawns one child per surface of `surfaces` under `parent`; `true` if any receives lightgrid
/// lighting (its template is swapped for the shared lightgrid variant).
fn spawn_surfaces(
    commands: &mut Commands,
    ctx: &Q3ModelAssetCtx<'_>,
    parent: Entity,
    surfaces: &[(Handle<Mesh>, ModelMaterial)],
    local: Transform,
    shadow_caster: bool,
) -> bool {
    let mut any_lit = false;
    for (mesh, material) in surfaces {
        let lit = material.receives_lightgrid(ctx.materials, ctx.q3_materials);
        any_lit |= lit;
        material.spawn_lightgrid_child(commands, mesh.clone(), local, parent, shadow_caster, lit);
    }
    any_lit
}

/// Spawns `parts` under `root` at `local`: one child per surface, or one level entity per LOD
/// driven by [`ModelLods`] (`render::gamemodels::update_model_lods_system`). Lit surfaces carry
/// their template and share one [`LightgridLit`] on `root`. Returns `false` when the model has
/// no drawable surface.
pub(super) fn spawn_model_children(
    commands: &mut Commands,
    root: Entity,
    ctx: &Q3ModelAssetCtx<'_>,
    parts: &LiveModelParts,
    local: Transform,
    root_scale: Vec3,
    shadow_caster: bool,
) -> bool {
    let Some(first) = parts.lods.first().filter(|lod| !lod.is_empty()) else {
        return false;
    };
    let mut any_lit = false;
    if parts.lods.len() < 2 {
        any_lit = spawn_surfaces(commands, ctx, root, first, local, shadow_caster);
    } else {
        let mut levels = Vec::with_capacity(parts.lods.len());
        for (lod, meshes) in parts.lods.iter().enumerate() {
            let visibility = if lod == 0 {
                Visibility::Inherited
            } else {
                Visibility::Hidden
            };
            let level = commands
                .spawn((Transform::IDENTITY, visibility, ChildOf(root)))
                .id();
            any_lit |= spawn_surfaces(commands, ctx, level, meshes, local, shadow_caster);
            levels.push(level);
        }
        commands.entity(root).insert(ModelLods {
            levels,
            radius: parts.radius * root_scale.abs().max_element(),
            active: 0,
        });
    }
    if any_lit {
        commands.entity(root).insert(LightgridLit::new());
    }
    true
}

/// Spawns a cabinet stand and up to `stock` supply packs placed on the stand's resolved tags
/// (`CG_Cabinet`). Always spawns the stand even when supply art is missing, and bounds spawned
/// packs to the available tag poses.
#[allow(clippy::too_many_arguments)]
pub(super) fn spawn_cabinet_parts(
    commands: &mut Commands,
    root: Entity,
    ctx: &Q3ModelAssetCtx<'_>,
    stand_parts: &LiveModelParts,
    item_parts: &LiveModelParts,
    tag_poses: &[Transform],
    stock: usize,
    root_scale: Vec3,
    shadow_caster: bool,
) -> usize {
    spawn_model_children(
        commands,
        root,
        ctx,
        stand_parts,
        Transform::IDENTITY,
        root_scale,
        shadow_caster,
    );
    if item_parts.lods.first().is_none_or(Vec::is_empty) {
        return 0;
    }
    let count = stock.min(tag_poses.len());
    let mut spawned = 0;
    for &local in &tag_poses[..count] {
        let slot = commands
            .spawn((local, Visibility::Inherited, ChildOf(root)))
            .id();
        if spawn_model_children(
            commands,
            slot,
            ctx,
            item_parts,
            Transform::IDENTITY,
            root_scale,
            shadow_caster,
        ) {
            spawned += 1;
        }
    }
    spawned
}

/// Conservative Bevy Y-up [`Aabb`](bevy::camera::primitives::Aabb) enclosing every finite ET-space
/// `(mins, maxs)` frame box (`None` when all frames are missing or degenerate).
pub(super) fn union_et_frame_bounds(
    frames: impl IntoIterator<Item = (glam::Vec3, glam::Vec3)>,
) -> Option<bevy::camera::primitives::Aabb> {
    let mut min = Vec3::splat(f32::INFINITY);
    let mut max = Vec3::splat(f32::NEG_INFINITY);
    for (f_min, f_max) in frames {
        if !f_min.is_finite() || !f_max.is_finite() {
            continue;
        }
        let p0 = et_to_bevy_pos(f_min);
        let p1 = et_to_bevy_pos(f_max);
        min = min.min(p0.min(p1));
        max = max.max(p0.max(p1));
    }
    if min.is_finite() && max.is_finite() && (max - min).length_squared() > 1e-6 {
        Some(bevy::camera::primitives::Aabb::from_min_max(min, max))
    } else {
        None
    }
}

/// Exact Bevy-space [`Aabb`](bevy::camera::primitives::Aabb) from a mesh's `ATTRIBUTE_POSITION`
/// vertices, used as a fallback when model frame bounds are degenerate.
fn bevy_mesh_aabb(mesh: &Mesh) -> Option<bevy::camera::primitives::Aabb> {
    let bevy::mesh::VertexAttributeValues::Float32x3(positions) =
        mesh.attribute(Mesh::ATTRIBUTE_POSITION)?
    else {
        return None;
    };
    let mut min = Vec3::splat(f32::INFINITY);
    let mut max = Vec3::splat(f32::NEG_INFINITY);
    for &[x, y, z] in positions {
        let p = Vec3::new(x, y, z);
        if p.is_finite() {
            min = min.min(p);
            max = max.max(p);
        }
    }
    if min.is_finite() && max.is_finite() {
        Some(bevy::camera::primitives::Aabb::from_min_max(min, max))
    } else {
        None
    }
}

/// Spawns per-entity meshes of a multi-frame vertex model under `root` and inserts its
/// [`VertexModelInstance`]; `false` (spawning nothing) for single-frame or missing models,
/// which share the cached [`LiveModelParts`] instead.
#[allow(clippy::too_many_arguments)]
fn spawn_animated_model(
    commands: &mut Commands,
    weapons: &mut WeaponAssetCache,
    ctx: &mut Q3ModelAssetCtx<'_>,
    root: Entity,
    path: &str,
    skin: Option<&str>,
    shader: Option<&str>,
    shadow_caster: bool,
) -> bool {
    let Some(vfs) = ctx.vfs else {
        return false;
    };
    let Some(model) = weapons.model(vfs, path).filter(|m| m.frames.len() > 1) else {
        return false;
    };
    let frame_aabb = union_et_frame_bounds(model.frames.iter().map(|f| (f.mins, f.maxs)));
    let skin_map = skin.and_then(|s| weapons.skin(vfs, s));
    let mut surfaces = Vec::with_capacity(model.surfaces.len());
    let mut any_lit = false;
    for idx in 0..model.surfaces.len() {
        let Some(surface_shader) = model.resolve_shader(idx, skin_map.as_deref()) else {
            continue;
        };
        let Some(material) = model_material_q3(ctx, shader.unwrap_or(surface_shader)) else {
            continue;
        };
        let Ok(eval) = model.evaluate_surface(idx, 0, 0, 0.0) else {
            continue;
        };
        let bevy_mesh = evaluated_mesh_to_bevy_mesh(&eval);
        let aabb = frame_aabb.or_else(|| bevy_mesh_aabb(&bevy_mesh));
        let mesh = ctx.meshes.add(bevy_mesh);
        let lit = material.receives_lightgrid(ctx.materials, ctx.q3_materials);
        any_lit |= lit;
        let child = material.spawn_lightgrid_child(
            commands,
            mesh.clone(),
            Transform::IDENTITY,
            root,
            shadow_caster,
            lit,
        );
        if let Some(aabb) = aabb {
            commands
                .entity(child)
                .insert((aabb, bevy::camera::visibility::NoAutoAabb));
        }
        surfaces.push((idx, mesh));
    }
    if surfaces.is_empty() {
        return false;
    }
    if any_lit {
        commands.entity(root).insert(LightgridLit::new());
    }
    commands.entity(root).insert(VertexModelInstance {
        model,
        surfaces,
        lerp: ModelFrameLerp::default(),
        last: None,
        positions: Vec::new(),
        normals: Vec::new(),
    });
    true
}

#[allow(clippy::too_many_arguments)]
pub(super) fn spawn_visual(
    commands: &mut Commands,
    assets: &mut LiveAssets,
    ctx: &mut Q3ModelAssetCtx<'_>,
    cache: &mut CharacterCache,
    weapons: &mut WeaponAssetCache,
    visual: &LiveVisual,
    entity_num: i32,
    transform: Transform,
    pvs: PvsCluster,
    shadow_caster: bool,
) -> Entity {
    let root = commands
        .spawn((
            Name::new(format!("LiveEntity_{entity_num}")),
            LiveEntity { entity_num },
            transform,
            Visibility::Inherited,
            pvs,
            crate::render::multiview::dynamic_scene_layers(),
        ))
        .id();

    let mut visual = visual;
    let fallback;
    if let LiveVisual::Character {
        path,
        rank,
        undressed,
    } = visual
    {
        if spawn_player_character(
            commands, ctx, cache, root, path, entity_num, *rank, *undressed,
        ) {
            return root;
        }
        fallback = LiveVisual::Player(character_fallback_team(path));
        visual = &fallback;
    }

    match visual {
        LiveVisual::Character { .. } => {}
        LiveVisual::Player(team) => {
            let mesh = assets
                .player_mesh
                .get_or_insert_with(|| {
                    ctx.meshes
                        .add(Capsule3d::new(PLAYER_RADIUS, PLAYER_CAPSULE_LENGTH))
                })
                .clone();
            // One shared material per team, lit through the capsule's own template.
            let material = player_capsule_material(ctx, team_key(*team), team_color(*team));
            material.spawn_child(
                commands,
                mesh,
                Transform::from_xyz(0.0, PLAYER_CENTER_HEIGHT, 0.0),
                root,
                true,
                Some(LightgridLit::new()),
            );
        }
        LiveVisual::Missile { path, skin, shader } => {
            let spawned = path.as_deref().is_some_and(|p| {
                let parts = model_parts_q3(assets, weapons, ctx, p, skin.as_deref(), *shader);
                let local = Transform::IDENTITY;
                spawn_model_children(commands, root, ctx, &parts, local, transform.scale, false)
            });
            if !spawned {
                let mesh = assets
                    .missile_mesh
                    .get_or_insert_with(|| ctx.meshes.add(Sphere::new(2.0)))
                    .clone();
                let material = assets
                    .missile_fallback_material
                    .get_or_insert_with(|| {
                        ctx.materials.add(StandardMaterial {
                            base_color: Color::srgb(0.2, 0.2, 0.2),
                            emissive: LinearRgba::rgb(0.6, 0.35, 0.1),
                            ..default()
                        })
                    })
                    .clone();
                commands.spawn((
                    Mesh3d(mesh),
                    MeshMaterial3d(material),
                    Transform::IDENTITY,
                    NotShadowCaster,
                    ChildOf(root),
                ));
            }
        }
        LiveVisual::Model {
            path,
            skin,
            shader,
            animated,
        } => {
            let (skin, shader) = (skin.as_deref(), shader.as_deref());
            // Static frame-0 entities share cached LOD meshes (`model_parts_q3`) instead of
            // allocating per-entity vertex buffers; only actively animated models allocate a
            // `VertexModelInstance`.
            if !(*animated
                && spawn_animated_model(
                    commands,
                    weapons,
                    ctx,
                    root,
                    path,
                    skin,
                    shader,
                    shadow_caster,
                ))
            {
                let parts = model_parts_q3(assets, weapons, ctx, path, skin, shader);
                let local = Transform::IDENTITY;
                let scale = transform.scale;
                spawn_model_children(commands, root, ctx, &parts, local, scale, shadow_caster);
            }
        }
        LiveVisual::MdsModel(path) => {
            if let Some(vfs) = ctx.vfs
                && let Some(model) = assets.mds_model(vfs, path)
            {
                let frame_aabb =
                    union_et_frame_bounds(model.frames.iter().map(|f| (f.mins, f.maxs)));
                let parts = mds_parts_q3(&model, 0, None, ctx);
                let mut surfaces = Vec::with_capacity(parts.len());
                let mut any_lit = false;
                for (surf_idx, mesh, material) in parts {
                    let lit = material.receives_lightgrid(ctx.materials, ctx.q3_materials);
                    any_lit |= lit;
                    let child = material.spawn_lightgrid_child(
                        commands,
                        mesh.clone(),
                        Transform::IDENTITY,
                        root,
                        shadow_caster,
                        lit,
                    );
                    // Conservative multi-frame union AABB + `NoAutoAabb` keeps skinned `.mds`
                    // models from sticking on stale frame-0 bounds across poses.
                    if let Some(aabb) =
                        frame_aabb.or_else(|| ctx.meshes.get(&mesh).and_then(bevy_mesh_aabb))
                    {
                        commands
                            .entity(child)
                            .insert((aabb, bevy::camera::visibility::NoAutoAabb));
                    }
                    surfaces.push((surf_idx, mesh));
                }
                if any_lit {
                    commands.entity(root).insert(LightgridLit::new());
                }
                if !surfaces.is_empty() {
                    commands
                        .entity(root)
                        .insert(MdsModelInstance::new(model, surfaces));
                }
            }
        }
        LiveVisual::OnStand {
            model,
            stand,
            stand_frame,
        } => {
            // `CG_PositionEntityOnTag(&ent, &stand, "tag_stand" / "tag_stand<frame>")`.
            let local = ctx
                .vfs
                .and_then(|vfs| weapons.model(vfs, stand))
                .and_then(|m| resolve_stand_tag(&m, *stand_frame))
                .map_or(Transform::IDENTITY, |tag| tag_transform_to_bevy(&tag));
            let parts = model_parts_q3(assets, weapons, ctx, model, None, None);
            let scale = transform.scale;
            spawn_model_children(commands, root, ctx, &parts, local, scale, shadow_caster);
        }
        LiveVisual::Cabinet { health, stock } => {
            let (stand_path, item_path, tag_names) = cabinet_assets(*health);
            let stand_parts = model_parts_q3(assets, weapons, ctx, stand_path, None, None);
            let count = usize::from(*stock).min(tag_names.len());
            let item_parts = if count > 0 {
                model_parts_q3(assets, weapons, ctx, item_path, None, None)
            } else {
                Arc::default()
            };
            let mut tag_poses = Vec::with_capacity(count);
            if count > 0
                && item_parts.lods.first().is_some_and(|lod| !lod.is_empty())
                && let Some(vfs) = ctx.vfs
            {
                for &tag_name in &tag_names[..count] {
                    if let Some((origin, axis)) =
                        assets.tag_pose(vfs, stand_path, (0, 0, 0.0), tag_name)
                    {
                        tag_poses.push(tag_pose_to_bevy(&TagPose { origin, axis }));
                    }
                }
            }
            spawn_cabinet_parts(
                commands,
                root,
                ctx,
                &stand_parts,
                &item_parts,
                &tag_poses,
                count,
                transform.scale,
                shadow_caster,
            );
        }
        LiveVisual::Beam {
            shader,
            color_rgb,
            tile_u,
        } => {
            let mesh = assets
                .beam_meshes
                .entry(*tile_u)
                .or_insert_with(|| ctx.meshes.add(beam_ribbon_mesh(*tile_u)))
                .clone();
            let q_rgb = quantize_rgb5(*color_rgb);
            if let Some(shader_name) = shader.as_deref()
                && ctx.vfs.is_some()
            {
                if let Some(base_mat) = model_material_q3(ctx, shader_name) {
                    let mat = if q_rgb == [248, 248, 248] {
                        base_mat
                    } else {
                        let key = (shader_name.to_ascii_lowercase(), q_rgb);
                        if let Some(existing) = assets.beam_tinted_materials.get(&key) {
                            existing.clone()
                        } else {
                            let tinted = tint_beam_material(&base_mat, q_rgb, ctx);
                            if assets.beam_tinted_materials.len() >= MAX_CACHED_EFFECT_MATERIALS {
                                assets.beam_tinted_materials.clear();
                            }
                            assets.beam_tinted_materials.insert(key, tinted.clone());
                            tinted
                        }
                    };
                    let lit = mat.receives_lightgrid(ctx.materials, ctx.q3_materials);
                    if lit {
                        commands.entity(root).insert(LightgridLit::new());
                    }
                    mat.spawn_lightgrid_child(
                        commands,
                        mesh,
                        Transform::IDENTITY,
                        root,
                        false,
                        lit,
                    );
                }
            } else {
                let mat = if let Some(existing) = assets.beam_materials.get(&q_rgb) {
                    existing.clone()
                } else {
                    let [r, g, b] = q_rgb.map(|c| f32::from(c) / 255.0);
                    let handle = ctx.materials.add(StandardMaterial {
                        base_color: Color::srgba(r, g, b, 0.85),
                        emissive: LinearRgba::rgb(r * 2.5, g * 2.5, b * 2.5),
                        alpha_mode: AlphaMode::Add,
                        unlit: true,
                        cull_mode: None,
                        double_sided: true,
                        ..default()
                    });
                    if assets.beam_materials.len() >= MAX_CACHED_EFFECT_MATERIALS {
                        assets.beam_materials.clear();
                    }
                    assets.beam_materials.insert(q_rgb, handle.clone());
                    handle
                };
                commands.spawn((
                    Mesh3d(mesh),
                    MeshMaterial3d(mat),
                    Transform::IDENTITY,
                    NotShadowCaster,
                    ChildOf(root),
                ));
            }
        }
        LiveVisual::Spotlight {
            color_rgb,
            radius_q,
            length_q,
            emit_light,
        } => {
            let cone_mesh = assets
                .spotlight_cone_mesh
                .get_or_insert_with(|| {
                    ctx.meshes.add(Cone {
                        radius: 1.0,
                        height: 1.0,
                    })
                })
                .clone();
            let q_rgb = quantize_rgb5(*color_rgb);
            let [r, g, b] = q_rgb.map(|c| f32::from(c) / 255.0);
            let radius = f32::from(*radius_q).max(16.0);
            let length = f32::from(*length_q).max(64.0);
            let mat = if let Some(existing) = assets.spotlight_materials.get(&q_rgb) {
                existing.clone()
            } else {
                let handle = ctx.materials.add(StandardMaterial {
                    base_color: Color::srgba(r, g, b, 0.18),
                    emissive: LinearRgba::rgb(r * 0.65, g * 0.65, b * 0.65),
                    alpha_mode: AlphaMode::Add,
                    unlit: true,
                    cull_mode: None,
                    double_sided: true,
                    ..default()
                });
                if assets.spotlight_materials.len() >= MAX_CACHED_EFFECT_MATERIALS {
                    assets.spotlight_materials.clear();
                }
                assets.spotlight_materials.insert(q_rgb, handle.clone());
                handle
            };
            // `Cone` apex is at +Y/2 and base at -Y/2; rotate so apex sits at origin and cone
            // opens along entity local +X (model forward).
            let cone_tf = Transform::from_xyz(length * 0.5, 0.0, 0.0)
                .with_rotation(Quat::from_rotation_z(FRAC_PI_2))
                .with_scale(Vec3::new(radius, length, radius));
            commands.spawn((
                Mesh3d(cone_mesh),
                MeshMaterial3d(mat),
                cone_tf,
                NotShadowCaster,
                ChildOf(root),
            ));
            if *emit_light {
                // Bevy `SpotLight` shines down local -Z; rotate so -Z aligns with local +X.
                let half_angle = (radius / length).atan().clamp(0.12, 1.2);
                commands.spawn((
                    SpotLight {
                        color: Color::srgb(r, g, b),
                        intensity: (length * length * 120.0).clamp(4_000_000.0, 120_000_000.0),
                        range: length * 1.25,
                        inner_angle: half_angle * 0.6,
                        outer_angle: half_angle,
                        shadow_maps_enabled: false,
                        affects_lightmapped_mesh_diffuse: true,
                        ..default()
                    },
                    Transform::from_rotation(Quat::from_rotation_y(-FRAC_PI_2)),
                    ChildOf(root),
                ));
            }
        }
        LiveVisual::Corona { color_rgb } => {
            // `CG_Corona`: the shared flare pipeline (`render/flares.rs`) sizes, cone-tests,
            // traces (`MASK_SOLID` + smoke), fades (`r_flareFade`) and gates it with
            // `cg_coronas` / `cg_coronafardist` from `root`'s pose and scale. Spawned as a
            // root entity with `FlareFollowsParent(root)` instead of `ChildOf(root)` so
            // `TransformSystems::Propagate` does not double-transform the billboard.
            let quad = assets
                .corona_quad_mesh
                .get_or_insert_with(|| ctx.meshes.add(Rectangle::new(2.0, 2.0)))
                .clone();
            let tex = assets
                .corona_texture
                .get_or_insert_with(|| {
                    if let Some(vfs) = ctx.vfs {
                        ctx.textures
                            .load_diffuse(vfs, ctx.images, FLARE_TEXTURE, true)
                            .0
                    } else {
                        ctx.textures.missing_fallback(ctx.images)
                    }
                })
                .clone();
            let color = Vec3::from_array(color_rgb.map(|c| f32::from(c) / 255.0));
            commands.spawn(corona_billboard_bundle(
                root,
                color,
                1.0,
                quad,
                &tex,
                &mut assets.corona_materials,
                ctx.materials,
            ));
        }
    }
    root
}
