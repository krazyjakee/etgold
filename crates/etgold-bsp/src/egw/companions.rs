use etgold_vfs::Vfs;
use serde::{Deserialize, Serialize};

use super::manifest::{EgwError, EgwManifest, MAX_EGW_INLINE_MODELS, resolve_egw_vfs_path};
use super::validation::{
    Field, Indexed, validate_vec3_bound, validate_vec3_finite, validate_vfs_path,
};

/// Supported `.egwsurf` brush-surface companion schema version.
pub const EGW_SURFACE_FORMAT_VERSION: u32 = 1;

/// Maximum accepted `.egwsurf` companion size in bytes (4 MiB).
pub const MAX_EGW_SURFACE_BYTES: usize = 4 * 1024 * 1024;

/// Maximum textured brush faces in one `.egwsurf` companion.
pub const MAX_EGW_SURFACE_FACES: usize = 65_536;

/// Maximum shader / texture name length on a textured brush face (`MAX_QPATH - 1`).
pub const MAX_EGW_SHADER_NAME_LEN: usize = 63;

/// One textured face of a world collision brush in an [`EgwSurfaceTable`].
///
/// Texture coordinates follow the Quake 3 `.map` projection baked into texel units: a world-space
/// Z-up point `p` on the face maps to texel `(s, t) = (dot(p, s.xyz) + s.w, dot(p, t.xyz) + t.w)`;
/// renderers divide by the texture's width / height.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EgwBrushFace {
    /// Index into [`EgwManifest::collision_brushes`].
    pub brush: u32,
    /// Index into that brush's [`crate::egw::EgwCollisionBrush::planes`].
    pub plane: u32,
    /// Q3 shader or extension-less texture name (`textures/town_wall/town_c38a`).
    pub shader: String,
    /// Texel-space S projection `[x, y, z, offset]`.
    pub s: [f32; 4],
    /// Texel-space T projection `[x, y, z, offset]`.
    pub t: [f32; 4],
}

/// One textured face of an inline brush submodel (`*1`, `*2`, ...) in an [`EgwSurfaceTable`].
///
/// Texture coordinates follow the Quake 3 `.map` projection baked into texel units in the
/// submodel's local Z-up space: a local-space point `p` on the face maps to texel
/// `(s, t) = (dot(p, s.xyz) + s.w, dot(p, t.xyz) + t.w)`; renderers divide by the texture's
/// width / height.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EgwInlineBrushFace {
    /// One-based inline brush model index (`1` = `*1`, indexing `EgwManifest::inline_models[0]`).
    pub model: u32,
    /// Index into that inline model's [`crate::egw::EgwInlineModel::brushes`].
    pub brush: u32,
    /// Index into that brush's [`crate::egw::EgwCollisionBrush::planes`].
    pub plane: u32,
    /// Q3 shader or extension-less texture name (`textures/doors/door_metal`).
    pub shader: String,
    /// Texel-space S projection `[x, y, z, offset]` in submodel local space.
    pub s: [f32; 4],
    /// Texel-space T projection `[x, y, z, offset]` in submodel local space.
    pub t: [f32; 4],
}

/// Render-only brush surfaces of an ETGold World, stored beside the manifest as
/// `maps/<name>.egwsurf` (TOML).
///
/// Collision brushes carry only planes and flags; this companion names the Q3 shader and texture
/// projection of every *drawn* world and inline-model (`*1..N`) brush face so `.egw` brushes
/// render like id Tech 3 geometry. Brushes without entries keep the renderer's default material;
/// servers never need it.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct EgwSurfaceTable {
    /// Format version (must equal [`EGW_SURFACE_FORMAT_VERSION`]).
    pub version: u32,
    /// Textured world brush faces.
    #[serde(default)]
    pub faces: Vec<EgwBrushFace>,
    /// Textured inline brush submodel (`*1..N`) faces.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub inline_faces: Vec<EgwInlineBrushFace>,
}

