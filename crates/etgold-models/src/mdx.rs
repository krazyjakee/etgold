//! Loader and skeletal pose evaluator for Wolfenstein: Enemy Territory `.mdx` skeletons.

use std::sync::LazyLock;

use etgold_vfs::Vfs;
use glam::{Mat3, Mat4, Quat, Vec3};

use crate::error::ModelError;
use crate::types::{
    BinReader, MAX_QPATH, SkeletonPose, checked_offset, checked_span, non_negative_count,
};

/// `.mdx` magic identifier (`"MDXW"`).
pub const MDX_MAGIC: &[u8; 4] = b"MDXW";

/// Supported `.mdx` format version (`2`).
pub const MDX_VERSION: i32 = 2;

const MDX_HEADER_SIZE: usize = 96;
pub(crate) const MDX_BONE_INFO_SIZE: usize = 80;
pub(crate) const MDX_FRAME_HEADER_SIZE: usize = 52;
pub(crate) const MDX_COMPRESSED_BONE_SIZE: usize = 12;

/// Static bone hierarchy definition from `.mdx` / `.mds`.
#[derive(Debug, Clone, PartialEq)]
pub struct MdxBoneInfo {
    /// Bone name (e.g. `"Bip01 Pelvis"`, `"Bip01 Spine"`).
    pub name: String,
    /// Parent bone index, or `-1` for a root bone.
    pub parent: i32,
    /// Upper-body (torso) animation blend weight in `[0.0, 1.0]`.
    pub torso_weight: f32,
    /// Fixed distance along `ofs_angles` from the parent bone's origin.
    pub parent_dist: f32,
    /// Bone flags bitmask (e.g. `BONEFLAG_TAG = 1`).
    pub flags: i32,
}

/// Compressed per-bone pose in a single `.mdx` / `.mds` animation frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MdxCompressedBone {
    /// Compressed `[pitch, yaw, roll]` Euler orientation angles (`i16` scaled by `360 / 65536`).
    pub angles: [i16; 3],
    /// Compressed `[pitch, yaw]` direction vector from parent bone (`i16` scaled by `360 / 65536`).
    pub ofs_angles: [i16; 2],
}

/// Single animation frame metadata in an `.mdx` / `.mds` skeleton.
///
/// Per-bone compressed transforms are stored contiguously in [`MdxSkeleton::frame_bones`]
/// (or [`crate::mds::MdsModel::frame_bones`]), indexed by `frame * num_bones + bone_idx`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MdxFrame {
    /// Bounding box minimum corner (raw from file).
    pub mins: Vec3,
    /// Bounding box maximum corner (raw from file).
    pub maxs: Vec3,
    /// Local bounding origin.
    pub local_origin: Vec3,
    /// Bounding sphere radius.
    pub radius: f32,
    /// Root bone translation offset for this frame.
    pub parent_offset: Vec3,
}

/// Borrowed view of a single animation frame's metadata and contiguous compressed bone slice.
#[derive(Debug, Clone, Copy)]
pub struct MdxFrameSlice<'a> {
    /// Frame metadata (bounds and root `parent_offset`).
    pub frame: &'a MdxFrame,
    /// Compressed bone transforms for this frame (`len() == num_bones`).
    pub bones: &'a [MdxCompressedBone],
}

/// Parsed Wolfenstein: Enemy Territory `.mdx` skeletal animation archive.
#[derive(Debug, Clone, PartialEq)]
pub struct MdxSkeleton {
    /// Internal asset name stored in header.
    pub name: String,
    /// Index of the torso pivot parent bone (`-1` if none).
    pub torso_parent: i32,
    /// Bone hierarchy table.
    pub bones: Vec<MdxBoneInfo>,
    /// Skeletal animation frame metadata.
    pub frames: Vec<MdxFrame>,
    /// Flattened frame-major compressed bones (`frame * bones.len() + bone_idx`).
    pub frame_bones: Vec<MdxCompressedBone>,
    /// Precomputed topological bone evaluation order (parent always before child).
    bone_order: Vec<usize>,
}

impl MdxSkeleton {
    /// Parse a binary `.mdx` file with strict bounds and hierarchy validation.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, ModelError> {
        if bytes.len() < MDX_HEADER_SIZE {
            return Err(ModelError::UnexpectedEof {
                context: "mdx.header",
                required: MDX_HEADER_SIZE,
                available: bytes.len(),
            });
        }

        let mut reader = BinReader::new(bytes);
        let magic = reader.read_array::<4>("mdx.ident")?;
        if &magic != MDX_MAGIC {
            return Err(ModelError::InvalidMagic {
                format: "MDX",
                expected: "MDXW",
                found: magic,
            });
        }

