//! Runtime `.char` characters (`CG_RegisterCharacter`) and per-entity animation state
//! (`CG_RunLerpFrameRate`, `CG_SwingAngles`, `CG_PlayerAngles`).
//!
//! A [`LoadedCharacter`] bundles the `.mdm` body, its `.skin`, `md3_*` accessories, the HUD head
//! (used in-game on `tag_head`), the flattened `.anim` table, every referenced `.mdx` skeleton,
//! and the parsed `.script`. [`LerpFrame`] turns networked `legsAnim` / `torsoAnim` indices into
//! interpolated `.mdx` frames.

use std::collections::HashMap;
use std::sync::Arc;

use etgold_vfs::Vfs;
use glam::{Mat4, Vec3};

use crate::anim::{AnimGroup, CharacterDef};
use crate::animscript::{ANIMFL_LADDERANIM, AnimScript, CharacterAnimations};
use crate::error::ModelError;
use crate::md3::Md3Model;
use crate::mdm::MdmModel;
use crate::mdx::MdxSkeleton;
use crate::skin::SkinMapping;
use crate::types::{SkeletonPose, TagPose};

mod angles;
mod lerp;

pub use angles::{PlayerAngleInput, PlayerAngles, Swing, angle_subtract};
pub use lerp::{LerpFrame, LerpPart};

/// Class file stems in `PC_*` order (`bg_classes.c`).
pub const CLASS_CHARACTER_NAMES: [&str; 5] = ["soldier", "medic", "engineer", "fieldops", "cvops"];

/// Stock character file for a team/class (`characters/temperate/<axis|allied>/<class>.char`).
#[must_use]
pub fn character_file(axis: bool, class: usize) -> Option<String> {
    let name = CLASS_CHARACTER_NAMES.get(class)?;
    let team = if axis { "axis" } else { "allied" };
    Some(format!("characters/temperate/{team}/{name}.char"))
}

/// `COM_StripExtension`.
fn strip_extension(path: &str) -> &str {
    match path.rfind('.') {
        Some(dot) if !path[dot..].contains('/') => &path[..dot],
        _ => path,
    }
}

/// Character accessory slots (`accType_t`) and where they attach.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AccessoryKind {
    /// `md3_beltr` -> `tag_bright`.
    BeltLeft,
    /// `md3_beltl` -> `tag_bleft`.
    BeltRight,
    /// `md3_belt` -> `tag_ubelt`.
    Belt,
    /// `md3_back` -> `tag_back`.
    Back,
    /// `md3_weapon` -> `tag_weapon`.
    Weapon,
    /// `md3_weapon2` -> `tag_weapon2`.
    Weapon2,
    /// `md3_hat` -> head `tag_mouth`.
    Hat,
    /// `md3_hat2` -> head `tag_mouth`.
    Mouth2,
    /// `md3_hat3` -> head `tag_mouth`.
    Mouth3,
    /// `md3_rank` -> head `tag_mouth` (only drawn for rank > 0).
    Rank,
}

impl AccessoryKind {
    /// All slots with their `.skin` keys (`cg_accessories` + `cg_headAccessories`).
    pub const ALL: [(Self, &'static str); 10] = [
        (Self::BeltLeft, "md3_beltr"),
        (Self::BeltRight, "md3_beltl"),
        (Self::Belt, "md3_belt"),
        (Self::Back, "md3_back"),
        (Self::Weapon, "md3_weapon"),
        (Self::Weapon2, "md3_weapon2"),
        (Self::Hat, "md3_hat"),
        (Self::Rank, "md3_rank"),
        (Self::Mouth2, "md3_hat2"),
        (Self::Mouth3, "md3_hat3"),
    ];

    /// `true` when the accessory hangs off the head model instead of the body.
    #[must_use]
    pub fn on_head(self) -> bool {
        matches!(self, Self::Hat | Self::Mouth2 | Self::Mouth3 | Self::Rank)
    }

    /// Parent tag name (`CG_Player`).
    #[must_use]
    pub fn tag(self) -> &'static str {
        match self {
            Self::BeltLeft => "tag_bright",
            Self::BeltRight => "tag_bleft",
            Self::Belt => "tag_ubelt",
            Self::Back => "tag_back",
            Self::Weapon => "tag_weapon",
            Self::Weapon2 => "tag_weapon2",
            Self::Hat | Self::Mouth2 | Self::Mouth3 | Self::Rank => "tag_mouth",
        }
    }
}