impl EgwSurfaceTable {
    /// Returns `true` when neither world nor inline brush faces are present.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.faces.is_empty() && self.inline_faces.is_empty()
    }
    /// VFS path of the companion of map `map_name` (`maps/<name>.egwsurf`).
    #[must_use]
    pub fn vfs_path(map_name: &str) -> String {
        companion_vfs_path(map_name, ".egwsurf")
    }

    /// Parse and validate a companion from TOML text (size, version, caps, finite projections,
    /// shader names).
    pub fn parse(text: &str) -> Result<Self, EgwError> {
        if text.len() > MAX_EGW_SURFACE_BYTES {
            return Err(EgwError::TooLarge);
        }
        let table: Self = toml::from_str(text).map_err(|err| EgwError::Parse(err.to_string()))?;
        table.validate()?;
        Ok(table)
    }

    /// Serialize to TOML.
    pub fn to_toml_string(&self) -> Result<String, EgwError> {
        toml::to_string_pretty(self).map_err(|err| EgwError::Parse(err.to_string()))
    }

    /// Load the companion of `map_name` from `vfs`: `None` when the map has none, `Some(Err)`
    /// when it exists but is invalid.
    pub fn load_from_vfs(vfs: &Vfs, map_name: &str) -> Option<Result<Self, EgwError>> {
        load_toml_companion_from_vfs(
            vfs,
            &Self::vfs_path(map_name),
            MAX_EGW_SURFACE_BYTES,
            Self::parse,
        )
    }

    /// Validate version, caps, shader names and projections.
    pub fn validate(&self) -> Result<(), EgwError> {
        if self.version != EGW_SURFACE_FORMAT_VERSION {
            return Err(EgwError::UnsupportedVersion);
        }
        let total_faces = self.faces.len().saturating_add(self.inline_faces.len());
        if total_faces > MAX_EGW_SURFACE_FACES {
            return Err(EgwError::LimitExceeded(format!(
                "surface faces {total_faces} exceed limit ({MAX_EGW_SURFACE_FACES})"
            )));
        }
        for (idx, face) in self.faces.iter().enumerate() {
            let name = face.shader.trim();
            if name.is_empty() || name.len() > MAX_EGW_SHADER_NAME_LEN {
                return Err(EgwError::Parse(format!(
                    "faces[{idx}].shader must be 1..={MAX_EGW_SHADER_NAME_LEN} characters"
                )));
            }
            validate_vfs_path(Field(Indexed("faces", idx), "shader"), name)?;
            if !face.s.iter().chain(face.t.iter()).all(|v| v.is_finite()) {
                return Err(EgwError::OutOfBounds(format!(
                    "faces[{idx}] texture projection is not finite"
                )));
            }
        }
        for (idx, face) in self.inline_faces.iter().enumerate() {
            if face.model == 0 || (face.model as usize) > MAX_EGW_INLINE_MODELS {
                return Err(EgwError::OutOfBounds(format!(
                    "inline_faces[{idx}].model {} must be in 1..={MAX_EGW_INLINE_MODELS}",
                    face.model
                )));
            }
            let name = face.shader.trim();
            if name.is_empty() || name.len() > MAX_EGW_SHADER_NAME_LEN {
                return Err(EgwError::Parse(format!(
                    "inline_faces[{idx}].shader must be 1..={MAX_EGW_SHADER_NAME_LEN} characters"
                )));
            }
            validate_vfs_path(Field(Indexed("inline_faces", idx), "shader"), name)?;
            if !face.s.iter().chain(face.t.iter()).all(|v| v.is_finite()) {
                return Err(EgwError::OutOfBounds(format!(
                    "inline_faces[{idx}] texture projection is not finite"
                )));
            }
        }
        Ok(())
    }

    /// Faces whose brush / plane index exists in `manifest` (stale entries are dropped).
    pub fn faces_for<'a>(
        &'a self,
        manifest: &'a EgwManifest,
    ) -> impl Iterator<Item = &'a EgwBrushFace> + 'a {
        self.faces.iter().filter(|f| {
            manifest
                .collision_brushes
                .get(f.brush as usize)
                .is_some_and(|b| (f.plane as usize) < b.planes.len())
        })
    }

    /// Inline submodel faces whose `(model, brush, plane)` index exists in `manifest` (stale
    /// entries are dropped).
    pub fn inline_faces_for<'a>(
        &'a self,
        manifest: &'a EgwManifest,
    ) -> impl Iterator<Item = &'a EgwInlineBrushFace> + 'a {
        self.inline_faces.iter().filter(|f| {
            usize::try_from(f.model)
                .ok()
                .and_then(|m| m.checked_sub(1))
                .and_then(|idx| manifest.inline_models.get(idx))
                .and_then(|m| m.brushes.get(f.brush as usize))
                .is_some_and(|b| (f.plane as usize) < b.planes.len())
        })
    }
}

