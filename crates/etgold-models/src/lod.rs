//! `.md3` / `.mdc` level-of-detail variants (`foo_1.md3`, `foo_2.md3`) and the
//! `R_ComputeLOD` projected-radius selection with `r_lodbias` / `r_lodscale`.

use etgold_vfs::Vfs;
use glam::Vec3;

use crate::error::ModelError;
use crate::md3::Md3Model;

/// Maximum number of `.md3` LODs (`MD3_MAX_LODS`).
pub const MD3_MAX_LODS: usize = 3;
/// Default `r_lodscale`.
pub const DEFAULT_LOD_SCALE: f32 = 5.0;

/// VFS path of LOD `lod` for `path` (`RE_RegisterModel`: `"<stem>_<lod>.md3"`; LOD 0 is `path`).
#[must_use]
pub fn lod_path(path: &str, lod: usize) -> String {
    if lod == 0 {
        return path.to_owned();
    }
    let stem = path.rfind('.').map_or(path, |dot| &path[..dot]);
    format!("{stem}_{lod}.md3")
}

/// `RadiusFromBounds`.
#[must_use]
pub fn radius_from_bounds(mins: Vec3, maxs: Vec3) -> f32 {
    mins.abs().max(maxs.abs()).length()
}

/// `ProjectRadius`: projected bounding-sphere radius in NDC units for a sphere `view_depth`
/// units in front of the camera, where `proj_y = 1 / tan(fov_y / 2)` (projection `[5]`).
#[must_use]
pub fn project_radius(radius: f32, view_depth: f32, proj_y: f32) -> f32 {
    if view_depth <= 0.0 {
        return 0.0;
    }
    (radius.abs() * proj_y / view_depth).min(1.0)
}

/// `R_ComputeLOD`: pick a LOD index from a projected radius (`0.0` = intersects the near
/// plane), clamped to `[0, num_lods - 1]` after applying `lod_bias`.
#[must_use]
pub fn compute_lod(projected_radius: f32, num_lods: usize, lod_scale: f32, lod_bias: i32) -> usize {
    if num_lods == 0 {
        return 0;
    }
    let max = num_lods as i32 - 1;
    let mut lod = if num_lods < 2 {
        0
    } else {
        let flod = if projected_radius != 0.0 {
            1.0 - projected_radius * lod_scale.min(20.0)
        } else {
            0.0
        };
        ((flod * num_lods as f32).round() as i32).clamp(0, max)
    };
    lod = (lod + lod_bias).clamp(0, max);
    lod as usize
}

/// `R_ComputeLOD` for a bounding sphere of `radius` whose centre lies `view_depth` units along
/// the view axis (`proj_y = 1 / tan(fov_y / 2)`).
///
/// A sphere entirely behind the view (`view_depth < -radius`) can only be seen by shadow or
/// secondary views and takes the coarsest LOD (`num_lods - 1`); ET's `ProjectRadius` would
/// report `0` there and force full detail. Spheres crossing the near plane keep full detail.
#[must_use]
pub fn compute_lod_at_depth(
    radius: f32,
    view_depth: f32,
    proj_y: f32,
    num_lods: usize,
    lod_scale: f32,
    lod_bias: i32,
) -> usize {
    if num_lods == 0 {
        return 0;
    }
    if view_depth < -radius.abs() {
        return num_lods - 1;
    }
    compute_lod(
        project_radius(radius, view_depth, proj_y),
        num_lods,
        lod_scale,
        lod_bias,
    )
}

/// A model with its contiguous LOD chain (`lods[0]` = full detail).
#[derive(Debug, Clone, PartialEq)]
pub struct Md3LodSet {
    /// Loaded LOD models (`.md3` or `.mdc`, decoded by magic).
    pub lods: Vec<Md3Model>,
}

impl Md3LodSet {
    /// Load `path` (with `.md3` -> `.mdc` fallback) plus any `_1` / `_2` LOD files.
    pub fn load_from_vfs(vfs: &Vfs, path: &str) -> Result<Self, ModelError> {
        let mut lods = vec![Md3Model::load_from_vfs(vfs, path)?];
        for lod in 1..MD3_MAX_LODS {
            match Md3Model::load_from_vfs(vfs, &lod_path(path, lod)) {
                Ok(model) => lods.push(model),
                Err(_) => break,
            }
        }
        Ok(Self { lods })
    }