/// A loaded `md3_*` accessory.
#[derive(Debug, Clone, PartialEq)]
pub struct CharacterAccessory {
    /// Slot.
    pub kind: AccessoryKind,
    /// Model path.
    pub model_path: String,
    /// Model (`.md3` / `.mdc`).
    pub model: Md3Model,
    /// `<model>_<skin>.skin`, when present.
    pub skin: Option<SkinMapping>,
}

/// Everything needed to draw and animate one `.char`.
#[derive(Debug, Clone, PartialEq)]
pub struct LoadedCharacter {
    /// `.char` path.
    pub char_path: String,
    /// Parsed `.char`.
    pub def: CharacterDef,
    /// Body `.mdm`.
    pub mesh: MdmModel,
    /// `<mesh>_<skin>.skin`.
    pub skin: Option<SkinMapping>,
    /// Accessories found in the body skin.
    pub accessories: Vec<CharacterAccessory>,
    /// In-game head (`hudhead`) and its skin.
    pub head: Option<(Md3Model, Option<SkinMapping>)>,
    /// `undressedCorpseModel` and its `<model>_<undressedCorpseSkin>.skin`: the body of a
    /// corpse whose uniform a Covert Ops took (`ET_CORPSE` with `time2 == 1`).
    pub undressed_corpse: Option<(MdmModel, Option<SkinMapping>)>,
    /// Flattened `.anim` group (networked indices).
    pub animations: CharacterAnimations,
    /// Skeleton per `animations.mdx_paths` entry (`None` if it failed to load).
    pub skeletons: Vec<Option<Arc<MdxSkeleton>>>,
    /// Parsed `.script` (`None` if missing).
    pub script: Option<AnimScript>,
    /// `<mesh>.gibs` model paths (`CG_ParseGibModels`; empty when the file is missing, as on
    /// stock 2.60b `etmain`).
    pub gib_models: Vec<String>,
    /// Non-fatal load diagnostics.
    pub warnings: Vec<String>,
}

/// Most `.gibs` entries a character keeps (`MAX_GIB_MODELS`).
pub const MAX_GIB_MODELS: usize = 16;

/// `CG_ParseGibModels`: the whitespace-separated model paths of a `<mesh>.gibs` file (at most
/// [`MAX_GIB_MODELS`]).
#[must_use]
pub fn parse_gib_models(text: &str) -> Vec<String> {
    text.split_whitespace()
        .map(|t| t.trim_matches('"').to_owned())
        .filter(|t| !t.is_empty())
        .take(MAX_GIB_MODELS)
        .collect()
}

/// `<mesh without extension>.gibs` for a `.char` `mesh` path.
#[must_use]
pub fn gibs_path(mesh_path: &str) -> String {
    format!("{}.gibs", strip_extension(mesh_path))
}

/// Normalizes a VFS asset path to lowercase forward-slash form for cache deduplication.
fn normalize_asset_path(path: &str) -> String {
    path.replace('\\', "/").to_ascii_lowercase()
}

/// Cached parsed `.anim` group + `.script` bundle shared across characters that reference the
/// same animation group and script (`human_base.anim` + `human_base.script`), avoiding redundant
/// parsing across all stock classes.
#[derive(Debug, Clone)]
struct CachedAnimBundle {
    animations: CharacterAnimations,
    script: Option<AnimScript>,
}

/// Cache key for precomputed `calc_move_speeds()` results: identical `(group, script)` pairs
/// with matching `tag_footleft`/`tag_footright` bone indices and offsets yield identical speeds.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct MoveSpeedCacheKey {
    group_key: String,
    script_key: String,
    foot_l_bone: usize,
    foot_l_offset: [u32; 3],
    foot_r_bone: usize,
    foot_r_offset: [u32; 3],
}

