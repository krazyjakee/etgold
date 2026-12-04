//! Visual identity of live entities and their cached model / material assets.

use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::Arc;

use bevy::prelude::*;
use etgold_cgame::Team as CgTeam;
use etgold_models::{
    GlbLimits, GlbScene, Md3Model, MdsModel, TagFile, glb_override_path, mesh_path_candidates,
};
use etgold_net::EntityState;
use tracing::{debug, warn};

use super::configstrings::cs_model_ref;
use super::mounted::TankBitsTags;
use super::{
    ET_ALARMBOX, ET_CONSTRUCTIBLE_MARKER, ET_EXPLOSIVE, ET_GAMEMODEL, ET_MOVER, SOLID_BMODEL,
};
use crate::bridge::ClientGameSession;
use crate::render::flares::FlareMaterials;
use crate::render::models::{
    ModelMaterial, Q3ModelAssetCtx, et_scale_to_bevy, load_static_model_parts,
};
use crate::render::weapons::WeaponAssetCache;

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
    /// [`LandmineLook::Ghost`]).
    Missile {
        path: Option<String>,
        skin: Option<String>,
        shader: Option<&'static str>,
    },
    /// Vertex model (`.md3` / `.mdc`) with an optional `customSkin` (`CS_SKINS`),
    /// `customShader` ([`CONSTRUCTION_SHADER`] or `WP_AMMO` upgraded pickup shader, #395), and
    /// whether the entity requires per-entity frame animation (`VertexModelInstance`, #356) rather
    /// than shared static LOD meshes.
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
    /// attached to the stand's tags (`CG_Cabinet`, #380). `stand` is `false` when the stand model
    /// is part of the static `.egw` world and only the packs are drawn.
    Cabinet {
        health: bool,
        stock: u8,
        stand: bool,
    },
    /// `ET_BEAM` / `ET_BEAM_2` cable or energy beam (`CS_SHADERS` / `ropeShader` / `railCore`,
    /// `angles2` RGB tint, and quantized `DoRailCore` lengthwise UV repeat).
    Beam {
        shader: Option<String>,
        color_rgb: [u8; 3],
        tile_u: u16,
    },
    /// `ET_EF_SPOTLIGHT` volumetric light cone + optional dynamic spotlight emitter (#366).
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
        stand: bool,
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
                    stand: ast,
                },
                LiveVisualRef::Cabinet {
                    health: bh,
                    stock: bs,
                    stand: bst,
                },
            ) => ah == bh && as_ == bs && ast == bst,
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
            Self::Cabinet {
                health,
                stock,
                stand,
            } => LiveVisual::Cabinet {
                health,
                stock,
                stand,
            },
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
    /// Active-layer content signature of the synced [`Vfs`] (`0` until first sync, #108).
    vfs_sig: u64,
    /// Address of the loaded map's `BspMap` (0 = none); a change drops map-scoped models (#204).
    pub(super) map_id: usize,
    /// Last observed [`TextureCache::epoch`] (`vid_restart` GPU handle invalidation, #372).
    texture_epoch: u64,
    pub(super) player_mesh: Option<Handle<Mesh>>,
    pub(super) missile_mesh: Option<Handle<Mesh>>,
    pub(super) missile_fallback_material: Option<Handle<StandardMaterial>>,
    pub(super) beam_meshes: HashMap<u16, Handle<Mesh>>,
    pub(super) beam_materials: HashMap<[u8; 3], Handle<StandardMaterial>>,
    pub(super) beam_tinted_materials: HashMap<(String, [u8; 3]), ModelMaterial>,
    pub(super) spotlight_cone_mesh: Option<Handle<Mesh>>,
    pub(super) spotlight_materials: HashMap<[u8; 3], Handle<StandardMaterial>>,
    pub(super) corona_quad_mesh: Option<Handle<Mesh>>,
    pub(super) corona_texture: Option<Handle<Image>>,
    /// Shared full-intensity [`StandardMaterial`] cache for dynamic `ET_CORONA` billboards (#372).
    pub(super) corona_materials: FlareMaterials,
    mds_models: HashMap<String, Option<Arc<MdsModel>>>,
    /// Parsed `.md3` / `.mdc` models whose tags carry `CS_TAGCONNECTS` children.
    tag_models: HashMap<String, Option<Arc<Md3Model>>>,
    /// Parsed `.glb` scenes used only as a `tag_*` fallback when no `.md3`/`.mdc` exists (#36).
    glb_tag_scenes: HashMap<String, Option<Arc<GlbScene>>>,
    /// Parsed `.tag` files carrying `CS_TAGCONNECTS` vehicle tags (e.g. `churchhill.tag`).
    tag_files: HashMap<String, Option<Arc<TagFile>>>,
    /// Cached frame-0 static MD3/MDC/GLB LOD meshes and template materials keyed by
    /// `(lowercase_model_path, lowercase_skin_path)`.
    static_models: HashMap<(String, String), Arc<LiveModelParts>>,
    /// Map-load prefetched `Md3LodSet`s keyed by lowercase VFS path so live `CS_MODELS` spawns
    /// avoid main-thread VFS reads and MD3 parsing (#111).
    prefetched_gamemodels: HashMap<String, Arc<etgold_models::Md3LodSet>>,
    /// Cached per-VFS availability of external `.md3` / `.mdc` / `.mds` models with drawable
    /// surfaces (#382 graceful fallback on missing art).
    model_available: HashMap<String, bool>,
    /// Last observed `cl_modelOverrides` setting (`None` = default enabled, #36).
    model_overrides: Option<bool>,
    /// Cached frame-0 tank-top MG nest tag poses indexed by `usize::from(browning)` (#123).
    pub(super) tank_bits_tags: [Option<TankBitsTags>; 2],
}

