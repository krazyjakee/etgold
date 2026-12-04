//! Off-thread model, skin, character, and weapon prewarming with CPU-cache reuse across maps.

use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;

use etgold_bsp::BspMap;
use etgold_models::{
    GlbLimits, GlbScene, Md3LodSet, MdsModel, SkinMapping, glb_override_path, mesh_path_candidates,
};
use etgold_vfs::Vfs;

use super::batch::{join_scoped, parallel_map_chunks};
use crate::render::bsp_loader::MapPrecacheLists;
use crate::render::characters::CharacterCache;
use crate::render::weapons::WeaponAssetCache;

/// Maximum number of parsed CPU `Md3LodSet` / `GlbScene` entries retained across map switches on
/// the same VFS before trimming back to the current map's active set.
const MAX_RETAINED_CPU_MODELS: usize = 512;

#[inline]
fn ends_with_ignore_ascii_case(s: &str, suffix: &str) -> bool {
    s.len() >= suffix.len()
        && s.as_bytes()[s.len() - suffix.len()..].eq_ignore_ascii_case(suffix.as_bytes())
}

#[inline]
fn is_vertex_model_path(path: &str) -> bool {
    ends_with_ignore_ascii_case(path, ".md3") || ends_with_ignore_ascii_case(path, ".mdc")
}

#[inline]
fn is_mds_model_path(path: &str) -> bool {
    ends_with_ignore_ascii_case(path, ".mds")
}

/// O(1) VFS priority check for whether `path` (`.md3`/`.mdc`) has an active sibling `.glb`
/// override, avoiding disk/archive reads when none exists.
fn glb_override_eligible_in_vfs(vfs: &Vfs, path: &str) -> bool {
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

/// Loads a `misc_gamemodel` / `CS_MODELS` LOD set keyed by its lowercase VFS path.
fn load_gamemodel(vfs: &Vfs, path: String) -> Option<(String, Arc<Md3LodSet>)> {
    let set = Md3LodSet::load_from_vfs(vfs, &path).ok()?;
    Some((path.to_ascii_lowercase(), Arc::new(set)))
}

/// Loads a sibling `.glb` static-prop override keyed by its lowercase `.md3`/`.mdc` VFS path.
fn load_glb_override(vfs: &Vfs, path: String) -> Option<(String, Arc<GlbScene>)> {
    let scene = GlbScene::load_override_from_vfs(vfs, &path, &GlbLimits::runtime_prop())
        .ok()
        .flatten()?;
    Some((path.to_ascii_lowercase(), Arc::new(scene)))
}

/// Inputs of [`prefetch_models`].
pub(super) struct ModelPrefetchInput<'a> {
    pub(super) bsp: &'a BspMap,
    pub(super) vfs: &'a Vfs,
    pub(super) precache: &'a MapPrecacheLists,
    pub(super) cached_gamemodels: HashMap<String, Arc<Md3LodSet>>,
    pub(super) cached_glb_overrides: HashMap<String, Arc<GlbScene>>,
    pub(super) model_overrides: bool,
    pub(super) max_workers: usize,
}

/// Outputs of [`prefetch_models`].
pub(super) struct PrefetchedModels {
    pub(super) shader_names: BTreeSet<String>,
    pub(super) gamemodels: HashMap<String, Arc<Md3LodSet>>,
    pub(super) glb_overrides: HashMap<String, Arc<GlbScene>>,
}

/// Collects replacement shader names from a list of `.skin` VFS paths (populating
/// [`WeaponAssetCache`] when available so runtime `weapons.skin(vfs, path)` hits cache).
fn prewarm_skin_shaders(
    vfs: &Vfs,
    skin_paths: &[String],
    mut weapons: Option<&mut WeaponAssetCache>,
) -> Vec<String> {
    let mut shaders = Vec::new();
    for path in skin_paths {
        let skin = match weapons.as_deref_mut() {
            Some(weaps) => weaps.skin(vfs, path),
            None => SkinMapping::load_from_vfs(vfs, path).ok().map(Arc::new),
        };
        if let Some(skin) = skin {
            for entry in skin.entries() {
                if !entry.shader.trim().is_empty() {
                    shaders.push(entry.shader.clone());
                }
            }
        }
    }
    shaders
}

