use std::sync::{Arc, OnceLock};

use bevy::prelude::*;
use etgold_models::{LerpFrame, LoadedCharacter, SkeletonPose, skin_surface_into};

use crate::render::characters::budget::{CharacterPoseKey, SkinCadenceTier};
use crate::render::characters::rig_mesh;
use crate::render::characters::seated_pose::apply_seated_pose;
use crate::render::ragdoll::RagdollQuality;

/// Minimum dirty rigs in one frame before fanning out bone-palette-only `.mdx` pose evaluation
/// across worker threads via `std::thread::scope`.
///
/// Evaluating one GPU-skinned rig is a few dozen bone concatenations, far cheaper than creating
/// and joining an OS thread, so small batches (any ordinary firefight) stay on the calling
/// thread: at the old threshold of 4 every frame with four moving players nearby spawned up to
/// four threads, on top of the main, render, task-pool and audio threads.
const PARALLEL_POSE_EVAL_THRESHOLD: usize = 16;

/// Minimum dirty rigs before fanning out when any of them needs CPU-fallback skinning (per-vertex
/// work that does repay a worker thread).
const PARALLEL_CPU_SKIN_THRESHOLD: usize = 4;

/// Logical CPU count at or below which bone-palette-only evaluation never fans out: on a 2C/4T
/// machine the extra threads only preempt the render thread.
const SERIAL_POSE_EVAL_MAX_CORES: usize = 4;

/// Maximum worker threads used for parallel skeletal pose evaluation per frame.
const MAX_POSE_EVAL_WORKERS: usize = 4;

/// CPU-fallback skinned surface output computed during parallel pose evaluation.
pub(in crate::render::characters) struct CpuSurfaceSkinOutput {
    pub(in crate::render::characters) surface_index: usize,
    pub(in crate::render::characters) lod_verts: usize,
    pub(in crate::render::characters) positions: Vec<glam::Vec3>,
    pub(in crate::render::characters) normals: Vec<glam::Vec3>,
}

/// Reusable heap allocations recycled across frames for [`PoseEvalJob`] so character skinning
/// avoids allocating/dropping bone matrices and CPU-skinning scratch buffers every frame.
#[derive(Default)]
pub(in crate::render::characters) struct PoseJobBuffers {
    pub(in crate::render::characters) cpu_surface_indices: Vec<usize>,
    pub(in crate::render::characters) bone_matrices: Vec<glam::Mat4>,
    pub(in crate::render::characters) cpu_surfaces: Vec<CpuSurfaceSkinOutput>,
    pub(in crate::render::characters) cpu_surface_pool: Vec<CpuSurfaceSkinOutput>,
}

/// Self-contained skeletal pose evaluation (and optional CPU-fallback skinning) work item so
/// dirty rigs evaluate `.mdx` bone hierarchies in parallel before writing bone palettes or
/// fallback meshes.
pub(in crate::render::characters) struct PoseEvalJob {
    pub(in crate::render::characters) entity: Entity,
    pub(in crate::render::characters) character: Arc<LoadedCharacter>,
    pub(in crate::render::characters) undressed: bool,
    pub(in crate::render::characters) legs: LerpFrame,
    pub(in crate::render::characters) torso: LerpFrame,
    pub(in crate::render::characters) torso_offset: glam::Vec3,
    /// Bend the evaluated legs into the vehicle seated pose (`seated_pose`).
    pub(in crate::render::characters) seated: bool,
    pub(in crate::render::characters) lod_fraction: f32,
    pub(in crate::render::characters) pose_key: CharacterPoseKey,
    pub(in crate::render::characters) cadence_tier: SkinCadenceTier,
    pub(in crate::render::characters) stagger_slot: u32,
    pub(in crate::render::characters) dead: bool,
    pub(in crate::render::characters) ragdoll_owns: bool,
    pub(in crate::render::characters) ragdoll_quality: RagdollQuality,
    pub(in crate::render::characters) body_origin: Option<glam::Vec3>,
    pub(in crate::render::characters) head_angles: glam::Vec3,
    pub(in crate::render::characters) torso_angles: glam::Vec3,
    /// Surface indices requiring CPU fallback skinning (empty for GPU-skinned or ragdoll rigs).
    pub(in crate::render::characters) cpu_surface_indices: Vec<usize>,
    /// Output bone matrices (`ET Z-up`).
    pub(in crate::render::characters) bone_matrices: Vec<glam::Mat4>,
    /// Output CPU-fallback skinned surface prefixes.
    pub(in crate::render::characters) cpu_surfaces: Vec<CpuSurfaceSkinOutput>,
    /// Recycled `CpuSurfaceSkinOutput` buffers reused across frames to avoid per-frame allocs.
    pub(in crate::render::characters) cpu_surface_pool: Vec<CpuSurfaceSkinOutput>,
    /// Whether `evaluate_pose_into` succeeded.
    pub(in crate::render::characters) ok: bool,
}