fn move_speed_cache_key(
    group_key: &str,
    script_key: &str,
    mesh: &MdmModel,
) -> Option<MoveSpeedCacheKey> {
    let foot_l_idx = mesh.find_tag_index("tag_footleft")?;
    let foot_r_idx = mesh.find_tag_index("tag_footright")?;
    let foot_l = &mesh.tags[foot_l_idx];
    let foot_r = &mesh.tags[foot_r_idx];
    Some(MoveSpeedCacheKey {
        group_key: group_key.to_owned(),
        script_key: script_key.to_owned(),
        foot_l_bone: foot_l.bone_index as usize,
        foot_l_offset: foot_l.offset.to_array().map(f32::to_bits),
        foot_r_bone: foot_r.bone_index as usize,
        foot_r_offset: foot_r.offset.to_array().map(f32::to_bits),
    })
}

/// Shared CPU asset cache for [`LoadedCharacter::load_from_vfs_with_skeletons`]: deduplicates
/// `.mdx` skeletons, `.mdm` bodies, `.md3`/`.mdc` heads & accessories, `.skin` files, parsed
/// `.anim`/`.script` bundles, and `calc_move_speeds()` results by normalized VFS path.
#[derive(Debug, Clone, Default)]
pub struct SkeletonCache {
    skeletons: HashMap<String, Option<Arc<MdxSkeleton>>>,
    mdms: HashMap<String, Option<Arc<MdmModel>>>,
    md3s: HashMap<String, Option<Arc<Md3Model>>>,
    skins: HashMap<String, Option<Arc<SkinMapping>>>,
    anim_bundles: HashMap<(String, String), Arc<CachedAnimBundle>>,
    move_speeds: HashMap<MoveSpeedCacheKey, Arc<[i32]>>,
}

impl SkeletonCache {
    /// Return the shared skeleton for `path`, loading and parsing it on first use. A load error
    /// is appended to `warnings` the first time only; later lookups return the cached `None`.
    pub fn get_or_load(
        &mut self,
        vfs: &Vfs,
        path: &str,
        warnings: &mut Vec<String>,
    ) -> Option<Arc<MdxSkeleton>> {
        self.skeletons
            .entry(normalize_asset_path(path))
            .or_insert_with(|| {
                MdxSkeleton::load_from_vfs(vfs, path)
                    .map(Arc::new)
                    .map_err(|e| warnings.push(format!("{path}: {e}")))
                    .ok()
            })
            .clone()
    }

    fn get_or_load_mdm_required(&mut self, vfs: &Vfs, path: &str) -> Result<MdmModel, ModelError> {
        let key = normalize_asset_path(path);
        if let Some(Some(cached)) = self.mdms.get(&key) {
            return Ok((**cached).clone());
        }
        let loaded = MdmModel::load_from_vfs(vfs, path)?;
        self.mdms.insert(key, Some(Arc::new(loaded.clone())));
        Ok(loaded)
    }

    fn get_or_load_mdm_optional(
        &mut self,
        vfs: &Vfs,
        path: &str,
        warnings: &mut Vec<String>,
    ) -> Option<MdmModel> {
        let key = normalize_asset_path(path);
        self.mdms
            .entry(key)
            .or_insert_with(|| {
                MdmModel::load_from_vfs(vfs, path)
                    .map(Arc::new)
                    .map_err(|e| warnings.push(format!("{path}: {e}")))
                    .ok()
            })
            .as_deref()
            .cloned()
    }

    fn get_or_load_md3(
        &mut self,
        vfs: &Vfs,
        path: &str,
        warnings: &mut Vec<String>,
    ) -> Option<Md3Model> {
        let key = normalize_asset_path(path);
        self.md3s
            .entry(key)
            .or_insert_with(|| {
                Md3Model::load_from_vfs(vfs, path)
                    .map(Arc::new)
                    .map_err(|e| warnings.push(format!("{path}: {e}")))
                    .ok()
            })
            .as_deref()
            .cloned()
    }