/// Frame-0 meshes and shared template materials of a vertex model and its `_1` / `_2` LODs.
#[derive(Debug, Default)]
pub(super) struct LiveModelParts {
    /// Parts per LOD (`lods[0]` = full detail); empty when the model failed to load.
    pub(super) lods: Vec<Vec<(Handle<Mesh>, ModelMaterial)>>,
    /// Unscaled frame-0 bounding radius of the full-detail model (`R_ComputeLOD`).
    pub(super) radius: f32,
    /// The model file failed to load (missing or unparsable): spawners draw the "ERROR"
    /// marker instead (#27). `false` for a loaded model with no drawable surface.
    pub(super) missing: bool,
}

impl LiveAssets {
    pub(super) fn sync_vfs(&mut self, vfs: &Arc<etgold_vfs::Vfs>) {
        let id = Arc::as_ptr(vfs) as usize;
        if id == self.vfs_id {
            return;
        }
        let sig = vfs.active_layer_signature();
        if self.vfs_sig != 0 && self.vfs_sig != sig {
            self.mds_models.clear();
            self.tag_models.clear();
            self.glb_tag_scenes.clear();
            self.tag_files.clear();
            self.static_models.clear();
            self.prefetched_gamemodels.clear();
            self.model_available.clear();
            self.corona_texture = None;
            self.corona_materials.clear();
            self.beam_materials.clear();
            self.beam_tinted_materials.clear();
            self.spotlight_materials.clear();
            self.tank_bits_tags = [None, None];
        }
        self.vfs_id = id;
        self.vfs_sig = sig;
    }

    /// Drops cached map-scoped models and effect materials when the map changes or unloads, so
    /// their meshes and materials can be freed with the old map (#204, #372).
    pub(super) fn sync_map(&mut self, bsp: Option<&Arc<etgold_bsp::BspMap>>) {
        let id = bsp.map_or(0, |b| Arc::as_ptr(b) as usize);
        if id != self.map_id {
            self.map_id = id;
            self.static_models.clear();
            self.prefetched_gamemodels.clear();
            self.mds_models.clear();
            self.beam_materials.clear();
            self.beam_tinted_materials.clear();
            self.spotlight_materials.clear();
            self.corona_materials.clear();
            self.tank_bits_tags = [None, None];
        }
    }

