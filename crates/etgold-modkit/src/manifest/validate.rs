//! Manifest parsing and validation (`[pack]`, `[[model]]`, `[world]`).

mod entities;
mod terrain;
mod world;

use std::path::{Component, Path};

use etgold_bsp::EGW_HARD_COORD_BOUND;

use super::schema::Manifest;
use crate::ModkitError;

impl Manifest {
    /// Parses and validates a manifest.
    ///
    /// # Errors
    /// [`ModkitError::Manifest`] on syntax errors or invalid values.
    pub fn parse(text: &str, path: &Path) -> Result<Self, ModkitError> {
        let manifest: Self = toml::from_str(text).map_err(|e| ModkitError::Manifest {
            path: path.to_owned(),
            message: e.to_string(),
        })?;
        manifest
            .validate()
            .map_err(|message| ModkitError::Manifest {
                path: path.to_owned(),
                message,
            })?;
        Ok(manifest)
    }

    fn validate(&self) -> Result<(), String> {
        let name = &self.pack.name;
        if name.is_empty()
            || !name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        {
            return Err(format!(
                "[pack] name '{name}' must be non-empty ASCII letters, digits, '_' or '-'"
            ));
        }
        for (i, model) in self.model.iter().enumerate() {
            let at = |msg: String| format!("[[model]] #{} ({}): {msg}", i + 1, model.src.display());
            if !is_relative_inside(&model.src) {
                return Err(at("src must be a relative path inside the pack".to_owned()));
            }
            check_pk3_path(&model.out).map_err(|m| at(format!("out: {m}")))?;
            if !model.out.to_ascii_lowercase().ends_with(".md3") {
                return Err(at("out must end in .md3".to_owned()));
            }
            check_pk3_path(&model.shader_prefix).map_err(|m| at(format!("shader_prefix: {m}")))?;
            if Path::new(&model.shader_prefix).extension().is_some() {
                return Err(at("shader_prefix must not have an extension".to_owned()));
            }
            for (field, value) in [
                ("fit_width", model.fit_width),
                ("fit_height", model.fit_height),
            ] {
                if let Some(v) = value
                    && !(v.is_finite() && v > 0.0)
                {
                    return Err(at(format!("{field} must be a positive number")));
                }
            }
            if !model.rotate_z_deg.is_finite() || model.offset.iter().any(|v| !v.is_finite()) {
                return Err(at("rotate_z_deg and offset must be finite".to_owned()));
            }
            if let Some(name) = &model.surface_name
                && (name.is_empty()
                    || name.len() > 40
                    || !name.bytes().all(|b| {
                        b.is_ascii_lowercase() || b.is_ascii_digit() || b"_-".contains(&b)
                    }))
            {
                return Err(at(
                    "surface_name must be 1-40 characters of a-z, 0-9, '_' or '-'".to_owned(),
                ));
            }
            for shader in &model.skin_shaders {
                check_pk3_path(shader).map_err(|m| at(format!("skin_shaders: {m}")))?;
                if Path::new(shader).extension().is_some() {
                    return Err(at(
                        "skin_shaders entries must not have an extension".to_owned()
                    ));
                }
            }
        }
        if let Some(world) = &self.world {
            world::validate_world(world)?;
        }
        Ok(())
    }
}

fn is_valid_coord(v: f32) -> bool {
    v.is_finite() && (-EGW_HARD_COORD_BOUND..=EGW_HARD_COORD_BOUND).contains(&v)
}

fn check_vec3_bound(label: &str, v: [f32; 3]) -> Result<(), String> {
    if v.iter().all(|&c| is_valid_coord(c)) {
        Ok(())
    } else {
        Err(format!(
            "{label} {v:?} must be finite and within ±{EGW_HARD_COORD_BOUND}"
        ))
    }
}

fn check_bounds2(label: &str, mins: [f32; 2], maxs: [f32; 2]) -> Result<(), String> {
    for axis in 0..2 {
        if !is_valid_coord(mins[axis]) || !is_valid_coord(maxs[axis]) {
            return Err(format!(
                "{label} 2D bounds must be finite and within ±{EGW_HARD_COORD_BOUND}"
            ));
        }
        if mins[axis] > maxs[axis] {
            return Err(format!(
                "{label} has inverted 2D bounds on axis {axis}: {} > {}",
                mins[axis], maxs[axis]
            ));
        }
    }
    Ok(())
}

fn check_bounds3(label: &str, mins: [f32; 3], maxs: [f32; 3]) -> Result<(), String> {
    check_vec3_bound(&format!("{label}.mins"), mins)?;
    check_vec3_bound(&format!("{label}.maxs"), maxs)?;
    for axis in 0..3 {
        if mins[axis] > maxs[axis] {
            return Err(format!(
                "{label} has inverted bounds on axis {axis}: {} > {}",
                mins[axis], maxs[axis]
            ));
        }
    }
    Ok(())
}

fn has_extension_ci(path: &Path, expected: &str) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case(expected))
}

fn is_heightmap_ext(path: &Path) -> bool {
    has_extension_ci(path, "png") || has_extension_ci(path, "r16")
}

fn is_raster_image_ext(path: &Path) -> bool {
    ["png", "tga", "jpg", "jpeg"]
        .iter()
        .any(|ext| has_extension_ci(path, ext))
}

/// Whether `path` is relative and never leaves its base directory.
pub(crate) fn is_relative_inside(path: &Path) -> bool {
    path.components()
        .all(|c| matches!(c, Component::Normal(_) | Component::CurDir))
        && path.components().any(|c| matches!(c, Component::Normal(_)))
}

/// Checks a pk3-internal path: relative, `/`-separated, printable ASCII, no `..`.
pub(crate) fn check_pk3_path(path: &str) -> Result<(), String> {
    if path.is_empty() {
        return Err("empty path".to_owned());
    }
    if !path.bytes().all(|b| b.is_ascii_graphic() || b == b' ') {
        return Err(format!("'{path}' must be printable ASCII"));
    }
    if path.contains('\\') || path.starts_with('/') || path.ends_with('/') {
        return Err(format!("'{path}' must be a relative path using '/'"));
    }
    if path
        .split('/')
        .any(|part| part.is_empty() || part == "." || part == "..")
    {
        return Err(format!("'{path}' has an empty, '.' or '..' component"));
    }
    Ok(())
}