    /// Bounding radius of `frame` of the full-detail model, scaled by `scale`.
    #[must_use]
    pub fn radius(&self, frame: usize, scale: Vec3) -> f32 {
        self.lods
            .first()
            .and_then(|m| m.frames.get(frame).or_else(|| m.frames.first()))
            .map_or(0.0, |f| radius_from_bounds(f.mins * scale, f.maxs * scale))
    }

    /// Select the LOD for a model whose origin lies `view_depth` units along the view axis
    /// (see [`compute_lod_at_depth`]).
    #[must_use]
    pub fn select(
        &self,
        radius: f32,
        view_depth: f32,
        proj_y: f32,
        lod_scale: f32,
        lod_bias: i32,
    ) -> usize {
        compute_lod_at_depth(
            radius,
            view_depth,
            proj_y,
            self.lods.len(),
            lod_scale,
            lod_bias,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lod_paths_follow_register_model_naming() {
        assert_eq!(lod_path("models/a/tree.md3", 0), "models/a/tree.md3");
        assert_eq!(lod_path("models/a/tree.md3", 1), "models/a/tree_1.md3");
        assert_eq!(lod_path("models/a/tree.mdc", 2), "models/a/tree_2.md3");
    }

    #[test]
    fn radius_from_bounds_uses_farthest_corner() {
        let r = radius_from_bounds(Vec3::new(-3.0, -1.0, 0.0), Vec3::new(1.0, 4.0, 0.0));
        assert!((r - 5.0).abs() < 1e-6);
    }

    #[test]
    fn projected_radius_matches_projection_math() {
        // 90 deg vertical fov -> proj_y = 1; radius 10 at depth 100 -> 0.1.
        assert!((project_radius(10.0, 100.0, 1.0) - 0.1).abs() < 1e-6);
        assert_eq!(project_radius(10.0, -5.0, 1.0), 0.0);
        assert_eq!(project_radius(1000.0, 1.0, 1.0), 1.0);
    }

    #[test]
    fn lod_selection_math_matches_r_compute_lod() {
        // Single LOD: always 0 regardless of bias.
        assert_eq!(compute_lod(0.01, 1, 5.0, 2), 0);
        // Near plane intersection -> LOD 0.
        assert_eq!(compute_lod(0.0, 3, 5.0, 0), 0);
        // Big on screen: flod = 1 - 0.2 * 5 = 0 -> 0.
        assert_eq!(compute_lod(0.2, 3, 5.0, 0), 0);
        // flod = 1 - 0.08 * 5 = 0.6 -> round(1.8) = 2.
        assert_eq!(compute_lod(0.08, 3, 5.0, 0), 2);
        // flod = 1 - 0.15 * 5 = 0.25 -> round(0.75) = 1.
        assert_eq!(compute_lod(0.15, 3, 5.0, 0), 1);
        // Tiny on screen clamps to the coarsest LOD.
        assert_eq!(compute_lod(0.001, 3, 5.0, 0), 2);
        // Bias shifts and clamps.
        assert_eq!(compute_lod(0.15, 3, 5.0, 1), 2);
        assert_eq!(compute_lod(0.15, 3, 5.0, -5), 0);
        // lod scale is capped at 20.
        assert_eq!(
            compute_lod(0.04, 2, 100.0, 0),
            compute_lod(0.04, 2, 20.0, 0)
        );
    }

    #[test]
    fn models_behind_the_view_take_the_coarsest_lod() {
        // Entirely behind the camera: coarsest LOD regardless of bias.
        assert_eq!(compute_lod_at_depth(10.0, -10.5, 1.0, 3, 5.0, 0), 2);
        assert_eq!(compute_lod_at_depth(10.0, -500.0, 1.0, 3, 5.0, -5), 2);
        assert_eq!(compute_lod_at_depth(10.0, -500.0, 1.0, 1, 5.0, 0), 0);
        assert_eq!(compute_lod_at_depth(10.0, -500.0, 1.0, 0, 5.0, 0), 0);
        // Crossing the near plane (`ProjectRadius` = 0): full detail, as in `R_ComputeLOD`.
        assert_eq!(compute_lod_at_depth(10.0, -9.0, 1.0, 3, 5.0, 0), 0);
        assert_eq!(compute_lod_at_depth(10.0, 0.0, 1.0, 3, 5.0, 0), 0);
        // In front: identical to `compute_lod(project_radius(..))`.
        assert_eq!(
            compute_lod_at_depth(10.0, 125.0, 1.0, 3, 5.0, 0),
            compute_lod(project_radius(10.0, 125.0, 1.0), 3, 5.0, 0)
        );
    }
}