/// Pre-warms stock characters, held weapons, `misc_gamemodel`s, and server-registered
/// `CS_MODELS` / `CS_SKINS` / `CS_SHADERS` concurrently so the full set of map + model shader
/// textures can be decoded in parallel, while reusing parsed CPU `Md3LodSet` / `GlbScene` models
/// across map switches on the same VFS.
pub(super) fn prefetch_models(
    input: ModelPrefetchInput<'_>,
    characters: Option<&mut CharacterCache>,
    weapons: Option<&mut WeaponAssetCache>,
) -> PrefetchedModels {
    let ModelPrefetchInput {
        bsp,
        vfs,
        precache,
        mut cached_gamemodels,
        mut cached_glb_overrides,
        model_overrides,
        max_workers,
    } = input;

    let mut vertex_models_by_lower: HashMap<String, String> = HashMap::new();
    let mut skin_paths: Vec<String> = Vec::new();
    let mut mds_paths: Vec<String> = Vec::new();

    for spawn in crate::render::gamemodels::extract_misc_gamemodels(bsp) {
        let trimmed = spawn.model.trim();
        if !trimmed.is_empty() {
            vertex_models_by_lower
                .entry(trimmed.to_ascii_lowercase())
                .or_insert_with(|| trimmed.to_owned());
        }
        if let Some(skin) = spawn.skin {
            let skin_trimmed = skin.trim();
            if !skin_trimmed.is_empty() {
                skin_paths.push(skin_trimmed.to_owned());
            }
        }
    }
    for model in &precache.cs_models {
        let trimmed = model.trim();
        if trimmed.is_empty() || trimmed.starts_with('*') {
            continue;
        }
        if is_vertex_model_path(trimmed) {
            vertex_models_by_lower
                .entry(trimmed.to_ascii_lowercase())
                .or_insert_with(|| trimmed.to_owned());
        } else if is_mds_model_path(trimmed) {
            mds_paths.push(trimmed.to_owned());
        }
    }
    for skin in &precache.cs_skins {
        let trimmed = skin.trim();
        if !trimmed.is_empty() {
            skin_paths.push(trimmed.to_owned());
        }
    }
    skin_paths.sort_unstable();
    skin_paths.dedup();
    mds_paths.sort_unstable();
    mds_paths.dedup();

    let mut missing_vertex_paths: Vec<String> = vertex_models_by_lower
        .iter()
        .filter(|(lower, _)| !cached_gamemodels.contains_key(*lower))
        .map(|(_, path)| path.clone())
        .collect();
    missing_vertex_paths.sort_unstable();

    let mut model_shader_names: BTreeSet<String> = BTreeSet::new();
    for shader in &precache.cs_shaders {
        let trimmed = shader.trim();
        let stripped = trimmed.strip_prefix('*').unwrap_or(trimmed).trim();
        if !stripped.is_empty() {
            model_shader_names.insert(stripped.to_owned());
        }
    }

    let loaded_gamemodels: Vec<(String, Arc<Md3LodSet>)> = if max_workers > 1 {
        let gm_workers = max_workers.saturating_sub(1).max(1);
        let skin_paths_ref = &skin_paths;
        let mds_paths_ref = &mds_paths;
        let (char_shaders, weap_and_skin_shaders, mds_shaders, gm_loaded) =
            std::thread::scope(|scope| {
                let char_h = characters.map(|chars| {
                    scope.spawn(move || {
                        chars.prewarm_stock(vfs);
                        chars.stock_surface_shaders()
                    })
                });
                let weap_h = scope.spawn(move || {
                    let mut shaders = Vec::new();
                    if let Some(weaps) = weapons {
                        shaders.extend(weaps.prewarm_stock(vfs));
                        shaders.extend(prewarm_skin_shaders(vfs, skin_paths_ref, Some(weaps)));
                    } else {
                        shaders.extend(prewarm_skin_shaders(vfs, skin_paths_ref, None));
                    }
                    shaders
                });
                let mds_h = (!mds_paths_ref.is_empty()).then(|| {
                    scope.spawn(move || {
                        let mut shaders = Vec::new();
                        for path in mds_paths_ref {
                            if let Ok(model) = MdsModel::load_from_vfs(vfs, path) {
                                for surf in &model.surfaces {
                                    if !surf.shader.trim().is_empty() {
                                        shaders.push(surf.shader.clone());
                                    }
                                }
                            }
                        }
                        shaders
                    })
                });
                let gm_loaded = parallel_map_chunks(missing_vertex_paths, gm_workers, |chunk| {
                    chunk
                        .into_iter()
                        .filter_map(|path| load_gamemodel(vfs, path))
                        .collect()
                });
                let char_shaders = char_h.map(join_scoped).unwrap_or_default();
                let weap_shaders = join_scoped(weap_h);
                let mds_shaders = mds_h.map(join_scoped).unwrap_or_default();
                (char_shaders, weap_shaders, mds_shaders, gm_loaded)
            });
        model_shader_names.extend(char_shaders);
        model_shader_names.extend(weap_and_skin_shaders);
        model_shader_names.extend(mds_shaders);
        gm_loaded
    } else {
        if let Some(characters) = characters {
            characters.prewarm_stock(vfs);
            model_shader_names.extend(characters.stock_surface_shaders());
        }
        if let Some(weapons) = weapons {
            model_shader_names.extend(weapons.prewarm_stock(vfs));
            model_shader_names.extend(prewarm_skin_shaders(vfs, &skin_paths, Some(weapons)));
        } else {
            model_shader_names.extend(prewarm_skin_shaders(vfs, &skin_paths, None));
        }
        for path in &mds_paths {
            if let Ok(model) = MdsModel::load_from_vfs(vfs, path) {
                for surf in &model.surfaces {
                    if !surf.shader.trim().is_empty() {
                        model_shader_names.insert(surf.shader.clone());
                    }
                }
            }
        }
        missing_vertex_paths
            .into_iter()
            .filter_map(|path| load_gamemodel(vfs, path))
            .collect()
    };

    for (lower, set) in loaded_gamemodels {
        cached_gamemodels.insert(lower, set);
    }
    if cached_gamemodels.len() > MAX_RETAINED_CPU_MODELS {
        cached_gamemodels.retain(|lower, _| vertex_models_by_lower.contains_key(lower));
    }

    // Harvest surface shaders only for models active on this map so GPU TextureCache decodes
    // textures needed now while retained CPU models stay warm across map switches.
    for lower in vertex_models_by_lower.keys() {
        if let Some(set) = cached_gamemodels.get(lower) {
            for lod in &set.lods {
                for idx in 0..lod.surfaces.len() {
                    if let Some(shader) = lod.resolve_shader(idx, None) {
                        model_shader_names.insert(shader.to_owned());
                    }
                }
            }
        }
    }

    if model_overrides {
        let mut glb_candidates: Vec<String> = vertex_models_by_lower
            .iter()
            .filter(|(lower, path)| {
                if cached_glb_overrides.contains_key(*lower) {
                    return false;
                }
                let md3_is_animated = cached_gamemodels
                    .get(*lower)
                    .is_some_and(|set| set.lods.first().is_some_and(|m| m.frames.len() > 1));
                !md3_is_animated && glb_override_eligible_in_vfs(vfs, path)
            })
            .map(|(_, path)| path.clone())
            .collect();
        glb_candidates.sort_unstable();
        if !glb_candidates.is_empty() {
            let loaded_glbs = parallel_map_chunks(glb_candidates, max_workers, |chunk| {
                chunk
                    .into_iter()
                    .filter_map(|path| load_glb_override(vfs, path))
                    .collect()
            });
            for (lower, scene) in loaded_glbs {
                cached_glb_overrides.insert(lower, scene);
            }
        }
        if cached_glb_overrides.len() > MAX_RETAINED_CPU_MODELS {
            cached_glb_overrides.retain(|lower, _| vertex_models_by_lower.contains_key(lower));
        }
    } else {
        cached_glb_overrides.clear();
    }

    PrefetchedModels {
        shader_names: model_shader_names,
        gamemodels: cached_gamemodels,
        glb_overrides: cached_glb_overrides,
    }
}