    /// Refreshes the map-load prefetched `Md3LodSet` table when a newly prepared map is active
    /// (#111).
    pub(super) fn sync_prefetched_gamemodels(
        &mut self,
        prefetched: &HashMap<String, Arc<etgold_models::Md3LodSet>>,
    ) {
        if self.prefetched_gamemodels.len() != prefetched.len() {
            self.prefetched_gamemodels.clone_from(prefetched);
        }
    }

    /// Drops cached GPU handles whenever [`TextureCache::epoch`] bumps (`vid_restart`, #372).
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

    /// Whether optional `.glb` static-prop overrides (`cl_modelOverrides`, #36) are enabled.
    #[must_use]
    pub(super) fn model_overrides_enabled(&self) -> bool {
        self.model_overrides.unwrap_or(true)
    }

    /// Updates the active `cl_modelOverrides` setting and clears cached static prop parts when it
    /// flips (#36). Returns `true` when already-spawned live static props should respawn.
    pub(super) fn sync_model_overrides(&mut self, enabled: bool) -> bool {
        if self.model_overrides == Some(enabled) {
            return false;
        }
        let changed = self.model_overrides.is_some();
        self.model_overrides = Some(enabled);
        self.static_models.clear();
        self.model_available.clear();
        self.glb_tag_scenes.clear();
        self.tank_bits_tags = [None, None];
        changed
    }

    pub(super) fn mds_model(&mut self, vfs: &etgold_vfs::Vfs, path: &str) -> Option<Arc<MdsModel>> {
        cached_by_path(&mut self.mds_models, path, || {
            MdsModel::load_from_vfs(vfs, path)
                .map_err(|err| warn!(path, %err, "failed to load .mds model"))
                .ok()
        })
    }

    fn tag_file(&mut self, vfs: &etgold_vfs::Vfs, path: &str) -> Option<Arc<TagFile>> {
        cached_by_path(&mut self.tag_files, path, || {
            TagFile::load_from_vfs(vfs, path)
                .map_err(|err| debug!(path, %err, "failed to load .tag file"))
                .ok()
        })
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
        let model = cached_by_path(&mut self.tag_models, path, || {
            Md3Model::load_from_vfs(vfs, path)
                .map_err(|err| debug!(path, %err, "failed to load tag model"))
                .ok()
        });
        if let Some(model) = model {
            let last = model.frames.len().saturating_sub(1);
            if let Some(pose) =
                model.interpolate_tag_pose(tag, old_frame.min(last), frame.min(last), backlerp)
            {
                return Some((pose.origin, pose.axis));
            }
        } else if self.model_overrides_enabled()
            && let Some(scene) = cached_by_path(&mut self.glb_tag_scenes, path, || {
                GlbScene::load_override_from_vfs(vfs, path, &GlbLimits::runtime_prop())
                    .ok()
                    .flatten()
            })
            && let Some(pose) = scene.find_tag(tag)
        {
            return Some((pose.origin, pose.axis));
        }
        // Fallback: companion `.tag` file sharing the model's stem (`churchhill.md3` -> `.tag`).
        let stem = path.rsplit_once('.').map_or(path, |(s, _)| s);
        let sibling = format!("{stem}.tag");
        let file = self.tag_file(vfs, &sibling)?;
        let found = file.get(tag)?;
        Some((found.origin, found.axis))
    }
}

/// `cache[path]` keyed case-insensitively (lowercase keys), loading it on first use. Tag lookups
/// run every frame, so a hit on an already-lowercase path must not allocate.
fn cached_by_path<T>(
    cache: &mut HashMap<String, Option<Arc<T>>>,
    path: &str,
    load: impl FnOnce() -> Option<T>,
) -> Option<Arc<T>> {
    if let Some(hit) = cache.get(path) {
        return hit.clone();
    }
    cache
        .entry(path.to_ascii_lowercase())
        .or_insert_with(|| load().map(Arc::new))
        .clone()
}