    fn get_or_load_skin(
        &mut self,
        vfs: &Vfs,
        path: &str,
        warnings: Option<&mut Vec<String>>,
    ) -> Option<SkinMapping> {
        let key = normalize_asset_path(path);
        self.skins
            .entry(key)
            .or_insert_with(|| match SkinMapping::load_from_vfs(vfs, path) {
                Ok(skin) => Some(Arc::new(skin)),
                Err(e) => {
                    if let Some(warnings) = warnings {
                        warnings.push(format!("{path}: {e}"));
                    }
                    None
                }
            })
            .as_deref()
            .cloned()
    }

    fn get_or_load_anim_bundle(
        &mut self,
        vfs: &Vfs,
        group_path: &str,
        script_path: Option<&str>,
        warnings: &mut Vec<String>,
    ) -> Result<Arc<CachedAnimBundle>, ModelError> {
        let key = (
            normalize_asset_path(group_path),
            script_path.map(normalize_asset_path).unwrap_or_default(),
        );
        if let Some(cached) = self.anim_bundles.get(&key) {
            return Ok(Arc::clone(cached));
        }
        let group = AnimGroup::load_from_vfs(vfs, group_path)?;
        let mut animations = CharacterAnimations::from_group(&group);
        let script = match script_path {
            Some(path) => match vfs.read_bytes(path) {
                Ok(bytes) => {
                    let text = String::from_utf8_lossy(&bytes);
                    match AnimScript::parse(&text, &mut animations) {
                        Ok(script) => {
                            warnings.extend(script.warnings.iter().map(|w| format!("{path}: {w}")));
                            Some(script)
                        }
                        Err(e) => {
                            warnings.push(format!("{path}: {e}"));
                            None
                        }
                    }
                }
                Err(e) => {
                    warnings.push(format!("{path}: {e}"));
                    None
                }
            },
            None => None,
        };
        let bundle = Arc::new(CachedAnimBundle { animations, script });
        self.anim_bundles.insert(key, Arc::clone(&bundle));
        Ok(bundle)
    }

    /// Number of cached skeleton paths (including failed loads).
    #[must_use]
    pub fn len(&self) -> usize {
        self.skeletons.len()
    }

    /// `true` when no skeleton path has been looked up yet.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.skeletons.is_empty()
    }

    /// Forget every cached skeleton, model, skin, and animation bundle (e.g. after a VFS change).
    pub fn clear(&mut self) {
        self.skeletons.clear();
        self.mdms.clear();
        self.md3s.clear();
        self.skins.clear();
        self.anim_bundles.clear();
        self.move_speeds.clear();
    }

    /// Adopts every path of `other` this cache does not hold yet (merging a copy that loaded
    /// characters on another thread, so the shared `Arc`s stay unique per path).
    pub fn absorb(&mut self, other: Self) {
        for (path, skeleton) in other.skeletons {
            self.skeletons.entry(path).or_insert(skeleton);
        }
        for (path, mdm) in other.mdms {
            self.mdms.entry(path).or_insert(mdm);
        }
        for (path, md3) in other.md3s {
            self.md3s.entry(path).or_insert(md3);
        }
        for (path, skin) in other.skins {
            self.skins.entry(path).or_insert(skin);
        }
        for (key, bundle) in other.anim_bundles {
            self.anim_bundles.entry(key).or_insert(bundle);
        }
        for (key, speeds) in other.move_speeds {
            self.move_speeds.entry(key).or_insert(speeds);
        }
    }
}

impl LoadedCharacter {
    /// Load a character the way `CG_RegisterCharacter` + `CG_ParseAnimationFiles` do.
    /// Only the `.char`, `.mdm` and `.anim` are mandatory; everything else degrades gracefully.
    pub fn load_from_vfs(vfs: &Vfs, char_path: &str) -> Result<Self, ModelError> {
        Self::load_from_vfs_with_skeletons(vfs, char_path, &mut SkeletonCache::default())
    }

