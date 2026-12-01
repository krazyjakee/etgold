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
use crate::animscript::{
    ANIM_TOGGLEBIT, ANIMFL_FIRINGANIM, ANIMFL_LADDERANIM, ANIMFL_REVERSED, AnimScript,
    CharacterAnimations, movetype,
};
use crate::error::ModelError;
use crate::md3::Md3Model;
use crate::mdm::MdmModel;
use crate::mdx::MdxSkeleton;
use crate::skin::SkinMapping;
use crate::types::{SkeletonPose, TagPose};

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

/// Parsed `.mdx` skeletons shared between every [`LoadedCharacter`] loaded through it, keyed by
/// lower-cased VFS path (`None` = failed to load, not retried), so the stock classes reuse one
/// copy of each `human_base` skeleton instead of re-reading and re-parsing it per `.char`.
#[derive(Debug, Clone, Default)]
pub struct SkeletonCache {
    skeletons: HashMap<String, Option<Arc<MdxSkeleton>>>,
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
            .entry(path.to_ascii_lowercase())
            .or_insert_with(|| {
                MdxSkeleton::load_from_vfs(vfs, path)
                    .map(Arc::new)
                    .map_err(|e| warnings.push(format!("{path}: {e}")))
                    .ok()
            })
            .clone()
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

    /// Forget every cached skeleton (e.g. after a VFS / mod change).
    pub fn clear(&mut self) {
        self.skeletons.clear();
    }

    /// Adopts every path of `other` this cache does not hold yet (merging a copy that loaded
    /// characters on another thread, so the shared `Arc`s stay unique per path).
    pub fn absorb(&mut self, other: Self) {
        for (path, skeleton) in other.skeletons {
            self.skeletons.entry(path).or_insert(skeleton);
        }
    }
}

impl LoadedCharacter {
    /// Load a character the way `CG_RegisterCharacter` + `CG_ParseAnimationFiles` do.
    /// Only the `.char`, `.mdm` and `.anim` are mandatory; everything else degrades gracefully.
    pub fn load_from_vfs(vfs: &Vfs, char_path: &str) -> Result<Self, ModelError> {
        Self::load_from_vfs_with_skeletons(vfs, char_path, &mut SkeletonCache::default())
    }

    /// [`Self::load_from_vfs`] resolving `.mdx` skeletons through a shared [`SkeletonCache`], so
    /// characters sharing an animation group share one parsed skeleton per `.mdx` (`Arc`).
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
        let mesh = MdmModel::load_from_vfs(vfs, &mesh_path)?;
        let skin_name = def.skin.clone().unwrap_or_default();
        let skin_path = format!("{}_{skin_name}.skin", strip_extension(&mesh_path));
        let skin = SkinMapping::load_from_vfs(vfs, &skin_path)
            .map_err(|e| warnings.push(format!("{skin_path}: {e}")))
            .ok();

        let mut accessories = Vec::new();
        if let Some(skin) = &skin {
            for (kind, key) in AccessoryKind::ALL {
                let Some(model_path) = skin.get(key) else {
                    continue;
                };
                match Md3Model::load_from_vfs(vfs, model_path) {
                    Ok(model) => {
                        let acc_skin = format!("{}_{skin_name}.skin", strip_extension(model_path));
                        accessories.push(CharacterAccessory {
                            kind,
                            model_path: model_path.to_owned(),
                            model,
                            skin: SkinMapping::load_from_vfs(vfs, &acc_skin).ok(),
                        });
                    }
                    Err(e) => warnings.push(format!("{model_path}: {e}")),
                }
            }
        }

        let head = def.hud_head.as_deref().and_then(|path| {
            Md3Model::load_from_vfs(vfs, path)
                .map_err(|e| warnings.push(format!("{path}: {e}")))
                .ok()
                .map(|model| {
                    let skin = def
                        .hud_head_skin
                        .as_deref()
                        .and_then(|s| SkinMapping::load_from_vfs(vfs, s).ok());
                    (model, skin)
                })
        });