        let version = reader.read_i32("mdx.version")?;
        if version != MDX_VERSION {
            return Err(ModelError::UnsupportedVersion {
                format: "MDX",
                expected: MDX_VERSION,
                found: version,
            });
        }

        let name = reader.read_cstr(MAX_QPATH, "mdx.name")?;
        let num_frames = non_negative_count(reader.read_i32("mdx.num_frames")?, "mdx.num_frames")?;
        let num_bones = non_negative_count(reader.read_i32("mdx.num_bones")?, "mdx.num_bones")?;
        let ofs_frames_raw = reader.read_i32("mdx.ofs_frames")?;
        let ofs_bones_raw = reader.read_i32("mdx.ofs_bones")?;
        let torso_parent = reader.read_i32("mdx.torso_parent")?;
        let ofs_end = checked_offset(
            0,
            reader.read_i32("mdx.ofs_end")?,
            bytes.len(),
            "mdx.ofs_end",
        )?;

        if torso_parent < -1 || (torso_parent >= 0 && (torso_parent as usize) >= num_bones) {
            return Err(ModelError::InvalidBoneIndex {
                context: "mdx.torso_parent",
                index: torso_parent,
                num_bones,
            });
        }

        let ofs_frames = checked_offset(0, ofs_frames_raw, ofs_end, "mdx.ofs_frames")?;
        let ofs_bones = checked_offset(0, ofs_bones_raw, ofs_end, "mdx.ofs_bones")?;

        let bones = parse_mdx_bones(bytes, ofs_bones, num_bones, ofs_end)?;
        let bone_order = compute_bone_order(&bones)?;
        let (frames, frame_bones) =
            parse_mdx_frames(bytes, ofs_frames, num_frames, num_bones, ofs_end)?;