    /// [`Self::load_from_vfs`] resolving `.mdx` skeletons, `.mdm`/`.md3` models, `.skin` files,
    /// `.anim`/`.script` bundles, and `calc_move_speeds()` through a shared [`SkeletonCache`] so
    /// characters sharing assets parse them once per normalized VFS path.
    pub fn load_from_vfs_with_skeletons(
        vfs: &Vfs,
        char_path: &str,
        skeleton_cache: &mut SkeletonCache,
    ) -> Result<Self, ModelError> {
        let def = CharacterDef::load_from_vfs(vfs, char_path)?;
        let mut warnings = Vec::new();
        let mesh_path = def.mesh.clone().ok_or_else(|| ModelError::ParseText {
            format: "char",
            line: 0,
            message: format!("{char_path}: missing 'mesh'"),
        })?;
        let mesh = skeleton_cache.get_or_load_mdm_required(vfs, &mesh_path)?;
        let skin_name = def.skin.clone().unwrap_or_default();
        let skin_path = format!("{}_{skin_name}.skin", strip_extension(&mesh_path));
        let skin = skeleton_cache.get_or_load_skin(vfs, &skin_path, Some(&mut warnings));

        let mut accessories = Vec::new();
        if let Some(skin) = &skin {
            for (kind, key) in AccessoryKind::ALL {
                let Some(model_path) = skin.get(key) else {
                    continue;
                };
                if let Some(model) = skeleton_cache.get_or_load_md3(vfs, model_path, &mut warnings)
                {
                    let acc_skin = format!("{}_{skin_name}.skin", strip_extension(model_path));
                    accessories.push(CharacterAccessory {
                        kind,
                        model_path: model_path.to_owned(),
                        model,
                        skin: skeleton_cache.get_or_load_skin(vfs, &acc_skin, None),
                    });
                }
            }
        }

        let head = def.hud_head.as_deref().and_then(|path| {
            skeleton_cache
                .get_or_load_md3(vfs, path, &mut warnings)
                .map(|model| {
                    let skin = def
                        .hud_head_skin
                        .as_deref()
                        .and_then(|s| skeleton_cache.get_or_load_skin(vfs, s, None));
                    (model, skin)
                })
        });

        // `CG_RegisterCharacter`: `<undressedCorpseModel>_<undressedCorpseSkin>.skin`.
        let undressed_corpse = def.undressed_corpse_model.as_deref().and_then(|path| {
            skeleton_cache
                .get_or_load_mdm_optional(vfs, path, &mut warnings)
                .map(|model| {
                    let skin_path = format!(
                        "{}_{}.skin",
                        strip_extension(path),
                        def.undressed_corpse_skin.as_deref().unwrap_or_default()
                    );
                    (
                        model,
                        skeleton_cache.get_or_load_skin(vfs, &skin_path, None),
                    )
                })
        });

        let group_path = def
            .animation_group
            .clone()
            .ok_or_else(|| ModelError::ParseText {
                format: "char",
                line: 0,
                message: format!("{char_path}: missing 'animationgroup'"),
            })?;
        let bundle = skeleton_cache.get_or_load_anim_bundle(
            vfs,
            &group_path,
            def.animation_script.as_deref(),
            &mut warnings,
        )?;
        let animations = bundle.animations.clone();
        let script = bundle.script.clone();
        let skeletons: Vec<Option<Arc<MdxSkeleton>>> = animations
            .mdx_paths
            .iter()
            .map(|path| skeleton_cache.get_or_load(vfs, path, &mut warnings))
            .collect();

        // `CG_ParseGibModels(<mesh>)`: optional; models are resolved when a gib is launched.
        let gib_models = vfs
            .read_bytes(&gibs_path(&mesh_path))
            .map(|bytes| parse_gib_models(&String::from_utf8_lossy(&bytes)))
            .unwrap_or_default();

        let group_key = normalize_asset_path(&group_path);
        let script_key = def
            .animation_script
            .as_deref()
            .map(normalize_asset_path)
            .unwrap_or_default();
        let speed_key = move_speed_cache_key(&group_key, &script_key, &mesh);
        let mut character = Self {
            char_path: char_path.to_owned(),
            def,
            mesh,
            skin,
            accessories,
            head,
            undressed_corpse,
            animations,
            skeletons,
            script,
            gib_models,
            warnings,
        };
        if let Some(key) = speed_key {
            if let Some(cached_speeds) = skeleton_cache.move_speeds.get(&key)
                && cached_speeds.len() == character.animations.animations.len()
            {
                for (anim, &speed) in character
                    .animations
                    .animations
                    .iter_mut()
                    .zip(cached_speeds.iter())
                {
                    anim.move_speed = speed;
                }
            } else {
                character.calc_move_speeds();
                let speeds: Arc<[i32]> = character
                    .animations
                    .animations
                    .iter()
                    .map(|a| a.move_speed)
                    .collect();
                skeleton_cache.move_speeds.insert(key, speeds);
            }
        } else {
            character.calc_move_speeds();
        }
        Ok(character)
    }