        // `CG_RegisterCharacter`: `<undressedCorpseModel>_<undressedCorpseSkin>.skin`.
        let undressed_corpse = def.undressed_corpse_model.as_deref().and_then(|path| {
            MdmModel::load_from_vfs(vfs, path)
                .map_err(|e| warnings.push(format!("{path}: {e}")))
                .ok()
                .map(|model| {
                    let skin_path = format!(
                        "{}_{}.skin",
                        strip_extension(path),
                        def.undressed_corpse_skin.as_deref().unwrap_or_default()
                    );
                    (model, SkinMapping::load_from_vfs(vfs, &skin_path).ok())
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
        let group = AnimGroup::load_from_vfs(vfs, &group_path)?;
        let mut animations = CharacterAnimations::from_group(&group);
        let skeletons: Vec<Option<Arc<MdxSkeleton>>> = animations
            .mdx_paths
            .iter()
            .map(|path| skeleton_cache.get_or_load(vfs, path, &mut warnings))
            .collect();

        let script = match def.animation_script.as_deref() {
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

        // `CG_ParseGibModels(<mesh>)`: optional; models are resolved when a gib is launched.
        let gib_models = vfs
            .read_bytes(&gibs_path(&mesh_path))
            .map(|bytes| parse_gib_models(&String::from_utf8_lossy(&bytes)))
            .unwrap_or_default();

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
        character.calc_move_speeds();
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
            let ladder = anim.flags & ANIMFL_LADDERANIM != 0;
            let mut old = [Vec3::ZERO; 2];
            let mut total = 0.0f32;
            let mut ok = true;
            for j in 0..anim.num_frames {
                let f = (anim.first_frame + j).max(0) as usize;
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

/// Which body part a [`LerpFrame`] drives.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LerpPart {
    /// `cent->pe.legs`.
    Legs,
    /// `cent->pe.torso`.
    Torso,
}

/// `lerpFrame_t` (the fields used by `CG_RunLerpFrameRate`).
#[derive(Debug, Clone, PartialEq)]
pub struct LerpFrame {
    /// Networked animation number (with toggle bit); `-1` = none yet.
    pub animation_number: i32,
    /// Animation number at the previous frame advance.
    pub old_animation_number: i32,
    /// Current animation index.
    pub animation: Option<usize>,
    /// Start time of the current animation (ms).
    pub animation_time: i32,
    /// Target frame.
    pub frame: i32,
    /// Time the target frame is reached (ms).
    pub frame_time: i32,
    /// `.mdx` index of `frame`.
    pub frame_model: usize,
    /// Previous frame.
    pub old_frame: i32,
    /// Time of the previous frame (ms).
    pub old_frame_time: i32,
    /// `.mdx` index of `old_frame`.
    pub old_frame_model: usize,
    /// `1.0` = fully `old_frame`, `0.0` = fully `frame`.
    pub backlerp: f32,
    /// Playback speed multiplier.
    pub anim_speed_scale: f32,
}

impl Default for LerpFrame {
    fn default() -> Self {
        Self {
            animation_number: -1,
            old_animation_number: -1,
            animation: None,
            animation_time: 0,
            frame: 0,
            frame_time: 0,
            frame_model: 0,
            old_frame: 0,
            old_frame_time: 0,
            old_frame_model: 0,
            backlerp: 0.0,
            anim_speed_scale: 1.0,
        }
    }
}

const ANIM_SCALEMAX_LOW: f32 = 1.1;
const ANIM_SCALEMAX_HIGH: f32 = 1.6;
const ANIM_SPEEDMAX_LOW: i32 = 100;
const ANIM_SPEEDMAX_HIGH: i32 = 20;

fn is_crouching_anim(anims: &CharacterAnimations, num: i32) -> bool {
    const CR: u32 = (1 << movetype::IDLECR) | (1 << movetype::WALKCR) | (1 << movetype::WALKCRBK);
    anims.get(num).is_some_and(|a| a.movetype & CR != 0)
}

impl LerpFrame {
    /// `CG_SetLerpFrameAnimationRate`.
    fn set_animation_rate(
        &mut self,
        anims: &CharacterAnimations,
        new_animation: i32,
        part: LerpPart,
        time: i32,
    ) {
        let old_anim = self.animation.and_then(|i| anims.animations.get(i));
        let old_num = self.animation_number;
        let first = old_anim.is_none();
        let Some(anim) = anims.get(new_animation) else {
            return;
        };
        self.animation_number = new_animation;
        self.animation = Some((new_animation & !ANIM_TOGGLEBIT) as usize);
        self.animation_time = self.frame_time + anim.initial_lerp;

        if anim.flags & ANIMFL_FIRINGANIM == 0 || part != LerpPart::Torso {
            let turn = (1 << movetype::TURNLEFT) | (1 << movetype::TURNRIGHT);
            let transition_min = if part == LerpPart::Legs
                && is_crouching_anim(anims, new_animation) != is_crouching_anim(anims, old_num)
            {
                if anim.move_speed != 0 || anim.movetype & turn != 0 {
                    self.frame_time + 200
                } else {
                    self.frame_time + 350
                }
            } else if anim.move_speed != 0 {
                self.frame_time + 120
            } else {
                self.frame_time + 170
            };
            match old_anim {
                Some(old) if old.anim_blend != 0 => {
                    self.animation_time = self.frame_time + old.anim_blend;
                }
                _ => {
                    if anim.move_speed != 0 && self.anim_speed_scale < 1.0 {
                        self.animation_time += anim.initial_lerp;
                    }
                    self.animation_time = self.animation_time.max(transition_min);
                }
            }
        }
        if first {
            self.frame_time = time - 1;
            self.animation_time = time - 1;
            self.frame = anim.first_frame;
            self.frame_model = anim.mdx_index;
        }
    }

    /// Restart on `animation` at `time` (`CG_ClearLerpFrameRate`).
    pub fn clear(
        &mut self,
        anims: &CharacterAnimations,
        animation: i32,
        part: LerpPart,
        time: i32,
    ) {
        self.frame_time = time;
        self.old_frame_time = time;
        self.set_animation_rate(anims, animation, part, time);
        if let Some(anim) = self.animation.and_then(|i| anims.animations.get(i)) {
            self.frame = anim.first_frame;
            self.old_frame = anim.first_frame;
            self.frame_model = anim.mdx_index;
            self.old_frame_model = anim.mdx_index;
        }
    }

    /// Jump to the final frame of the current animation and hold it from `time` (a
    /// non-looping clip then stays there until the networked animation changes). Used to put a
    /// body straight into the end pose of its death animation (lying down) when a ragdoll hands
    /// back to the animation.
    pub fn hold_last_frame(&mut self, anims: &CharacterAnimations, time: i32) {
        let Some(anim) = self.animation.and_then(|i| anims.animations.get(i)) else {
            return;
        };
        if anim.num_frames <= 0 {
            return;
        }
        let last = if anim.flags & ANIMFL_REVERSED != 0 {
            anim.first_frame
        } else {
            anim.first_frame + anim.num_frames - 1
        };
        self.frame = last;
        self.old_frame = last;
        self.frame_model = anim.mdx_index;
        self.old_frame_model = anim.mdx_index;
        self.frame_time = time;
        self.old_frame_time = time;
        self.old_animation_number = self.animation_number;
        self.backlerp = 0.0;
    }

    /// `CG_RunLerpFrameRate`: advance to `time` (ms) for `new_animation` (networked index).
    ///
    /// `move_speed` is the entity's measured ground speed (units/s) used to scale locomotion
    /// animations; `other` is the opposite body part for legs/torso synchronisation.
    pub fn run(
        &mut self,
        anims: &CharacterAnimations,
        new_animation: i32,
        time: i32,
        part: LerpPart,
        move_speed: Option<f32>,
        other: Option<&LerpFrame>,
    ) {
        self.run_sub_ms(anims, new_animation, time, 0.0, part, move_speed, other);
    }

    /// [`Self::run`] evaluated at `time + sub_ms` (`sub_ms` in `[0.0, 1.0)`), keeping `backlerp`
    /// continuous at high frame rates (> 100 FPS) instead of stepping on integer milliseconds.
    #[allow(clippy::too_many_arguments)]
    pub fn run_sub_ms(
        &mut self,
        anims: &CharacterAnimations,
        new_animation: i32,
        time: i32,
        sub_ms: f32,
        part: LerpPart,
        move_speed: Option<f32>,
        other: Option<&LerpFrame>,
    ) {
        let sub = if sub_ms.is_finite() {
            sub_ms.clamp(0.0, 0.9999)
        } else {
            0.0
        };
        self.run_inner(anims, new_animation, time, sub, part, move_speed, other, 0);
    }

    #[allow(clippy::too_many_arguments)]
    fn run_inner(
        &mut self,
        anims: &CharacterAnimations,
        new_animation: i32,
        time: i32,
        sub_ms: f32,
        part: LerpPart,
        move_speed: Option<f32>,
        other: Option<&LerpFrame>,
        recursion: u32,
    ) {
        let is_ladder = self
            .animation
            .and_then(|i| anims.animations.get(i))
            .is_some_and(|a| a.flags & ANIMFL_LADDERANIM != 0);
        let old_anim = self.animation.and_then(|i| anims.animations.get(i));
        if new_animation != self.animation_number || self.animation.is_none() {
            self.set_animation_rate(anims, new_animation, part, time);
        }
        let Some(anim) = self.animation.and_then(|i| anims.animations.get(i)) else {
            return;
        };

        self.anim_speed_scale = match move_speed {
            Some(speed) if anim.move_speed != 0 => speed / anim.move_speed as f32,
            _ => 1.0,
        };

        if time >= self.frame_time {
            self.old_frame = self.frame;
            self.old_frame_time = self.frame_time;
            self.old_frame_model = self.frame_model;

            if self.anim_speed_scale < 0.25 {
                self.anim_speed_scale = if self.anim_speed_scale < 0.01 && is_ladder {
                    0.0
                } else {
                    0.25
                };
            } else if self.anim_speed_scale > ANIM_SCALEMAX_LOW {
                if anim.flags & ANIMFL_LADDERANIM == 0 {
                    if anim.move_speed > ANIM_SPEEDMAX_LOW {
                        self.anim_speed_scale = ANIM_SCALEMAX_LOW;
                    } else if anim.move_speed < ANIM_SPEEDMAX_HIGH {
                        self.anim_speed_scale = self.anim_speed_scale.min(ANIM_SCALEMAX_HIGH);
                    } else {
                        self.anim_speed_scale = ANIM_SCALEMAX_HIGH
                            - (ANIM_SCALEMAX_HIGH - ANIM_SCALEMAX_LOW)
                                * (anim.move_speed - ANIM_SPEEDMAX_HIGH) as f32
                                / (ANIM_SPEEDMAX_LOW - ANIM_SPEEDMAX_HIGH) as f32;
                    }
                } else if self.anim_speed_scale > 4.0 {
                    self.anim_speed_scale = 4.0;
                }
            }

            let other_anim = other
                .and_then(|o| o.animation)
                .and_then(|i| anims.animations.get(i));
            let same_anim = other.is_some_and(|o| {
                (self.animation_number & !ANIM_TOGGLEBIT) == (o.animation_number & !ANIM_TOGGLEBIT)
            });
            let frame_lerp = anim.frame_lerp.max(1);
            let mut f;
            if self.anim_speed_scale == 0.0 {
                f = self.frame - anim.first_frame;
                self.frame_time += frame_lerp;
            } else if self.old_animation_number != self.animation_number
                && (anim.move_speed == 0
                    || self.old_frame < anim.first_frame
                    || self.old_frame >= anim.first_frame + anim.num_frames)
            {
                self.frame_time = self.animation_time;
                f = match old_anim {
                    Some(old) if anim.move_speed != 0 => {
                        let mut f = (self.frame - old.first_frame) + 1;
                        while f < 0 && anim.num_frames > 0 {
                            f += anim.num_frames;
                        }
                        f
                    }
                    _ => 0,
                };
            } else if let (LerpPart::Legs, Some(oa), Some(o)) = (part, other_anim, other)
                && anim.flags & ANIMFL_FIRINGANIM == 0
                && same_anim
                && anim.move_speed == 0
                && o.frame_time >= time
            {
                f = o.frame - oa.first_frame;
                if f >= anim.num_frames || f < 0 {
                    f = 0;
                }
                self.frame_time = o.frame_time;
            } else if let (LerpPart::Torso, Some(oa), Some(o)) = (part, other_anim, other)
                && anim.flags & ANIMFL_FIRINGANIM == 0
                && same_anim
                && oa.move_speed != 0
                && o.frame_time >= time
            {
                f = o.frame - oa.first_frame;
                if f >= anim.num_frames || f < 0 {
                    f = 0;
                }
                self.frame_time = o.frame_time;
            } else {
                let next_time = self.old_frame_time
                    + (frame_lerp as f32 * (1.0 / self.anim_speed_scale)) as i32;
                let skip = if time > next_time && anim.move_speed == 0 {
                    (time - next_time) / frame_lerp
                } else {
                    0
                };
                self.frame_time = next_time.max(time);
                f = if anim.flags & ANIMFL_REVERSED != 0 {
                    (anim.num_frames - 1) - ((self.frame - anim.first_frame) - (1 + skip))
                } else {
                    (self.frame - anim.first_frame) + 1 + skip
                };
                f = f.max(0);
            }

            if f >= anim.num_frames {
                let loop_frames = anim.calc_loop_frames();
                f -= anim.num_frames;
                if loop_frames > 0 {
                    f %= loop_frames;
                    f += anim.num_frames - loop_frames;
                } else {
                    f = anim.num_frames - 1;
                    self.frame_time = time;
                }
            }
            self.frame = if anim.flags & ANIMFL_REVERSED != 0 {
                anim.first_frame + anim.num_frames - 1 - f
            } else {
                anim.first_frame + f
            };
            self.frame_model = anim.mdx_index;

            if time > self.frame_time {
                if recursion > 4 {
                    self.frame_time = time;
                } else {
                    self.run_inner(
                        anims,
                        new_animation,
                        time,
                        sub_ms,
                        part,
                        move_speed,
                        other,
                        recursion + 1,
                    );
                }
            }
            self.old_animation_number = self.animation_number;
        }

        if self.frame_time > time + 5000 {
            self.frame_time = time;
        }
        if self.old_frame_time > time {
            self.old_frame_time = time;
        }
        self.backlerp = if self.frame_time <= self.old_frame_time {
            0.0
        } else {
            let elapsed = (i64::from(time) - i64::from(self.old_frame_time)) as f32 + sub_ms;
            let span = (i64::from(self.frame_time) - i64::from(self.old_frame_time)) as f32;
            (1.0 - elapsed / span).clamp(0.0, 1.0)
        };
    }
}

/// `AngleSubtract`.
#[must_use]
pub fn angle_subtract(a1: f32, a2: f32) -> f32 {
    let mut a = a1 - a2;
    while a > 180.0 {
        a -= 360.0;
    }
    while a < -180.0 {
        a += 360.0;
    }
    a
}

/// `AngleMod`.
#[must_use]
pub fn angle_mod(a: f32) -> f32 {
    (360.0 / 65536.0) * (((a * (65536.0 / 360.0)) as i32) & 65535) as f32
}

/// Swing state (`qfalse`, `SWING_RIGHT` (= `qtrue`), `SWING_LEFT`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Swing {
    /// Not swinging.
    #[default]
    None,
    /// Swinging right (also `qtrue`).
    Right,
    /// Swinging left.
    Left,
}

/// `CG_SwingAngles` with `frametime_ms` = `cg.frametime`.
pub fn swing_angles(
    destination: f32,
    swing_tolerance: f32,
    clamp_tolerance: f32,
    speed: f32,
    frametime_ms: f32,
    angle: &mut f32,
    swinging: &mut Swing,
) {
    if *swinging == Swing::None {
        let swing = angle_subtract(*angle, destination);
        if swing > swing_tolerance || swing < -swing_tolerance {
            *swinging = Swing::Right;
        }
    }
    if *swinging == Swing::None {
        return;
    }
    let swing = angle_subtract(destination, *angle);
    let scale = (swing.abs() * 0.05).max(0.5);
    if swing >= 0.0 {
        let mut mv = frametime_ms * scale * speed;
        if mv >= swing {
            mv = swing;
            *swinging = Swing::None;
        } else {
            *swinging = Swing::Left;
        }
        *angle = angle_mod(*angle + mv);
    } else {
        let mut mv = frametime_ms * scale * -speed;
        if mv <= swing {
            mv = swing;
            *swinging = Swing::None;
        } else {
            *swinging = Swing::Right;
        }
        *angle = angle_mod(*angle + mv);
    }
    let swing = angle_subtract(destination, *angle);
    if swing > clamp_tolerance {
        *angle = angle_mod(destination - (clamp_tolerance - 1.0));
    } else if swing < -clamp_tolerance {
        *angle = angle_mod(destination + (clamp_tolerance - 1.0));
    }
}

/// Inputs for [`PlayerAngles::update`] (from `entityState_t` / `centity_t`).
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct PlayerAngleInput {
    /// Interpolated view angles (`lerpAngles`).
    pub view_angles: Vec3,
    /// `entityState_t::angles2[YAW]` (movement direction offset).
    pub move_yaw: f32,
    /// Legs are in an idle movetype (`ANIM_MT_IDLE` / `IDLECR`).
    pub idle: bool,
    /// Legs animation name contains `strafe`.
    pub strafing: bool,
    /// `EF_FIRING`.
    pub firing: bool,
    /// `EF_DEAD` / `EF_MOUNTEDTANK`.
    pub locked: bool,
    /// `EF_PRONE`.
    pub prone: bool,
    /// `cg_swingSpeed` (default `0.1`, clamped to `0.1..=0.3`).
    pub swing_speed: f32,
    /// Frame time in ms.
    pub frametime_ms: f32,
}

/// Persistent `CG_PlayerAngles` yaw/pitch swing state.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct PlayerAngles {
    /// Legs yaw (degrees).
    pub legs_yaw: f32,
    /// Legs swing state (drives turn animations).
    pub legs_yawing: Swing,
    /// Torso yaw (degrees).
    pub torso_yaw: f32,
    /// Torso yaw swing state.
    pub torso_yawing: Swing,
    /// Torso pitch (degrees).
    pub torso_pitch: f32,
    /// Torso pitch swing state.
    pub torso_pitching: Swing,
}

impl PlayerAngles {
    /// `CG_PlayerAngles` yaw/pitch part; returns `(legs_angles, torso_angles, head_angles)` in
    /// absolute degrees.
    pub fn update(&mut self, input: &PlayerAngleInput) -> (Vec3, Vec3, Vec3) {
        let mut head = input.view_angles;
        head.y = angle_mod(head.y);
        let mut legs = Vec3::ZERO;
        let mut torso = Vec3::ZERO;
        if !input.idle {
            self.torso_yawing = Swing::Right;
            self.torso_pitching = Swing::Right;
            self.legs_yawing = Swing::Right;
        } else if input.firing {
            self.torso_yawing = Swing::Right;
            self.torso_pitching = Swing::Right;
        }
        if input.locked {
            legs.y = head.y;
            torso.y = head.y;
            self.legs_yaw = head.y;
            self.torso_yaw = head.y;
        } else {
            let speed = input.swing_speed.clamp(0.1, 0.3);
            let legs_dest = head.y + input.move_yaw;
            let (torso_dest, clamp) = if input.firing {
                (head.y, 60.0)
            } else {
                (head.y + 0.35 * input.move_yaw, 90.0)
            };
            let ft = input.frametime_ms;
            swing_angles(
                torso_dest,
                25.0,
                clamp,
                speed,
                ft,
                &mut self.torso_yaw,
                &mut self.torso_yawing,
            );
            if input.idle {
                // Preserve `self.legs_yawing` across frames so once the view yaw exceeds the 20°
                // tolerance, `swing_angles` completes the turn smoothly to `legs_dest` instead of
                // strobing between idle and TURNLEFT/TURNRIGHT at the 20° boundary.
                swing_angles(
                    legs_dest,
                    20.0,
                    150.0,
                    0.5 * speed,
                    ft,
                    &mut self.legs_yaw,
                    &mut self.legs_yawing,
                );
            } else if input.strafing {
                self.legs_yawing = Swing::None;
                swing_angles(
                    head.y,
                    0.0,
                    150.0,
                    speed,
                    ft,
                    &mut self.legs_yaw,
                    &mut self.legs_yawing,
                );
            } else if self.legs_yawing != Swing::None {
                swing_angles(
                    legs_dest,
                    0.0,
                    150.0,
                    speed,
                    ft,
                    &mut self.legs_yaw,
                    &mut self.legs_yawing,
                );
            } else {
                swing_angles(
                    legs_dest,
                    40.0,
                    150.0,
                    speed,
                    ft,
                    &mut self.legs_yaw,
                    &mut self.legs_yawing,
                );
            }
            torso.y = self.torso_yaw;
            legs.y = self.legs_yaw;
        }
        let pitch_dest = if head.x > 180.0 {
            (-360.0 + head.x) * 0.75
        } else {
            head.x * 0.75
        };
        if input.prone {
            torso.x = legs.x - 3.0;
        } else {
            swing_angles(
                pitch_dest,
                15.0,
                30.0,
                0.1,
                input.frametime_ms,
                &mut self.torso_pitch,
                &mut self.torso_pitching,
            );
            torso.x = self.torso_pitch;
        }
        (legs, torso, head)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::anim::AnimGroup;

    #[test]
    fn gib_models_parse_like_cg_parse_gib_models() {
        // ET:Legacy `models/players/temperate/axis/soldier/body.gibs` (tab separated).
        let text = "models/gibs/foot.md3\tmodels/gibs/foot.md3\tmodels/gibs/leg.md3\n\
                    \"models/gibs/skull.md3\"\r\n";
        assert_eq!(
            parse_gib_models(text),
            [
                "models/gibs/foot.md3",
                "models/gibs/foot.md3",
                "models/gibs/leg.md3",
                "models/gibs/skull.md3"
            ]
        );
        assert!(parse_gib_models("").is_empty());
        let many = "a.md3 ".repeat(40);
        assert_eq!(parse_gib_models(&many).len(), MAX_GIB_MODELS);
        assert_eq!(
            gibs_path("models/players/temperate/axis/soldier/body.mdm"),
            "models/players/temperate/axis/soldier/body.gibs"
        );
    }

    fn anims() -> CharacterAnimations {
        let group = AnimGroup::parse(
            r#"animgroup
{
    animfile "a.mdx"
    {
        idle    0   10  10  20  0   0   0   0
        once    20  5   0   10  0   0   0   0
        walk    40  8   8   20  100 0   0   5
    }
    animfile "b.mdx"
    {
        rev     0   4   4   20  0   0   1   0
    }
}"#,
            None,
        )
        .unwrap();
        CharacterAnimations::from_group(&group)
    }

    #[test]
    fn character_files_follow_class_order() {
        assert_eq!(
            character_file(true, 4).as_deref(),
            Some("characters/temperate/axis/cvops.char")
        );
        assert_eq!(
            character_file(false, 0).as_deref(),
            Some("characters/temperate/allied/soldier.char")
        );
        assert!(character_file(false, 5).is_none());
        assert_eq!(strip_extension("models/a.b/body.mdm"), "models/a.b/body");
        assert_eq!(strip_extension("models/a.b/body"), "models/a.b/body");
    }

    #[test]
    fn char_file_parses_and_derives_skin_paths() {
        let text = "characterDef\n{\n\tskin\t\t\t\t\t\"soldier\"\n\n\tmesh\t\t\t\t\t\"models/players/temperate/allied/soldier/body.mdm\"\n\tanimationgroup\t\t\t\"animations/human_base.anim\"\n\tanimationscript\t\t\t\"animations/scripts/human_base.script\"\n\tundressedCorpseModel\t\"models/players/temperate/common/naked.mdm\" // corpse\n\thudhead\t\t\t\t\t\"models/players/hud/head.md3\"\n\thudheadskin\t\t\t\t\"models/players/hud/allied_soldier.skin\"\n}\n";
        let def = CharacterDef::parse(text).unwrap();
        assert_eq!(def.skin.as_deref(), Some("soldier"));
        assert_eq!(
            def.animation_script.as_deref(),
            Some("animations/scripts/human_base.script")
        );
        assert_eq!(
            def.undressed_corpse_model.as_deref(),
            Some("models/players/temperate/common/naked.mdm")
        );
        let mesh = def.mesh.as_deref().unwrap();
        assert_eq!(
            format!(
                "{}_{}.skin",
                strip_extension(mesh),
                def.skin.as_deref().unwrap()
            ),
            "models/players/temperate/allied/soldier/body_soldier.skin"
        );
        assert_eq!(AccessoryKind::Back.tag(), "tag_back");
        assert!(AccessoryKind::Hat.on_head() && !AccessoryKind::Belt.on_head());
    }

    #[test]
    fn lerp_frame_advances_and_interpolates() {
        let a = anims();
        let mut lf = LerpFrame::default();
        // first animation starts immediately on its first frame
        lf.run(&a, 0, 1000, LerpPart::Legs, None, None);
        assert_eq!(lf.animation, Some(0));
        assert_eq!(lf.frame, 0);
        assert_eq!(lf.frame_model, 0);
        lf.run(&a, 0, 1001, LerpPart::Legs, None, None);
        assert_eq!(lf.frame, 1);
        assert_eq!(lf.old_frame, 0);
        // 20 fps -> 50 ms per frame; half-way between frames gives backlerp 0.5
        let t0 = lf.old_frame_time;
        let t1 = lf.frame_time;
        assert_eq!(t1 - t0, 50);
        lf.run(&a, 0, t0 + 25, LerpPart::Legs, None, None);
        assert!((lf.backlerp - 0.5).abs() < 1e-5, "backlerp {}", lf.backlerp);
        // run far ahead: looping animation stays within [0, 10)
        for t in (t1..t1 + 3000).step_by(16) {
            lf.run(&a, 0, t, LerpPart::Legs, None, None);
            assert!((0..10).contains(&lf.frame), "frame {}", lf.frame);
            assert!((0.0..=1.0).contains(&lf.backlerp));
        }
    }

    #[test]
    fn non_looping_animation_clamps_to_last_frame_and_switches_mdx() {
        let a = anims();
        let mut lf = LerpFrame::default();
        lf.clear(&a, 1, LerpPart::Torso, 0);
        for t in (0..5000).step_by(20) {
            lf.run(&a, 1, t, LerpPart::Torso, None, None);
        }
        assert_eq!(lf.frame, 24);
        // switching (with toggle bit) to the reversed clip in b.mdx
        for t in (5000..6000).step_by(20) {
            lf.run(&a, 3 | ANIM_TOGGLEBIT, t, LerpPart::Torso, None, None);
        }
        assert_eq!(lf.frame_model, 1);
        assert!((0..4).contains(&lf.frame));
        assert_eq!(lf.animation, Some(3));
    }

    #[test]
    fn locomotion_speed_scales_playback() {
        let a = anims();
        let mut slow = LerpFrame::default();
        let mut fast = LerpFrame::default();
        let mut slow_frames = 0;
        let mut fast_frames = 0;
        let (mut ls, mut lf) = (-1, -1);
        for t in (0..2000).step_by(10) {
            slow.run(&a, 2, t, LerpPart::Legs, Some(30.0), None);
            fast.run(&a, 2, t, LerpPart::Legs, Some(100.0), None);
            if slow.frame != ls {
                slow_frames += 1;
                ls = slow.frame;
            }
            if fast.frame != lf {
                fast_frames += 1;
                lf = fast.frame;
            }
        }
        assert!(fast_frames > slow_frames, "{fast_frames} vs {slow_frames}");
    }

    #[test]
    fn swing_angles_converge_and_clamp() {
        let mut angle = 0.0;
        let mut swinging = Swing::None;
        // within tolerance: no swing
        swing_angles(10.0, 20.0, 90.0, 0.3, 16.0, &mut angle, &mut swinging);
        assert_eq!(swinging, Swing::None);
        assert_eq!(angle, 0.0);
        // beyond tolerance: swings left (positive) and eventually reaches the destination
        for _ in 0..200 {
            swing_angles(60.0, 20.0, 90.0, 0.3, 16.0, &mut angle, &mut swinging);
        }
        assert!((angle_subtract(angle, 60.0)).abs() < 0.01);
        assert_eq!(swinging, Swing::None);
        // clamp tolerance: never more than clamp-1 away
        let mut angle = 0.0;
        let mut swinging = Swing::None;
        swing_angles(170.0, 0.0, 30.0, 0.1, 1.0, &mut angle, &mut swinging);
        assert!(angle_subtract(170.0, angle).abs() <= 29.01);
        assert!((angle_mod(-90.0) - 270.0).abs() < 0.01);
    }

    #[test]
    fn player_angles_follow_view_when_moving() {
        let mut pa = PlayerAngles::default();
        let input = PlayerAngleInput {
            view_angles: Vec3::new(0.0, 90.0, 0.0),
            swing_speed: 0.3,
            frametime_ms: 16.0,
            ..Default::default()
        };
        let mut out = (Vec3::ZERO, Vec3::ZERO, Vec3::ZERO);
        for _ in 0..300 {
            out = pa.update(&input);
        }
        assert!(angle_subtract(out.0.y, 90.0).abs() < 0.5);
        assert!(angle_subtract(out.1.y, 90.0).abs() < 0.5);
        let dead = PlayerAngleInput {
            view_angles: Vec3::new(0.0, 200.0, 0.0),
            locked: true,
            ..input
        };
        let (legs, torso, _) = pa.update(&dead);
        assert!((legs.y - torso.y).abs() < 1e-3);
    }

    #[test]
    fn lerp_frame_sub_ms_interpolates_continuously_and_syncs_idle_legs_to_torso() {
        let a = anims();
        let mut torso = LerpFrame::default();
        let mut legs = LerpFrame::default();
        // Start both on the same non-locomotion clip (`idle`, move_speed == 0).
        torso.run_sub_ms(&a, 0, 1000, 0.0, LerpPart::Torso, None, Some(&legs));
        legs.run_sub_ms(&a, 0, 1000, 0.0, LerpPart::Legs, None, Some(&torso));
        // Advance past the initial frame boundary in 4.167 ms (240 Hz) steps: torso and legs
        // must stay locked on identical frames and sub-ms `backlerp` with zero 1-frame stall.
        let mut prev_t = 1000.0_f64;
        for step in 1..=60 {
            let now = 1000.0 + f64::from(step) * (1000.0 / 240.0);
            let ms = now.floor() as i32;
            let sub = (now - now.floor()) as f32;
            torso.run_sub_ms(&a, 0, ms, sub, LerpPart::Torso, None, Some(&legs));
            legs.run_sub_ms(&a, 0, ms, sub, LerpPart::Legs, None, Some(&torso));
            assert_eq!(legs.frame, torso.frame, "step {step} t={now}");
            assert_eq!(legs.frame_time, torso.frame_time, "step {step} t={now}");
            assert!(
                (legs.backlerp - torso.backlerp).abs() < 1e-5,
                "step {step}: legs={} torso={}",
                legs.backlerp,
                torso.backlerp
            );
            assert!(now > prev_t);
            prev_t = now;
        }
        // Within the same integer millisecond, increasing `sub_ms` strictly decreases `backlerp`.
        let t_mid = torso.old_frame_time + 20;
        torso.run_sub_ms(&a, 0, t_mid, 0.1, LerpPart::Torso, None, None);
        let b1 = torso.backlerp;
        torso.run_sub_ms(&a, 0, t_mid, 0.9, LerpPart::Torso, None, None);
        let b2 = torso.backlerp;
        assert!(b2 < b1, "expected b2 ({b2}) < b1 ({b1})");
    }

    #[test]
    fn idle_player_angles_complete_turn_without_strobing() {
        let mut pa = PlayerAngles::default();
        // Turn view past the 20° idle threshold and hold it at 25°: legs must stay swinging
        // continuously until they reach 25° instead of halting at 20° and strobing.
        let input = PlayerAngleInput {
            view_angles: Vec3::new(0.0, 25.0, 0.0),
            idle: true,
            swing_speed: 0.2,
            frametime_ms: 10.0,
            ..Default::default()
        };
        let mut saw_swing = false;
        let mut stopped_at = None;
        for step in 0..400 {
            let (legs, _, _) = pa.update(&input);
            if pa.legs_yawing != Swing::None {
                assert!(
                    stopped_at.is_none(),
                    "legs_yawing strobed back on after stopping at step {stopped_at:?}"
                );
                saw_swing = true;
            } else if saw_swing && stopped_at.is_none() {
                stopped_at = Some((step, legs.y));
            }
        }
        let (_, final_yaw) = stopped_at.expect("idle legs should finish swinging to destination");
        assert!(
            angle_subtract(final_yaw, 25.0).abs() < 0.05,
            "idle legs stopped early at {final_yaw}° instead of completing turn to 25°"
        );
    }
}