#[inline]
fn ends_with_ignore_ascii_case(s: &str, suffix: &str) -> bool {
    s.len() >= suffix.len()
        && s.as_bytes()[s.len() - suffix.len()..].eq_ignore_ascii_case(suffix.as_bytes())
}

/// Whether a server model path is a vertex model the bridge can load (`.md3`, or `.mdc`
/// which `Md3Model::load_from_vfs` falls back to).
#[must_use]
pub fn is_vertex_model_path(path: &str) -> bool {
    ends_with_ignore_ascii_case(path, ".md3") || ends_with_ignore_ascii_case(path, ".mdc")
}

/// Whether a server model path is a legacy combined skeletal `.mds` model.
#[must_use]
pub fn is_mds_model_path(path: &str) -> bool {
    ends_with_ignore_ascii_case(path, ".mds")
}

/// Whether a server model path is a supported `.md3`, `.mdc`, or `.mds` model.
#[must_use]
pub fn is_renderable_model_path(path: &str) -> bool {
    is_vertex_model_path(path) || is_mds_model_path(path) || is_glb_model_path(path)
}

/// Whether a server model path is a glTF binary model (`.glb` / `.gltf`), as Native `.egw`
/// objectives network through `CS_MODELS`.
#[must_use]
pub fn is_glb_model_path(path: &str) -> bool {
    ends_with_ignore_ascii_case(path, ".glb") || ends_with_ignore_ascii_case(path, ".gltf")
}

/// Whether a server model path is a W:ET `.tag` file (`churchhill.tag`, `blitzbody.tag`, ...).
#[must_use]
pub fn is_tag_file_path(path: &str) -> bool {
    ends_with_ignore_ascii_case(path, ".tag")
}

/// Model scale from `angles2` (`ET_GAMEMODEL`, scaled movers); `ONE` when unset.
#[must_use]
pub fn entity_model_scale(scale: glam::Vec3) -> Vec3 {
    if scale.x == 0.0 && scale.y == 0.0 && scale.z == 0.0 {
        Vec3::ONE
    } else {
        et_scale_to_bevy(scale)
    }
}

/// Static frame-0 meshes of `path` and its LODs (`Md3LodSet`) routed through
/// [`Q3EnhancedMaterial`] when scripted in `ShaderLibrary`, cached per `(model_path, skin_path)`
/// in [`LiveAssets`] so projectiles, pickups, and props share GPU vertex buffers and the shared
/// [`ModelMaterialCache`] template materials (#206). Lightgrid lighting swaps in shared variants
/// from one [`LightgridLit`] on the entity root, so templates are never cloned per instance.
pub(super) fn model_parts_q3(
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
    let skin_map = skin.and_then(|s| weapons.skin(vfs, s));
    let prefetched = assets.prefetched_gamemodels.get(&key.0).cloned();
    let built = load_static_model_parts(
        path,
        prefetched,
        skin_map.as_deref(),
        shader,
        assets.model_overrides_enabled(),
        ctx,
    )
    .map(|resolved| {
        let radius = resolved.radius(glam::Vec3::ONE);
        LiveModelParts {
            lods: resolved.lods,
            radius,
            missing: false,
        }
    })
    .unwrap_or(LiveModelParts {
        missing: true,
        ..LiveModelParts::default()
    });
    let built = Arc::new(built);
    assets.static_models.insert(key, Arc::clone(&built));
    built
}

/// Single resolved visual representation for a non-constructible model or brush entity
/// (`CG_Mover` / `CG_Explosive` / `CG_General`, #382).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntityRenderModel<'a> {
    /// No drawable model (missing art or non-renderable entity).
    None,
    /// Inline BSP brush submodel (`cgs.inlineDrawModel[index]`).
    InlineBrush(usize),
    /// External `.md3` / `.mdc` / `.mds` model (`cgs.gameModels[...]`).
    External(&'a str),
}