/// Supported `.egwsky` scaled 3D skybox vista companion schema version.
pub const EGW_SKYBOX_3D_FORMAT_VERSION: u32 = 1;

/// Maximum accepted `.egwsky` companion size in bytes (64 KiB).
pub const MAX_EGW_SKYBOX_3D_BYTES: usize = 64 * 1024;

/// Default camera parallax ratio (`1:16`, Source Engine `sky_camera` default) for `.egwsky`.
pub const DEFAULT_EGW_SKYBOX_3D_SCALE: f32 = 0.0625;

/// Default miniature near clip plane (Quake units) when a 3D skybox vista does not specify one.
pub const DEFAULT_SKYBOX_3D_CLIP_NEAR: f32 = 1.0;

/// Default miniature far clip plane (Quake units) when a 3D skybox vista does not specify one.
pub const DEFAULT_SKYBOX_3D_CLIP_FAR: f32 = 16_384.0;

/// `worldspawn` key storing the boundary mode (`"clip_wall"`, `"out_of_bounds"`, or `"both"`).
pub const WORLDSPAWN_BOUNDS_MODE_KEY: &str = "egw_bounds_mode";

/// `worldspawn` key storing playable XY minimum coordinates (`"min_x min_y"`).
pub const WORLDSPAWN_BOUNDS_MINS_KEY: &str = "egw_bounds_mins";

/// `worldspawn` key storing playable XY maximum coordinates (`"max_x max_y"`).
pub const WORLDSPAWN_BOUNDS_MAXS_KEY: &str = "egw_bounds_maxs";

/// `worldspawn` key storing the return-to-battlefield grace period in seconds.
pub const WORLDSPAWN_BOUNDS_RETURN_SECS_KEY: &str = "egw_bounds_return_secs";

/// Playable-area boundary enforcement strategy authored in `pack.toml` (`[world.bounds]`) and
/// propagated via `worldspawn.egw_bounds_mode`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorldBoundsMode {
    /// Perimeter clip walls enclosing the inset playable XY rectangle (no server countdown).
    #[default]
    ClipWall,
    /// Soft return-to-battlefield countdown enforced by the server (with optional outer safety
    /// clip walls).
    OutOfBounds,
    /// Combined soft out-of-bounds countdown at the inset boundary and hard outer clip walls.
    Both,
}

impl WorldBoundsMode {
    /// Parse a `worldspawn.egw_bounds_mode` string value.
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "clip_wall" => Some(Self::ClipWall),
            "out_of_bounds" => Some(Self::OutOfBounds),
            "both" => Some(Self::Both),
            _ => None,
        }
    }

    /// Returns `true` when the server should run out-of-bounds countdown warnings and lethal
    /// enforcement.
    #[inline]
    #[must_use]
    pub const fn enforces_out_of_bounds(self) -> bool {
        matches!(self, Self::OutOfBounds | Self::Both)
    }

    /// Canonical lowercase identifier written to `worldspawn.egw_bounds_mode`.
    #[inline]
    #[must_use]
    pub const fn as_worldspawn_str(self) -> &'static str {
        match self {
            Self::ClipWall => "clip_wall",
            Self::OutOfBounds => "out_of_bounds",
            Self::Both => "both",
        }
    }
}