        Ok(Self {
            name,
            torso_parent,
            bones,
            frames,
            frame_bones,
            bone_order,
        })
    }

    /// Load and parse an `.mdx` skeleton from the virtual filesystem.
    pub fn load_from_vfs(vfs: &Vfs, path: &str) -> Result<Self, ModelError> {
        let bytes = vfs.read_bytes(path)?;
        Self::from_bytes(&bytes)
    }

    /// Find a bone index by name (case-insensitive).
    #[must_use]
    pub fn find_bone(&self, name: &str) -> Option<usize> {
        self.bones
            .iter()
            .position(|b| b.name.eq_ignore_ascii_case(name))
    }

    /// Slice of compressed bone poses belonging to `frame`.
    #[inline]
    #[must_use]
    pub fn frame_bones(&self, frame: usize) -> Option<&[MdxCompressedBone]> {
        let num_bones = self.bones.len();
        if frame >= self.frames.len() {
            return None;
        }
        let start = frame.checked_mul(num_bones)?;
        let end = start.checked_add(num_bones)?;
        self.frame_bones.get(start..end)
    }

    /// Borrowed frame metadata + compressed bone slice for `frame`.
    #[inline]
    #[must_use]
    pub fn frame_slice(&self, frame: usize) -> Option<MdxFrameSlice<'_>> {
        let meta = self.frames.get(frame)?;
        let bones = self.frame_bones(frame)?;
        Some(MdxFrameSlice { frame: meta, bones })
    }

    /// Compute a topologically ordered subset of bone indices containing `target_bones` and all
    /// of their ancestors (parent always before child).
    #[must_use]
    pub fn ancestor_bone_order(&self, target_bones: &[usize]) -> Vec<usize> {
        let n = self.bones.len();
        let mut needed = vec![false; n];
        for &target in target_bones {
            let mut curr = target;
            while curr < n && !needed[curr] {
                needed[curr] = true;
                let parent = self.bones[curr].parent;
                if parent < 0 {
                    break;
                }
                curr = parent as usize;
            }
        }
        self.bone_order
            .iter()
            .copied()
            .filter(|&idx| needed[idx])
            .collect()
    }

    /// Evaluate only the specified topologically ordered `bone_subset` (parents before children)
    /// for a single unblended `frame` into a caller-provided buffer.
    ///
    /// Entries outside `bone_subset` are left untouched.
    pub fn evaluate_bone_subset_into(
        &self,
        frame: usize,
        bone_subset: &[usize],
        out_matrices: &mut Vec<Mat4>,
    ) -> Result<(), ModelError> {
        let num_frames = self.frames.len();
        if frame >= num_frames {
            return Err(ModelError::InvalidFrameIndex { frame, num_frames });
        }
        let num_bones = self.bones.len();
        let f_meta = &self.frames[frame];
        let f_bones = &self.frame_bones[frame * num_bones..(frame + 1) * num_bones];
        out_matrices.resize(num_bones, Mat4::IDENTITY);

        let root_translation = f_meta.parent_offset;
        for &bone_idx in bone_subset {
            let Some(info) = self.bones.get(bone_idx) else {
                continue;
            };
            let b = &f_bones[bone_idx];
            let rot = Mat3::from_quat(bone_angles_to_quat(b.angles));
            let translation = if info.parent < 0 {
                root_translation
            } else {
                let dir = bone_ofs_forward(b.ofs_angles);
                let parent_origin = out_matrices[info.parent as usize].w_axis.truncate();
                parent_origin + dir * info.parent_dist
            };
            out_matrices[bone_idx] = Mat4::from_cols(
                rot.x_axis.extend(0.0),
                rot.y_axis.extend(0.0),
                rot.z_axis.extend(0.0),
                translation.extend(1.0),
            );
        }

        Ok(())
    }

    /// Evaluate a full skeletal pose directly into a caller-provided matrix buffer (reusing
    /// capacity across frames).
    #[allow(clippy::too_many_arguments)]
    pub fn evaluate_pose_into(
        &self,
        legs_old: usize,
        legs_frame: usize,
        legs_backlerp: f32,
        torso_old: usize,
        torso_frame: usize,
        torso_backlerp: f32,
        torso_angles_offset: Vec3,
        out_matrices: &mut Vec<Mat4>,
    ) -> Result<(), ModelError> {
        evaluate_skeleton_pose_into(
            &self.bones,
            &self.frames,
            &self.frame_bones,
            &self.bone_order,
            legs_old,
            legs_frame,
            legs_backlerp,
            torso_old,
            torso_frame,
            torso_backlerp,
            torso_angles_offset,
            out_matrices,
        )
    }

    /// Evaluate a full skeletal pose with independent lower-body (legs) and upper-body (torso)
    /// animation blending.
    ///
    /// - `legs_backlerp` / `torso_backlerp`: `0.0` = 100% current frame, `1.0` = 100% old frame.
    /// - Bones with `torso_weight > 0.0` blend smoothly from the legs pose into the torso pose
    ///   and apply `torso_angles_offset` `(pitch, yaw, roll)` in degrees weighted by `torso_weight`.
    #[allow(clippy::too_many_arguments)]
    pub fn evaluate_pose(
        &self,
        legs_old: usize,
        legs_frame: usize,
        legs_backlerp: f32,
        torso_old: usize,
        torso_frame: usize,
        torso_backlerp: f32,
        torso_angles_offset: Vec3,
    ) -> Result<SkeletonPose, ModelError> {
        let mut bone_matrices = Vec::with_capacity(self.bones.len());
        self.evaluate_pose_into(
            legs_old,
            legs_frame,
            legs_backlerp,
            torso_old,
            torso_frame,
            torso_backlerp,
            torso_angles_offset,
            &mut bone_matrices,
        )?;
        Ok(SkeletonPose { bone_matrices })
    }

    /// Evaluate a pose from explicit frame slices (which may belong to different `.mdx` files
    /// sharing this skeleton's bone hierarchy) directly into a caller-provided matrix buffer.
    #[allow(clippy::too_many_arguments)]
    pub fn evaluate_pose_frames_into(
        &self,
        legs_old: MdxFrameSlice<'_>,
        legs_frame: MdxFrameSlice<'_>,
        legs_backlerp: f32,
        torso_old: MdxFrameSlice<'_>,
        torso_frame: MdxFrameSlice<'_>,
        torso_backlerp: f32,
        torso_angles_offset: Vec3,
        out_matrices: &mut Vec<Mat4>,
    ) -> Result<(), ModelError> {
        let num_bones = self.bones.len();
        for slice in [legs_old, legs_frame, torso_old, torso_frame] {
            if slice.bones.len() != num_bones {
                return Err(ModelError::InvalidBoneIndex {
                    context: "mdx.evaluate_pose_frames",
                    index: slice.bones.len() as i32,
                    num_bones,
                });
            }
        }
        evaluate_skeleton_frames_into(
            &self.bones,
            &self.bone_order,
            [legs_old, legs_frame, torso_old, torso_frame],
            legs_backlerp,
            torso_backlerp,
            torso_angles_offset,
            out_matrices,
        );
        Ok(())
    }
}