impl PoseEvalJob {
    /// Extracts the reusable heap buffers from this job, dropping the `Arc<LoadedCharacter>`.
    pub(in crate::render::characters) fn into_buffers(mut self) -> PoseJobBuffers {
        self.cpu_surface_indices.clear();
        self.bone_matrices.clear();
        for mut out in self.cpu_surfaces.drain(..) {
            out.positions.clear();
            out.normals.clear();
            self.cpu_surface_pool.push(out);
        }
        PoseJobBuffers {
            cpu_surface_indices: self.cpu_surface_indices,
            bone_matrices: self.bone_matrices,
            cpu_surfaces: self.cpu_surfaces,
            cpu_surface_pool: self.cpu_surface_pool,
        }
    }
}

fn run_pose_eval_job(job: &mut PoseEvalJob) {
    job.ok = job
        .character
        .evaluate_pose_into(
            &job.legs,
            &job.torso,
            job.torso_offset,
            &mut job.bone_matrices,
        )
        .is_ok();
    if job.ok
        && job.seated
        && let Some(skeleton) = job.character.reference_skeleton()
    {
        apply_seated_pose(&skeleton.bones, &mut job.bone_matrices);
    }
    for mut out in job.cpu_surfaces.drain(..) {
        out.positions.clear();
        out.normals.clear();
        job.cpu_surface_pool.push(out);
    }
    if !job.ok || job.cpu_surface_indices.is_empty() {
        return;
    }
    let body_mesh = rig_mesh(&job.character, job.undressed);
    let pose = SkeletonPose {
        bone_matrices: std::mem::take(&mut job.bone_matrices),
    };
    for &surf_idx in &job.cpu_surface_indices {
        let Some(surface) = body_mesh.surfaces.get(surf_idx) else {
            continue;
        };
        let lod_verts = surface.lod_vertex_count(job.lod_fraction);
        let mut out = job
            .cpu_surface_pool
            .pop()
            .unwrap_or_else(|| CpuSurfaceSkinOutput {
                surface_index: surf_idx,
                lod_verts,
                positions: Vec::with_capacity(lod_verts),
                normals: Vec::with_capacity(lod_verts),
            });
        out.surface_index = surf_idx;
        out.lod_verts = lod_verts;
        out.positions.clear();
        out.normals.clear();
        if skin_surface_into(
            surface,
            &pose,
            Some(lod_verts),
            &mut out.positions,
            &mut out.normals,
        )
        .is_ok()
        {
            job.cpu_surfaces.push(out);
        } else {
            job.cpu_surface_pool.push(out);
        }
    }
    job.bone_matrices = pose.bone_matrices;
}

/// Evaluates `jobs` serially for small batches and across up to [`MAX_POSE_EVAL_WORKERS`] scoped
/// worker threads for large ones ([`PARALLEL_POSE_EVAL_THRESHOLD`] rigs, or
/// [`PARALLEL_CPU_SKIN_THRESHOLD`] when CPU-fallback skinning is involved).
pub(in crate::render::characters) fn evaluate_pose_jobs(jobs: &mut [PoseEvalJob]) {
    if jobs.is_empty() {
        return;
    }
    static AVAILABLE_CORES: OnceLock<usize> = OnceLock::new();
    let cores = *AVAILABLE_CORES.get_or_init(|| {
        std::thread::available_parallelism().map_or(1, std::num::NonZeroUsize::get)
    });
    let workers = cores.min(MAX_POSE_EVAL_WORKERS).min(jobs.len());
    let cpu_skinning = jobs.iter().any(|job| !job.cpu_surface_indices.is_empty());
    let threshold = if cpu_skinning {
        PARALLEL_CPU_SKIN_THRESHOLD
    } else {
        PARALLEL_POSE_EVAL_THRESHOLD
    };
    let serial = jobs.len() < threshold
        || workers <= 1
        || (!cpu_skinning && cores <= SERIAL_POSE_EVAL_MAX_CORES);
    if serial {
        for job in jobs {
            run_pose_eval_job(job);
        }
        return;
    }
    let chunk_size = jobs.len().div_ceil(workers);
    std::thread::scope(|scope| {
        for chunk in jobs.chunks_mut(chunk_size) {
            scope.spawn(move || {
                for job in chunk {
                    run_pose_eval_job(job);
                }
            });
        }
    });
}