const fn default_skybox_3d_version() -> u32 {
    EGW_SKYBOX_3D_FORMAT_VERSION
}

const fn default_skybox_3d_scale() -> f32 {
    DEFAULT_EGW_SKYBOX_3D_SCALE
}

/// Optional linear atmospheric haze inside a scaled 3D skybox vista camera.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct EgwSkybox3dFog {
    /// Linear or sRGB haze colour in `0.0..=1.0` per channel.
    pub color: [f32; 3],
    /// Fog start distance in miniature vista Quake units (`>= 0.0`).
    pub near: f32,
    /// Fog end distance in miniature vista Quake units (`> near`).
    pub far: f32,
}

/// Render-only scaled 3D skybox vista companion stored beside the manifest as
/// `maps/<name>.egwsky` (TOML).
///
/// Mirrors the render-only [`EgwSurfaceTable`] (`maps/<name>.egwsurf`) convention: servers never
/// need it, and classic W:ET `props_skyportal` / `CS_SKYBOXORG` maps stay unaffected.
///
/// Scalar and array fields precede the optional `fog` table so TOML serialization stays valid.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EgwSkybox3d {
    /// Format version (must equal [`EGW_SKYBOX_3D_FORMAT_VERSION`]).
    #[serde(default = "default_skybox_3d_version")]
    pub version: u32,
    /// VFS path to a visual-only `.glb` miniature vista mesh, or empty for brush-only sky rooms.
    #[serde(default)]
    pub model: String,
    /// Camera parallax ratio (`0.0..=1.0`; `0.0` = rotation-only, `0.0625` = 1:16).
    #[serde(default = "default_skybox_3d_scale")]
    pub scale: f32,
    /// Reference center in playable Z-up world space (`[x, y, z]`).
    #[serde(default)]
    pub world_origin: [f32; 3],
    /// Corresponding center in miniature Z-up vista space (`[x, y, z]`).
    #[serde(default)]
    pub portal_origin: [f32; 3],
    /// Optional Euler orientation offset `[pitch, yaw, roll]` in ET degrees.
    #[serde(default)]
    pub rotation_deg: [f32; 3],
    /// Optional miniature near clip plane override (`> 0.0`).
    #[serde(default)]
    pub clip_near: Option<f32>,
    /// Optional miniature far clip plane override (`> clip_near`).
    #[serde(default)]
    pub clip_far: Option<f32>,
    /// Optional linear atmospheric haze blending the playable horizon into the vista.
    #[serde(default)]
    pub fog: Option<EgwSkybox3dFog>,
}

impl Default for EgwSkybox3d {
    fn default() -> Self {
        Self {
            version: EGW_SKYBOX_3D_FORMAT_VERSION,
            model: String::new(),
            scale: DEFAULT_EGW_SKYBOX_3D_SCALE,
            world_origin: [0.0; 3],
            portal_origin: [0.0; 3],
            rotation_deg: [0.0; 3],
            clip_near: None,
            clip_far: None,
            fog: None,
        }
    }
}

impl EgwSkybox3d {
    /// VFS path of the scaled 3D skybox companion for `map_name` (`maps/<name>.egwsky`).
    #[must_use]
    pub fn vfs_path(map_name: &str) -> String {
        companion_vfs_path(map_name, ".egwsky")
    }

    /// Parse and strictly validate a `.egwsky` companion from TOML text.
    pub fn parse(text: &str) -> Result<Self, EgwError> {
        if text.len() > MAX_EGW_SKYBOX_3D_BYTES {
            return Err(EgwError::TooLarge);
        }
        let skybox: Self = toml::from_str(text).map_err(|err| EgwError::Parse(err.to_string()))?;
        skybox.validate()?;
        Ok(skybox)
    }

    /// Serialize to pretty TOML.
    pub fn to_toml_string(&self) -> Result<String, EgwError> {
        toml::to_string_pretty(self).map_err(|err| EgwError::Parse(err.to_string()))
    }