/// Shared bone info table parser used by both `.mdx` and `.mds`.
pub(crate) fn parse_mdx_bones(
    bytes: &[u8],
    ofs_bones: usize,
    num_bones: usize,
    file_end: usize,
) -> Result<Vec<MdxBoneInfo>, ModelError> {
    checked_span(
        ofs_bones,
        num_bones,
        MDX_BONE_INFO_SIZE,
        file_end,
        "skeleton.bones",
    )?;
    let mut reader = BinReader::at(bytes, ofs_bones, "skeleton.bones")?;
    let mut bones = Vec::with_capacity(num_bones);
    for bone_idx in 0..num_bones {
        let name = reader.read_cstr(MAX_QPATH, "skeleton.bone.name")?;
        let parent = reader.read_i32("skeleton.bone.parent")?;
        let torso_weight = reader.read_f32("skeleton.bone.torso_weight")?;
        let parent_dist = reader.read_f32("skeleton.bone.parent_dist")?;
        let flags = reader.read_i32("skeleton.bone.flags")?;

        if parent < -1 || (parent >= 0 && (parent as usize) >= num_bones) {
            return Err(ModelError::InvalidBoneIndex {
                context: "skeleton.bone.parent",
                index: parent,
                num_bones,
            });
        }
        if parent == bone_idx as i32 {
            return Err(ModelError::CyclicBoneHierarchy {
                bone_index: bone_idx,
            });
        }

        bones.push(MdxBoneInfo {
            name,
            parent,
            torso_weight,
            parent_dist,
            flags,
        });
    }
    Ok(bones)
}

/// Compute topological bone evaluation order (parent always before child), rejecting cycles.
pub(crate) fn compute_bone_order(bones: &[MdxBoneInfo]) -> Result<Vec<usize>, ModelError> {
    let n = bones.len();
    // 0 = unvisited, 1 = visiting, 2 = visited
    let mut state = vec![0u8; n];
    let mut order = Vec::with_capacity(n);

    for start in 0..n {
        if state[start] == 2 {
            continue;
        }
        // Iterative parent chain walk so deeply nested skeletons never overflow the call stack.
        let mut chain = Vec::new();
        let mut curr = start;
        while state[curr] == 0 {
            state[curr] = 1;
            chain.push(curr);
            let parent = bones[curr].parent;
            if parent < 0 {
                break;
            }
            let p_idx = parent as usize;
            if state[p_idx] == 1 {
                return Err(ModelError::CyclicBoneHierarchy { bone_index: p_idx });
            }
            if state[p_idx] == 2 {
                break;
            }
            curr = p_idx;
        }
        // Emit parents before children
        while let Some(idx) = chain.pop() {
            state[idx] = 2;
            order.push(idx);
        }
    }

    Ok(order)
}

/// Shared skeletal frame array parser used by both `.mdx` and `.mds`.
///
/// Returns `(frames, frame_bones)` where `frame_bones` is flattened frame-major
/// (`frame * num_bones + bone_idx`).
pub(crate) fn parse_mdx_frames(
    bytes: &[u8],
    ofs_frames: usize,
    num_frames: usize,
    num_bones: usize,
    file_end: usize,
) -> Result<(Vec<MdxFrame>, Vec<MdxCompressedBone>), ModelError> {
    let bones_bytes =
        num_bones
            .checked_mul(MDX_COMPRESSED_BONE_SIZE)
            .ok_or(ModelError::InvalidOffset {
                context: "skeleton.frame_stride",
                offset: num_bones as i64,
                size: file_end,
            })?;
    let frame_stride =
        MDX_FRAME_HEADER_SIZE
            .checked_add(bones_bytes)
            .ok_or(ModelError::InvalidOffset {
                context: "skeleton.frame_stride",
                offset: bones_bytes as i64,
                size: file_end,
            })?;

    checked_span(
        ofs_frames,
        num_frames,
        frame_stride,
        file_end,
        "skeleton.frames",
    )?;
    let total_bones = num_frames
        .checked_mul(num_bones)
        .ok_or(ModelError::InvalidOffset {
            context: "skeleton.frame_bones",
            offset: num_frames as i64,
            size: file_end,
        })?;
    let mut reader = BinReader::at(bytes, ofs_frames, "skeleton.frames")?;
    let mut frames = Vec::with_capacity(num_frames);
    let mut frame_bones = Vec::with_capacity(total_bones);

    for _ in 0..num_frames {
        let mins = reader.read_vec3("skeleton.frame.mins")?;
        let maxs = reader.read_vec3("skeleton.frame.maxs")?;
        let local_origin = reader.read_vec3("skeleton.frame.local_origin")?;
        let radius = reader.read_f32("skeleton.frame.radius")?;
        let parent_offset = reader.read_vec3("skeleton.frame.parent_offset")?;

        for _ in 0..num_bones {
            let a0 = reader.read_i16("skeleton.bone.angle0")?;
            let a1 = reader.read_i16("skeleton.bone.angle1")?;
            let a2 = reader.read_i16("skeleton.bone.angle2")?;
            let _pad = reader.read_i16("skeleton.bone.angle_pad")?;
            let o0 = reader.read_i16("skeleton.bone.ofs_angle0")?;
            let o1 = reader.read_i16("skeleton.bone.ofs_angle1")?;
            frame_bones.push(MdxCompressedBone {
                angles: [a0, a1, a2],
                ofs_angles: [o0, o1],
            });
        }

        frames.push(MdxFrame {
            mins,
            maxs,
            local_origin,
            radius,
            parent_offset,
        });
    }

    Ok((frames, frame_bones))
}