/// Returns `true` when `path` (`.md3`/`.mdc`) has a priority-eligible sibling `.glb` override
/// in `vfs`, using O(1) VFS priority metadata without reading or parsing the `.glb` bytes (#122).
#[must_use]
pub(super) fn glb_override_available_in_vfs(vfs: &etgold_vfs::Vfs, path: &str) -> bool {
    let Some(glb_path) = glb_override_path(path) else {
        return false;
    };
    let Some([md3_path, mdc_path]) = mesh_path_candidates(path) else {
        return false;
    };
    let Some(override_prio) = vfs.priority(&glb_path) else {
        return false;
    };
    let highest_base = [md3_path.as_str(), mdc_path.as_str()]
        .into_iter()
        .filter_map(|p| vfs.priority(p))
        .min_by_key(|p| p.rank());
    !highest_base.is_some_and(|base| !override_prio.is_at_least(base))
}

/// Whether `path` resolves to a loadable `.md3` / `.mdc` / `.mds` model with at least one
/// drawable surface (or an active sibling `.glb` override in VFS), cached per VFS in
/// [`LiveAssets::model_available`] (#382, #122).
pub(super) fn external_model_available(
    assets: &mut LiveAssets,
    weapons: &mut WeaponAssetCache,
    vfs: Option<&etgold_vfs::Vfs>,
    path: &str,
) -> bool {
    let Some(vfs) = vfs else {
        return false;
    };
    if let Some(&avail) = assets.model_available.get(path) {
        return avail;
    }
    let avail = if is_mds_model_path(path) {
        assets
            .mds_model(vfs, path)
            .is_some_and(|m| !m.surfaces.is_empty())
    } else if is_vertex_model_path(path) {
        weapons
            .model(vfs, path)
            .is_some_and(|m| !m.surfaces.is_empty())
            || (assets.model_overrides_enabled() && glb_override_available_in_vfs(vfs, path))
    } else if is_glb_model_path(path) {
        vfs.priority(path).is_some()
    } else {
        false
    };
    assets.model_available.insert(path.to_owned(), avail);
    avail
}

/// Resolves the single visual model for a non-constructible model/brush entity (`CG_Mover` /
/// `CG_Explosive` / `CG_General`, #382).
///
/// Ordinary movers and breakables draw either their visible secondary external model
/// (`modelindex2`) OR their primary inline BSP brush / model — never both at once. If a
/// secondary external model is missing or unreadable, this falls back gracefully to the primary
/// brush or model (or [`EntityRenderModel::None`] when neither exists).
pub fn resolve_entity_render_model<'a>(
    session: &'a ClientGameSession,
    e_type: i32,
    state: Option<&EntityState>,
    inline_model: Option<usize>,
    model_path: Option<&'a str>,
    mut external_available: impl FnMut(&str) -> bool,
) -> EntityRenderModel<'a> {
    let modelindex2 = state.map_or(0, |s| s.modelindex2);
    let density = state.map_or(0, |s| s.density);
    let secondary_allowed = matches!(
        e_type,
        ET_MOVER | ET_ALARMBOX | ET_CONSTRUCTIBLE_MARKER | ET_EXPLOSIVE
    ) && !(e_type != ET_EXPLOSIVE && density & 2 != 0);
    if secondary_allowed
        && let Some(path) = cs_model_ref(session, modelindex2)
        && external_available(path)
    {
        return EntityRenderModel::External(path);
    }
    if let Some(index) = inline_model {
        return EntityRenderModel::InlineBrush(index);
    }
    let bmodel = state.is_some_and(|s| s.solid == SOLID_BMODEL);
    if !bmodel
        && let Some(path) =
            model_path.filter(|p| e_type == ET_GAMEMODEL || is_renderable_model_path(p))
        && (e_type == ET_GAMEMODEL || external_available(path))
    {
        return EntityRenderModel::External(path);
    }
    EntityRenderModel::None
}

#[cfg(test)]
mod glb_availability_tests {
    use super::*;