    /// `CG_CalcMoveSpeeds`: derive `moveSpeed` for animations declared with `-1` from the
    /// contact foot's travel (`tag_footleft` / `tag_footright`).
    pub fn calc_move_speeds(&mut self) {
        let (Some(foot_l_idx), Some(foot_r_idx)) = (
            self.mesh.find_tag_index("tag_footleft"),
            self.mesh.find_tag_index("tag_footright"),
        ) else {
            return;
        };
        let foot_l_bone = self.mesh.tags[foot_l_idx].bone_index as usize;
        let foot_l_offset = self.mesh.tags[foot_l_idx].offset;
        let foot_r_bone = self.mesh.tags[foot_r_idx].bone_index as usize;
        let foot_r_offset = self.mesh.tags[foot_r_idx].offset;

        let mut bone_matrices = Vec::new();
        let mut cached_mdx: Option<usize> = None;
        let mut subset = Vec::new();

        for i in 0..self.animations.animations.len() {
            let anim = &self.animations.animations[i];
            if anim.move_speed >= 0 || anim.num_frames <= 0 {
                continue;
            }
            let mdx_index = anim.mdx_index;
            let Some(skel) = self.skeletons.get(mdx_index).and_then(Option::as_deref) else {
                continue;
            };
            if foot_l_bone >= skel.bones.len() || foot_r_bone >= skel.bones.len() {
                continue;
            }
            if cached_mdx != Some(mdx_index) {
                subset = skel.ancestor_bone_order(&[foot_l_bone, foot_r_bone]);
                cached_mdx = Some(mdx_index);
            }
            let Ok(first_frame) = usize::try_from(anim.first_frame) else {
                continue;
            };
            let Ok(num_frames) = usize::try_from(anim.num_frames) else {
                continue;
            };
            if num_frames == 0 || first_frame.saturating_add(num_frames) > skel.frames.len() {
                continue;
            }
            let ladder = anim.flags & ANIMFL_LADDERANIM != 0;
            let mut old = [Vec3::ZERO; 2];
            let mut total = 0.0f32;
            let mut ok = true;
            for j in 0..num_frames {
                let f = first_frame + j;
                if skel
                    .evaluate_bone_subset_into(f, &subset, &mut bone_matrices)
                    .is_err()
                {
                    ok = false;
                    break;
                }
                let o = [
                    bone_matrices[foot_l_bone].transform_point3(foot_l_offset),
                    bone_matrices[foot_r_bone].transform_point3(foot_r_offset),
                ];
                if ladder {
                    let low = usize::from(o[0].x <= o[1].x);
                    total += (old[low].z - o[low].z).abs();
                } else {
                    let low = usize::from(o[0].z >= o[1].z);
                    total += (old[low].x - o[low].x).abs();
                }
                old = o;
            }
            let anim = &mut self.animations.animations[i];
            if ok && anim.frame_lerp > 0 {
                anim.move_speed = ((total / anim.num_frames as f32) * 1000.0
                    / anim.frame_lerp as f32)
                    .round() as i32;
            }
        }
    }