/// Shared skeletal pose evaluator for both `.mdx` and `.mds`, writing into a caller buffer.
#[allow(clippy::too_many_arguments)]
pub(crate) fn evaluate_skeleton_pose_into(
    bones: &[MdxBoneInfo],
    frames: &[MdxFrame],
    frame_bones: &[MdxCompressedBone],
    bone_order: &[usize],
    legs_old: usize,
    legs_frame: usize,
    legs_backlerp: f32,
    torso_old: usize,
    torso_frame: usize,
    torso_backlerp: f32,
    torso_angles_offset: Vec3,
    out_matrices: &mut Vec<Mat4>,
) -> Result<(), ModelError> {
    let num_frames = frames.len();
    for f in [legs_old, legs_frame, torso_old, torso_frame] {
        if f >= num_frames {
            return Err(ModelError::InvalidFrameIndex {
                frame: f,
                num_frames,
            });
        }
    }

    let num_bones = bones.len();
    let slice_of = |f: usize| MdxFrameSlice {
        frame: &frames[f],
        bones: &frame_bones[f * num_bones..(f + 1) * num_bones],
    };

    evaluate_skeleton_frames_into(
        bones,
        bone_order,
        [
            slice_of(legs_old),
            slice_of(legs_frame),
            slice_of(torso_old),
            slice_of(torso_frame),
        ],
        legs_backlerp,
        torso_backlerp,
        torso_angles_offset,
        out_matrices,
    );
    Ok(())
}

#[derive(Clone, Copy)]
enum FrameLerpMode {
    UseNew,
    UseOld,
    Blend(f32),
}

impl FrameLerpMode {
    #[inline]
    fn new(same_frame: bool, backlerp: f32) -> Self {
        let back = backlerp.clamp(0.0, 1.0);
        if same_frame || back == 0.0 {
            Self::UseNew
        } else if back == 1.0 {
            Self::UseOld
        } else {
            Self::Blend(1.0 - back)
        }
    }

    #[inline]
    fn eval_rot(self, old: [i16; 3], new: [i16; 3]) -> Quat {
        match self {
            Self::UseNew => bone_angles_to_quat(new),
            Self::UseOld => bone_angles_to_quat(old),
            Self::Blend(front) => {
                if old == new {
                    return bone_angles_to_quat(new);
                }
                nlerp_quat(bone_angles_to_quat(old), bone_angles_to_quat(new), front)
            }
        }
    }

    #[inline]
    fn eval_dir(self, old: [i16; 2], new: [i16; 2]) -> Vec3 {
        match self {
            Self::UseNew => bone_ofs_forward(new),
            Self::UseOld => bone_ofs_forward(old),
            Self::Blend(front) => {
                if old == new {
                    return bone_ofs_forward(new);
                }
                lerp_unit_dir(bone_ofs_forward(old), bone_ofs_forward(new), front)
            }
        }
    }
}