    #[test]
    fn external_model_available_checks_vfs_override_without_parsing_glb() {
        let dir_name = format!("etgold_ext_model_avail_{}", std::process::id());
        let root = std::env::temp_dir().join(dir_name);
        let _ = std::fs::remove_dir_all(&root);
        let prop_dir = root.join("etmain/models/props");
        std::fs::create_dir_all(&prop_dir).expect("create prop dir");
        // Write placeholder bytes that would fail `GlbScene::from_bytes` if parsed synchronously:
        // proving `external_model_available` uses O(1) VFS priority lookup instead of parsing.
        std::fs::write(prop_dir.join("crate.glb"), b"not-a-parsed-glb").expect("write glb");

        let vfs =
            etgold_vfs::Vfs::mount(etgold_vfs::VfsConfig::new(&root, "", "etmain")).expect("vfs");
        let mut assets = LiveAssets::default();
        let mut weapons = WeaponAssetCache::default();

        let crate_avail = external_model_available(
            &mut assets,
            &mut weapons,
            Some(&vfs),
            "models/props/crate.md3",
        );
        assert!(crate_avail);
        let missing_avail = external_model_available(
            &mut assets,
            &mut weapons,
            Some(&vfs),
            "models/props/missing.md3",
        );
        assert!(!missing_avail);

        // Disabling model overrides clears availability for GLB-only models.
        assets.sync_model_overrides(false);
        let disabled_avail = external_model_available(
            &mut assets,
            &mut weapons,
            Some(&vfs),
            "models/props/crate.md3",
        );
        assert!(!disabled_avail);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn live_assets_retains_caches_across_rescoped_vfs_and_clears_on_layer_change() {
        use std::io::Write;
        use zip::write::SimpleFileOptions;
        use zip::{CompressionMethod, ZipWriter};

        let pid = std::process::id();
        let root = std::env::temp_dir().join(format!("etgold-live-assets-rescope-{pid}"));
        let _ = std::fs::remove_dir_all(&root);
        let etmain = root.join("etmain");
        std::fs::create_dir_all(&etmain).unwrap();

        let write_pk3 = |name: &str, entries: &[(&str, &[u8])]| {
            let file = std::fs::File::create(etmain.join(name)).unwrap();
            let mut writer = ZipWriter::new(file);
            let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
            for &(entry, bytes) in entries {
                writer.start_file(entry, opts).unwrap();
                writer.write_all(bytes).unwrap();
            }
            writer.finish().unwrap();
        };
        write_pk3(
            "pak0.pk3",
            &[
                ("maps/oasis.bsp", b"oasis"),
                ("maps/goldrush.bsp", b"goldrush"),
            ],
        );
        write_pk3("custom_map.pk3", &[("maps/custom.bsp", b"custom")]);

        let base = etgold_vfs::Vfs::mount(etgold_vfs::VfsConfig::new(&root, "", "etmain")).unwrap();
        let mut oasis = base.rescoped();
        oasis.set_local_map_scope(Some("oasis"));
        let vfs_oasis = Arc::new(oasis);

        let mut goldrush = base.rescoped();
        goldrush.set_local_map_scope(Some("goldrush"));
        let vfs_goldrush = Arc::new(goldrush);

        let mut custom = base.rescoped();
        custom.set_local_map_scope(Some("custom"));
        let vfs_custom = Arc::new(custom);

        let mut assets = LiveAssets::default();
        assets.sync_vfs(&vfs_oasis);
        assets
            .model_available
            .insert("models/props/crate.md3".to_owned(), true);
        assets.tag_files.insert("models/tank.tag".to_owned(), None);

        // Rescoped VFS with identical active layers keeps LiveAssets warm.
        assets.sync_vfs(&vfs_goldrush);
        assert_eq!(assets.model_available.len(), 1);
        assert_eq!(assets.tag_files.len(), 1);

        // Changing active layers (custom_map.pk3 activated) clears LiveAssets.
        assets.sync_vfs(&vfs_custom);
        assert!(assets.model_available.is_empty());
        assert!(assets.tag_files.is_empty());

        let _ = std::fs::remove_dir_all(&root);
    }
}