    /// Load the `.egwsky` companion of `map_name` from `vfs`: `None` when absent, `Some(Err)`
    /// when present but invalid.
    pub fn load_from_vfs(vfs: &Vfs, map_name: &str) -> Option<Result<Self, EgwError>> {
        load_toml_companion_from_vfs(
            vfs,
            &Self::vfs_path(map_name),
            MAX_EGW_SKYBOX_3D_BYTES,
            Self::parse,
        )
    }

    /// Validate version, parallax scale, bounds, optional `.glb` model path, fog, and clip planes.
    pub fn validate(&self) -> Result<(), EgwError> {
        if self.version != EGW_SKYBOX_3D_FORMAT_VERSION {
            return Err(EgwError::UnsupportedVersion);
        }
        let model = self.model.trim();
        if !model.is_empty() {
            validate_vfs_path("skybox_3d.model", model)?;
            let is_glb = model.len() >= 4
                && model.as_bytes()[model.len() - 4..].eq_ignore_ascii_case(b".glb");
            if !is_glb {
                return Err(EgwError::Parse(format!(
                    "skybox_3d.model '{model}' must reference a .glb asset"
                )));
            }
        }
        if !self.scale.is_finite() || !(0.0..=1.0).contains(&self.scale) {
            return Err(EgwError::OutOfBounds(format!(
                "skybox_3d.scale must be finite in 0.0..=1.0, got {}",
                self.scale
            )));
        }
        validate_vec3_bound("skybox_3d.world_origin", self.world_origin)?;
        validate_vec3_bound("skybox_3d.portal_origin", self.portal_origin)?;
        validate_vec3_finite("skybox_3d.rotation_deg", self.rotation_deg)?;
        if let Some(near) = self.clip_near
            && (!near.is_finite() || near <= 0.0)
        {
            return Err(EgwError::OutOfBounds(format!(
                "skybox_3d.clip_near must be finite and > 0.0, got {near}"
            )));
        }
        if let Some(far) = self.clip_far {
            let min_far = self.clip_near.unwrap_or(0.0);
            if !far.is_finite() || far <= min_far {
                return Err(EgwError::OutOfBounds(format!(
                    "skybox_3d.clip_far must be finite and > clip_near ({min_far}), got {far}"
                )));
            }
        }
        if let Some(fog) = self.fog {
            if !fog
                .color
                .iter()
                .all(|&c| c.is_finite() && (0.0..=1.0).contains(&c))
            {
                return Err(EgwError::OutOfBounds(
                    "skybox_3d.fog.color channels must be finite in 0.0..=1.0".to_owned(),
                ));
            }
            if !fog.near.is_finite() || fog.near < 0.0 {
                return Err(EgwError::OutOfBounds(format!(
                    "skybox_3d.fog.near must be finite and >= 0.0, got {}",
                    fog.near
                )));
            }
            if !fog.far.is_finite() || fog.far <= fog.near {
                return Err(EgwError::OutOfBounds(format!(
                    "skybox_3d.fog.far ({}) must be finite and > fog.near ({})",
                    fog.far, fog.near
                )));
            }
        }
        Ok(())
    }
}

fn companion_vfs_path(map_name: &str, ext: &str) -> String {
    let egw = resolve_egw_vfs_path(map_name);
    let stem = egw.strip_suffix(".egw").unwrap_or(&egw);
    format!("{stem}{ext}")
}

fn load_toml_companion_from_vfs<T>(
    vfs: &Vfs,
    path: &str,
    max_bytes: usize,
    parse: fn(&str) -> Result<T, EgwError>,
) -> Option<Result<T, EgwError>> {
    if !vfs.exists(path) {
        return None;
    }
    Some(
        vfs.read_bytes(path)
            .map_err(|err| EgwError::Parse(format!("failed to read '{path}': {err}")))
            .and_then(|bytes| {
                if bytes.len() > max_bytes {
                    return Err(EgwError::TooLarge);
                }
                let text = std::str::from_utf8(&bytes)
                    .map_err(|err| EgwError::Parse(format!("'{path}' is not UTF-8: {err}")))?;
                parse(text)
            }),
    )
}