    /// First loaded skeleton (bone hierarchy shared by every `.mdx` of a human `.anim`).
    #[must_use]
    pub fn reference_skeleton(&self) -> Option<&MdxSkeleton> {
        self.skeletons.iter().flatten().next().map(Arc::as_ref)
    }

    /// Bounding sphere `(local_origin, radius)` of the current legs `.mdx` frame (`R_MDM` LOD
    /// input: `refent->origin + frame->localOrigin`, `frame->radius`), in model space.
    #[must_use]
    pub fn frame_bounds(&self, legs: &LerpFrame) -> Option<(Vec3, f32)> {
        let skel = self
            .skeletons
            .get(legs.frame_model)
            .and_then(Option::as_deref)
            .or_else(|| self.reference_skeleton())?;
        let frame = skel.frames.get(usize::try_from(legs.frame).ok()?)?;
        Some((frame.local_origin, frame.radius))
    }

    /// Evaluate the body pose for the current legs/torso lerp frames directly into a
    /// caller-provided matrix buffer (`frameModel` / `torsoFrameModel` may differ).
    /// `torso_offset` is `(pitch, yaw, roll)` relative to legs.
    pub fn evaluate_pose_into(
        &self,
        legs: &LerpFrame,
        torso: &LerpFrame,
        torso_offset: Vec3,
        out_matrices: &mut Vec<Mat4>,
    ) -> Result<(), ModelError> {
        let reference = self.reference_skeleton().ok_or(ModelError::InvalidCount {
            context: "character.skeletons",
            count: 0,
        })?;
        let frame = |model: usize, frame: i32| {
            let skel = self
                .skeletons
                .get(model)
                .and_then(Option::as_deref)
                .unwrap_or(reference);
            let num_frames = skel.frames.len();
            usize::try_from(frame)
                .ok()
                .and_then(|f| skel.frame_slice(f))
                .ok_or(ModelError::InvalidFrameIndex {
                    frame: frame.max(0) as usize,
                    num_frames,
                })
        };
        reference.evaluate_pose_frames_into(
            frame(legs.old_frame_model, legs.old_frame)?,
            frame(legs.frame_model, legs.frame)?,
            legs.backlerp,
            frame(torso.old_frame_model, torso.old_frame)?,
            frame(torso.frame_model, torso.frame)?,
            torso.backlerp,
            torso_offset,
            out_matrices,
        )
    }

    /// Evaluate the body pose for the current legs/torso lerp frames (`frameModel` /
    /// `torsoFrameModel` may differ). `torso_offset` is `(pitch, yaw, roll)` relative to legs.
    pub fn evaluate_pose(
        &self,
        legs: &LerpFrame,
        torso: &LerpFrame,
        torso_offset: Vec3,
    ) -> Result<SkeletonPose, ModelError> {
        let mut bone_matrices = Vec::new();
        self.evaluate_pose_into(legs, torso, torso_offset, &mut bone_matrices)?;
        Ok(SkeletonPose { bone_matrices })
    }

    /// Find a body mesh tag index by name (case-insensitive).
    #[inline]
    #[must_use]
    pub fn find_tag_index(&self, name: &str) -> Option<usize> {
        self.mesh.find_tag_index(name)
    }

    /// Evaluate a named body mesh tag into an allocation-free [`TagPose`].
    #[inline]
    #[must_use]
    pub fn evaluate_tag_pose(&self, name: &str, pose: &SkeletonPose) -> Option<TagPose> {
        self.mesh.evaluate_tag_pose(name, pose)
    }

    /// Evaluate a body mesh tag by index into an allocation-free [`TagPose`].
    #[inline]
    #[must_use]
    pub fn evaluate_tag_pose_by_index(&self, idx: usize, pose: &SkeletonPose) -> Option<TagPose> {
        self.mesh.evaluate_tag_pose_by_index(idx, pose)
    }
}

#[cfg(test)]
mod tests;