/// Pose evaluation over explicit `[legs_old, legs_new, torso_old, torso_new]` frame slices whose
/// bone arrays have already been validated to match `bones`.
fn evaluate_skeleton_frames_into(
    bones: &[MdxBoneInfo],
    bone_order: &[usize],
    [f_legs_old, f_legs_new, f_torso_old, f_torso_new]: [MdxFrameSlice<'_>; 4],
    legs_backlerp: f32,
    torso_backlerp: f32,
    torso_angles_offset: Vec3,
    out_matrices: &mut Vec<Mat4>,
) {
    let num_bones = bones.len();
    out_matrices.resize(num_bones, Mat4::IDENTITY);
    if num_bones == 0 {
        return;
    }

    let legs_same = std::ptr::eq(f_legs_old.bones.as_ptr(), f_legs_new.bones.as_ptr())
        && std::ptr::eq(f_legs_old.frame, f_legs_new.frame);
    let torso_same = std::ptr::eq(f_torso_old.bones.as_ptr(), f_torso_new.bones.as_ptr())
        && std::ptr::eq(f_torso_old.frame, f_torso_new.frame);
    let legs_mode = FrameLerpMode::new(legs_same, legs_backlerp);
    let torso_mode = FrameLerpMode::new(torso_same, torso_backlerp);

    let has_torso_offset = torso_angles_offset.length_squared() > 1e-8;
    let full_torso_rot = if has_torso_offset {
        Some(angles_to_quat(torso_angles_offset))
    } else {
        None
    };

    let root_translation = match legs_mode {
        FrameLerpMode::UseNew => f_legs_new.frame.parent_offset,
        FrameLerpMode::UseOld => f_legs_old.frame.parent_offset,
        FrameLerpMode::Blend(front) => f_legs_old
            .frame
            .parent_offset
            .lerp(f_legs_new.frame.parent_offset, front),
    };

    for &bone_idx in bone_order {
        let info = &bones[bone_idx];
        let w = info.torso_weight.clamp(0.0, 1.0);
        let is_root = info.parent < 0;

        let (rot_q, dir) = if w >= 1.0 {
            let torso_old_b = &f_torso_old.bones[bone_idx];
            let torso_new_b = &f_torso_new.bones[bone_idx];
            let mut rot = torso_mode.eval_rot(torso_old_b.angles, torso_new_b.angles);
            let mut dir = if is_root {
                Vec3::ZERO
            } else {
                torso_mode.eval_dir(torso_old_b.ofs_angles, torso_new_b.ofs_angles)
            };
            if let Some(full_rot) = full_torso_rot {
                rot = full_rot * rot;
                if !is_root {
                    dir = full_rot * dir;
                }
            }
            (rot, dir)
        } else if w <= 0.0 {
            let legs_old_b = &f_legs_old.bones[bone_idx];
            let legs_new_b = &f_legs_new.bones[bone_idx];
            let rot = legs_mode.eval_rot(legs_old_b.angles, legs_new_b.angles);
            let dir = if is_root {
                Vec3::ZERO
            } else {
                legs_mode.eval_dir(legs_old_b.ofs_angles, legs_new_b.ofs_angles)
            };
            (rot, dir)
        } else {
            let legs_old_b = &f_legs_old.bones[bone_idx];
            let legs_new_b = &f_legs_new.bones[bone_idx];
            let torso_old_b = &f_torso_old.bones[bone_idx];
            let torso_new_b = &f_torso_new.bones[bone_idx];
            let legs_rot = legs_mode.eval_rot(legs_old_b.angles, legs_new_b.angles);
            let mut torso_rot = torso_mode.eval_rot(torso_old_b.angles, torso_new_b.angles);
            if let Some(full_rot) = full_torso_rot {
                torso_rot = full_rot * torso_rot;
            }
            let rot = nlerp_quat(legs_rot, torso_rot, w);
            let dir = if is_root {
                Vec3::ZERO
            } else {
                let legs_dir = legs_mode.eval_dir(legs_old_b.ofs_angles, legs_new_b.ofs_angles);
                let mut torso_dir =
                    torso_mode.eval_dir(torso_old_b.ofs_angles, torso_new_b.ofs_angles);
                if let Some(full_rot) = full_torso_rot {
                    torso_dir = full_rot * torso_dir;
                }
                lerp_unit_dir(legs_dir, torso_dir, w)
            };
            (rot, dir)
        };

        let rot = Mat3::from_quat(rot_q);
        let translation = if is_root {
            root_translation
        } else {
            let parent_origin = out_matrices[info.parent as usize].w_axis.truncate();
            parent_origin + dir * info.parent_dist
        };

        out_matrices[bone_idx] = Mat4::from_cols(
            rot.x_axis.extend(0.0),
            rot.y_axis.extend(0.0),
            rot.z_axis.extend(0.0),
            translation.extend(1.0),
        );
    }
}

/// Half-angle conversion factor from degrees to radians.
const HALF_DEG_TO_RAD: f32 = std::f32::consts::PI / 360.0;

/// Exact 16-bit compressed-angle trig table using two 256-entry L1-resident arrays (4 KiB total).
///
/// Mapping `u = (angle as u16) ^ 0x8000` shifts `angle: i16` in `[-32768, 32767]` bijectively to
/// `u = angle + 32768` in `[0, 65535]`, decomposing the half-angle `π * angle / 65536` into
/// `hi_angle = π * ((u >> 8) - 128) / 256` plus `lo_angle = π * (u & 0xff) / 65536`. Exact
/// angle-addition yields `(sin, cos)` of the half-angle, and exact double-angle identities yield
/// `(sin, cos)` of the full angle `2π * angle / 65536` without calling `f32::sin_cos`.
struct ShortTrigLut {
    half_hi: [(f32, f32); 256],
    half_lo: [(f32, f32); 256],
}

impl ShortTrigLut {
    fn new() -> Self {
        let half_hi = std::array::from_fn(|i| {
            let (s, c) = (std::f64::consts::PI * (i as f64 - 128.0) / 256.0).sin_cos();
            (s as f32, c as f32)
        });
        let half_lo = std::array::from_fn(|i| {
            let (s, c) = (std::f64::consts::PI * (i as f64) / 65536.0).sin_cos();
            (s as f32, c as f32)
        });
        Self { half_hi, half_lo }
    }

    #[inline]
    fn half_sin_cos(&self, angle: i16) -> (f32, f32) {
        let u = (angle as u16) ^ 0x8000;
        let (sh, ch) = self.half_hi[(u >> 8) as usize];
        let (sl, cl) = self.half_lo[(u & 0xff) as usize];
        (sh * cl + ch * sl, ch * cl - sh * sl)
    }

    #[inline]
    fn full_sin_cos(&self, angle: i16) -> (f32, f32) {
        let (s, c) = self.half_sin_cos(angle);
        (2.0 * s * c, c * c - s * s)
    }
}

static SHORT_TRIG_LUT: LazyLock<ShortTrigLut> = LazyLock::new(ShortTrigLut::new);

/// Build a unit [`Quat`] matching [`crate::types::angles_to_axis`] (`R_z(yaw) * R_y(pitch) *
/// R_x(roll)`) from precomputed Euler half-angle `(sin, cos)` pairs.
#[inline]
fn quat_from_half_sin_cos(sp: f32, cp: f32, sy: f32, cy: f32, sr: f32, cr: f32) -> Quat {
    Quat::from_xyzw(
        cy * cp * sr - sy * sp * cr,
        cy * sp * cr + sy * cp * sr,
        sy * cp * cr - cy * sp * sr,
        cy * cp * cr + sy * sp * sr,
    )
}

/// Convert id Tech 3 Euler half-angles `(pitch/2, yaw/2, roll/2)` in radians directly into a unit
/// [`Quat`] matching [`crate::types::angles_to_axis`] (`R_z(yaw) * R_y(pitch) * R_x(roll)`).
#[inline]
fn euler_half_rad_to_quat(half_pitch: f32, half_yaw: f32, half_roll: f32) -> Quat {
    let (sp, cp) = half_pitch.sin_cos();
    let (sy, cy) = half_yaw.sin_cos();
    let (sr, cr) = half_roll.sin_cos();
    quat_from_half_sin_cos(sp, cp, sy, cy, sr, cr)
}

/// Convert id Tech 3 Euler angles `(pitch, yaw, roll)` in degrees into a unit [`Quat`] equivalent
/// to [`crate::types::angles_to_axis`].
#[inline]
fn angles_to_quat(angles_deg: Vec3) -> Quat {
    euler_half_rad_to_quat(
        angles_deg.x * HALF_DEG_TO_RAD,
        angles_deg.y * HALF_DEG_TO_RAD,
        angles_deg.z * HALF_DEG_TO_RAD,
    )
}

/// Convert `.mdx`/`.mds` compressed bone Euler angles `[pitch, yaw, roll]` directly into the
/// model-space unit [`Quat`] matching `angles_to_axis(angles).transpose()` (Wolf:ET `R_CalcBone`
/// + `RB_MDM_SurfaceAnim`).
///
/// In Wolf:ET `tr_animation_mdm.c`, `AnglesToAxis(angles, bone->matrix)` writes `[forward, left,
/// up]` into the **rows** of `bone->matrix[3][4]`, and skinning/tag evaluation dots each row with
/// bone-local offsets (`DotProduct(bone->matrix[row], offset)`). Because `angles_to_axis` places
/// `[forward, left, up]` in columns, the column-vector transform matrix is its orthonormal
/// transpose (inverse), which for a unit quaternion is its conjugate.
#[inline]
fn bone_angles_to_quat(angles: [i16; 3]) -> Quat {
    let lut = &*SHORT_TRIG_LUT;
    let (sp, cp) = lut.half_sin_cos(angles[0]);
    let (sy, cy) = lut.half_sin_cos(angles[1]);
    let (sr, cr) = lut.half_sin_cos(angles[2]);
    quat_from_half_sin_cos(sp, cp, sy, cy, sr, cr).conjugate()
}

/// Convert `.mdx`/`.mds` compressed `[pitch, yaw]` parent-offset angles into a unit forward
/// direction matching [`crate::types::angle_forward`].
#[inline]
fn bone_ofs_forward(ofs_angles: [i16; 2]) -> Vec3 {
    let lut = &*SHORT_TRIG_LUT;
    let (sp, cp) = lut.full_sin_cos(ofs_angles[0]);
    let (sy, cy) = lut.full_sin_cos(ofs_angles[1]);
    Vec3::new(cp * cy, cp * sy, -sp)
}

#[inline]
fn nlerp_quat(q0: Quat, q1: Quat, t: f32) -> Quat {
    // Normalized linear interpolation matches slerp closely over adjacent animation keyframes
    // while avoiding acos/sin transcendentals on every bone. `Quat::lerp` performs the
    // shortest-path hemisphere flip and normalizes the result.
    q0.lerp(q1, t)
}

#[inline]
fn lerp_unit_dir(a: Vec3, b: Vec3, t: f32) -> Vec3 {
    let blended = a.lerp(b, t);
    let len_sq = blended.length_squared();
    if len_sq > 1e-10 {
        blended / len_sq.sqrt()
    } else {
        b
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{angle_forward, angles_to_axis, short_to_angle_deg};

    #[test]
    fn short_trig_lut_matches_exact_sin_cos_for_all_i16() {
        let lut = &*SHORT_TRIG_LUT;
        for raw in i16::MIN..=i16::MAX {
            let half_rad = f64::from(raw) * std::f64::consts::PI / 65536.0;
            let (hs_exp, hc_exp) = half_rad.sin_cos();
            let (hs_got, hc_got) = lut.half_sin_cos(raw);
            assert!(
                (hs_got - hs_exp as f32).abs() < 1e-6 && (hc_got - hc_exp as f32).abs() < 1e-6,
                "half_sin_cos mismatch for {raw}: got ({hs_got}, {hc_got}), \
                 expected ({hs_exp}, {hc_exp})"
            );

            let full_rad = f64::from(raw) * std::f64::consts::TAU / 65536.0;
            let (fs_exp, fc_exp) = full_rad.sin_cos();
            let (fs_got, fc_got) = lut.full_sin_cos(raw);
            assert!(
                (fs_got - fs_exp as f32).abs() < 1e-6 && (fc_got - fc_exp as f32).abs() < 1e-6,
                "full_sin_cos mismatch for {raw}: got ({fs_got}, {fc_got}), \
                 expected ({fs_exp}, {fc_exp})"
            );
        }

        for &(p, y) in &[
            (0i16, 0i16),
            (i16::MIN, i16::MAX),
            (-16384, 16384),
            (-1, -1),
            (12345, -23456),
        ] {
            let got = bone_ofs_forward([p, y]);
            let exp = angle_forward(short_to_angle_deg(p), short_to_angle_deg(y));
            assert!(
                got.abs_diff_eq(exp, 1e-5),
                "bone_ofs_forward mismatch for ({p}, {y}): got {got:?}, expected {exp:?}"
            );
        }
    }

    #[test]
    fn direct_euler_quats_match_angles_to_axis_and_transpose() {
        let samples = [
            Vec3::ZERO,
            Vec3::new(90.0, 0.0, 0.0),
            Vec3::new(0.0, 90.0, 0.0),
            Vec3::new(0.0, 0.0, 90.0),
            Vec3::new(60.0, 60.0, 60.0),
            Vec3::new(-16.8, 105.1, 86.3),
            Vec3::new(72.5, -37.7, 140.8),
            Vec3::new(85.6, -152.3, 30.1),
            Vec3::new(-180.0, 180.0, -90.0),
        ];

        for deg in samples {
            let q = angles_to_quat(deg);
            assert!((q.length_squared() - 1.0).abs() < 1e-5);
            let expected = angles_to_axis(deg);
            let actual = Mat3::from_quat(q);
            assert!(
                actual.abs_diff_eq(expected, 1e-5),
                "angles_to_quat mismatch for {deg:?}: expected {expected:?}, got {actual:?}"
            );

            let shorts = [
                (deg.x * (65536.0 / 360.0)).round() as i16,
                (deg.y * (65536.0 / 360.0)).round() as i16,
                (deg.z * (65536.0 / 360.0)).round() as i16,
            ];
            let decoded = Vec3::new(
                short_to_angle_deg(shorts[0]),
                short_to_angle_deg(shorts[1]),
                short_to_angle_deg(shorts[2]),
            );
            let bq = bone_angles_to_quat(shorts);
            assert!((bq.length_squared() - 1.0).abs() < 1e-5);
            let expected_bone = angles_to_axis(decoded).transpose();
            let actual_bone = Mat3::from_quat(bq);
            assert!(
                actual_bone.abs_diff_eq(expected_bone, 1e-5),
                "bone_angles_to_quat mismatch: expected {expected_bone:?}, got {actual_bone:?}"
            );
        }
    }
}
