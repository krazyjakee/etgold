//! `pack.toml` manifest (see `mods/README.md` for the reference).

use std::path::{Component, Path, PathBuf};

use serde::Deserialize;

use crate::ModkitError;

/// Parsed `pack.toml`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    /// `[pack]` table.
    pub pack: PackInfo,
    /// `[[model]]` entries.
    #[serde(default)]
    pub model: Vec<ModelEntry>,
}

/// `[pack]` table.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PackInfo {
    /// Pack name: ASCII letters, digits, `_` and `-` (e.g. `zz_etgold_xmas`).
    pub name: String,
    /// Content version; the pk3 is named `<name>_v<version>.pk3`.
    pub version: u32,
}

/// Source forward axis (`face`), in glTF (`+Y` up) terms.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Default)]
pub enum Face {
    /// glTF `+X` (Blender `+X`).
    #[default]
    #[serde(rename = "+X")]
    PosX,
    /// glTF `-X` (Blender `-X`).
    #[serde(rename = "-X")]
    NegX,
    /// glTF `+Z`, glTF's own "front" (Blender `-Y`).
    #[serde(rename = "+Z")]
    PosZ,
    /// glTF `-Z` (Blender `+Y`).
    #[serde(rename = "-Z")]
    NegZ,
}

impl Face {
    /// Rotation about id Tech 3 `+Z` (radians, counter-clockwise from above) that turns this
    /// source axis into id Tech 3 `+X` (forward), after the glTF to id Tech 3 axis conversion
    /// `(x, y, z) -> (x, -z, y)`.
    #[must_use]
    pub fn yaw_to_forward(self) -> f32 {
        use std::f32::consts::{FRAC_PI_2, PI};
        match self {
            // glTF +X -> id +X.
            Self::PosX => 0.0,
            // glTF -X -> id -X.
            Self::NegX => PI,
            // glTF +Z -> id -Y: rotate +90 degrees to reach +X.
            Self::PosZ => FRAC_PI_2,
            // glTF -Z -> id +Y: rotate -90 degrees.
            Self::NegZ => -FRAC_PI_2,
        }
    }
}

/// Exported texture format.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum TextureFormat {
    /// Uncompressed 24/32-bit TGA (keeps alpha).
    #[default]
    Tga,
    /// Baseline JPEG, quality 90 (no alpha).
    Jpg,
}

impl TextureFormat {
    /// File extension.
    #[must_use]
    pub fn extension(self) -> &'static str {
        match self {
            Self::Tga => "tga",
            Self::Jpg => "jpg",
        }
    }
}

/// `[[model]]` entry: one GLB converted to one MD3.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelEntry {
    /// GLB source, relative to the pack directory.
    pub src: PathBuf,
    /// MD3 path inside the pk3 (e.g. `models/multiplayer/medpack/medpack.md3`).
    pub out: String,
    /// Shader/texture name for the generated surfaces (no extension). A single-surface model
    /// uses it as is; with several surfaces each gets `<shader_prefix>_<surface>`.
    pub shader_prefix: String,
    /// Scale so the widest horizontal (X/Y) extent equals this, in game units.
    pub fit_width: Option<f32>,
    /// Scale so the vertical (Z) extent equals this, in game units. With `fit_width` too, the
    /// height is scaled independently (non-uniform); alone it scales uniformly.
    pub fit_height: Option<f32>,
    /// Source forward axis, turned to id Tech 3 `+X`.
    #[serde(default)]
    pub face: Face,
    /// Extra counter-clockwise rotation about `+Z` (degrees), after `face`.
    #[serde(default)]
    pub rotate_z_deg: f32,
    /// Translation in game units, applied last.
    #[serde(default)]
    pub offset: [f32; 3],
    /// Texture file format (`tga` or `jpg`).
    #[serde(default)]
    pub texture_format: TextureFormat,
    /// MD3 surface name for a single-surface model, instead of the glTF material name. Set it
    /// to the name stock `.skin` files map (e.g. `helmet`) when the model replaces a stock one.
    #[serde(default)]
    pub surface_name: Option<String>,
    /// Extra shader names defined with this model's texture: the names stock `.skin` files assign
    /// to the surface (e.g. `models/players/temperate/axis/medic/helmet`). Stock clients draw a
    /// skinned surface with the skin's shader, so without these they would show the stock
    /// image, or the default texture if the surface name is unknown to the skin.
    #[serde(default)]
    pub skin_shaders: Vec<String>,
}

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
        Ok(())
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_skin_override_fields() {
        let text = r#"
[pack]
name = "p"
version = 1

[[model]]
src = "hat.glb"
out = "models/players/temperate/axis/helmet.md3"
shader_prefix = "models/p/hat"
surface_name = "helmet"
skin_shaders = ["models/players/temperate/axis/medic/helmet"]
"#;
        let m = Manifest::parse(text, Path::new("pack.toml")).expect("parse");
        assert_eq!(m.model[0].surface_name.as_deref(), Some("helmet"));
        assert_eq!(m.model[0].skin_shaders.len(), 1);
        for bad in [
            "surface_name = \"Helmet\"",
            "surface_name = \"\"",
            "skin_shaders = [\"models/x.tga\"]",
            "skin_shaders = [\"../x\"]",
        ] {
            let text = format!(
                "[pack]\nname = \"p\"\nversion = 1\n[[model]]\nsrc = \"a.glb\"\n\
                 out = \"x.md3\"\nshader_prefix = \"s\"\n{bad}\n"
            );
            assert!(
                Manifest::parse(&text, Path::new("pack.toml")).is_err(),
                "{bad}"
            );
        }
    }

    #[test]
    fn parses_the_documented_example() {
        let text = r#"
[pack]
name = "zz_etgold_xmas"
version = 1

[[model]]
src = "src/models/present.glb"
out = "models/multiplayer/medpack/medpack.md3"
shader_prefix = "models/etgold_xmas/present"
fit_width = 26.0
face = "+Z"
offset = [0.0, 0.0, 1.5]
"#;
        let m = Manifest::parse(text, Path::new("pack.toml")).expect("parse");
        assert_eq!(m.pack.name, "zz_etgold_xmas");
        assert_eq!(m.model.len(), 1);
        assert_eq!(m.model[0].face, Face::PosZ);
        assert_eq!(m.model[0].fit_width, Some(26.0));
        assert_eq!(m.model[0].texture_format, TextureFormat::Tga);
    }

    #[test]
    fn rejects_bad_values() {
        let base = "[pack]\nname = \"p\"\nversion = 1\n[[model]]\nsrc = \"a.glb\"\n";
        for extra in [
            "out = \"../x.md3\"\nshader_prefix = \"s\"",
            "out = \"x.mdc\"\nshader_prefix = \"s\"",
            "out = \"x.md3\"\nshader_prefix = \"s.tga\"",
            "out = \"x.md3\"\nshader_prefix = \"s\"\nfit_width = -1.0",
            "out = \"x.md3\"\nshader_prefix = \"s\"\nface = \"+Y\"",
            "out = \"x.md3\"\nshader_prefix = \"s\"\nunknown = 1",
        ] {
            assert!(
                Manifest::parse(&format!("{base}{extra}\n"), Path::new("p")).is_err(),
                "{extra}"
            );
        }
        assert!(Manifest::parse("[pack]\nname = \"a b\"\nversion = 1\n", Path::new("p")).is_err());
    }
}
