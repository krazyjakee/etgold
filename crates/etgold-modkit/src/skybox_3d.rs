//! Scaled 3D skybox vista authoring schema, TrenchBroom `sky_camera` entity extraction, and
//! visual-only `.glb` packaging validation for `.egw` world packs (#147).
//!
//! Pure Rust (Bevy-free), native id Tech 3 right-handed **Z-up** coordinates. Miniature 3D vistas
//! are strictly visual-only and are never compiled into `CollisionWorld` brushes or heightfields.

use std::fs::File;
use std::io::Read;
use std::path::{Component, Path, PathBuf};

use etgold_bsp::BspEntity;
use serde::{Deserialize, Serialize};

use crate::{ModkitError, SOURCE_DIR};

/// Minimum allowed 3D skybox parallax scale (`0.0` = classic rotation-only).
pub const MIN_SKYBOX_3D_SCALE: f32 = 0.0;
/// Maximum allowed 3D skybox parallax scale (`1.0` = 1:1 world scale).
pub const MAX_SKYBOX_3D_SCALE: f32 = 1.0;
/// Default 3D skybox parallax scale (`0.0625` = 1:16, Source Engine `sky_camera` default).
pub const DEFAULT_SKYBOX_3D_SCALE: f32 = 0.0625;
/// Default miniature near clip plane in Quake units.
pub const DEFAULT_SKYBOX_3D_CLIP_NEAR: f32 = 1.0;
/// Default miniature far clip plane in Quake units.
pub const DEFAULT_SKYBOX_3D_CLIP_FAR: f32 = 16_384.0;
/// Binary glTF 2.0 (`.glb`) 4-byte magic header (`"glTF"`).
const GLB_MAGIC: [u8; 4] = *b"glTF";

/// Optional linear atmospheric haze inside the miniature 3D skybox vista camera.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EgwSkybox3dFog {
    /// Linear or sRGB haze colour in `0.0..=1.0` per channel.
    pub color: [f32; 3],
    /// Fog start distance in miniature vista Quake units (`>= 0.0`).
    pub near: f32,
    /// Fog end distance in miniature vista Quake units (`> near`).
    pub far: f32,
}

/// Serialized `.egw` manifest configuration for a scaled 3D skybox vista (#147).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EgwSkybox3d {
    /// VFS path to a visual-only `.glb` miniature vista mesh (e.g.
    /// `"models/iron_valley/vista_mountains.glb"`), or empty for a brush-only `sky_camera` room.
    #[serde(default)]
    pub model: String,
    /// Camera parallax ratio (`0.0..=1.0`; `0.0` = rotation-only, `0.0625` = 1:16,
    /// `0.015625` = 1:64).
    #[serde(default = "default_skybox_3d_scale")]
    pub scale: f32,
    /// Reference center in playable ET Z-up world space (`[x, y, z]`).
    #[serde(default)]
    pub world_origin: [f32; 3],
    /// Corresponding center in the miniature vista scene (`[x, y, z]`).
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

impl EgwSkybox3d {
    /// Convert into the shared `etgold_bsp` `.egwsky` companion descriptor (#147).
    #[must_use]
    pub fn to_bsp_companion(&self) -> etgold_bsp::egw::EgwSkybox3d {
        etgold_bsp::egw::EgwSkybox3d {
            version: etgold_bsp::egw::EGW_SKYBOX_3D_FORMAT_VERSION,
            model: self.model.clone(),
            scale: self.scale,
            world_origin: self.world_origin,
            portal_origin: self.portal_origin,
            rotation_deg: self.rotation_deg,
            clip_near: self.clip_near,
            clip_far: self.clip_far,
            fog: self.fog.map(|f| etgold_bsp::egw::EgwSkybox3dFog {
                color: f.color,
                near: f.near,
                far: f.far,
            }),
        }
    }
}

const fn default_skybox_3d_scale() -> f32 {
    DEFAULT_SKYBOX_3D_SCALE
}

/// `[world.skybox_3d]` table in `pack.toml` (#147).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorldSkybox3dConfig {
    /// Relative VFS path to the `.glb` miniature vista mesh under `src/` (e.g.
    /// `"models/my_map/vista_mountains.glb"`).
    pub model: String,
    /// Optional camera parallax ratio (`0.0..=1.0`; defaults to `0.0625` = 1:16).
    #[serde(default)]
    pub scale: Option<f32>,
    /// Reference center in playable world space (ET Z-up, default `[0, 0, 0]`).
    #[serde(default)]
    pub world_origin: [f32; 3],
    /// Corresponding center in miniature vista space (ET Z-up, default `[0, 0, 0]`).
    #[serde(default)]
    pub portal_origin: [f32; 3],
    /// Optional Euler orientation offset `[pitch, yaw, roll]` in degrees.
    #[serde(default)]
    pub rotation_deg: [f32; 3],
    /// Optional linear atmospheric haze in miniature vista units.
    #[serde(default)]
    pub fog: Option<EgwSkybox3dFog>,
    /// Optional miniature near clip plane override.
    #[serde(default)]
    pub clip_near: Option<f32>,
    /// Optional miniature far clip plane override.
    #[serde(default)]
    pub clip_far: Option<f32>,
}

/// Parsed TrenchBroom `sky_camera` PointClass entity in native ET Z-up space (#147).
#[derive(Debug, Clone, PartialEq)]
pub struct SkyCameraEntity {
    /// Optional visual-only `.glb` VFS path authored on the entity's `model` key.
    pub model: Option<String>,
    /// Portal origin in ET Z-up Quake units.
    pub portal_origin: [f32; 3],
    /// Normalized parallax scale (`0.0..=1.0`).
    pub scale: f32,
    /// Euler orientation offset `[pitch, yaw, roll]` in degrees.
    pub rotation_deg: [f32; 3],
    /// Optional linear vista fog.
    pub fog: Option<EgwSkybox3dFog>,
    /// Optional near clip plane override.
    pub clip_near: Option<f32>,
    /// Optional far clip plane override.
    pub clip_far: Option<f32>,
}

/// Validated visual-only `.glb` skybox vista package descriptor ready to pack into a `.pk3`.
#[derive(Debug, Clone, PartialEq)]
pub struct PackagedSkybox3dAsset {
    /// Validated manifest block to embed in `EgwManifest::skybox_3d`.
    pub manifest_entry: EgwSkybox3d,
    /// Resolved source file path on disk (`pack_dir/src/<model>` or `pack_dir/<model>`).
    pub source_path: PathBuf,
    /// Normalized VFS path inside the `.pk3`.
    pub vfs_model_path: String,
    /// Always `true`: 3D skybox vistas are strictly visual-only and never emit `CollisionWorld`
    /// brushes.
    pub visual_only: bool,
}

/// Validate a `[world.skybox_3d]` manifest entry and convert it into an [`EgwSkybox3d`].
pub fn validate_skybox_3d(
    cfg: &WorldSkybox3dConfig,
    manifest_path: &Path,
) -> Result<EgwSkybox3d, ModkitError> {
    let model = validate_vista_model_path(&cfg.model, manifest_path)?;
    let scale = cfg.scale.unwrap_or(DEFAULT_SKYBOX_3D_SCALE);
    if !scale.is_finite() || !(MIN_SKYBOX_3D_SCALE..=MAX_SKYBOX_3D_SCALE).contains(&scale) {
        return Err(manifest_err(
            manifest_path,
            format!(
                "[world.skybox_3d].scale must be finite in \
                 {MIN_SKYBOX_3D_SCALE}..={MAX_SKYBOX_3D_SCALE}, got {scale}"
            ),
        ));
    }
    validate_vec3_finite(
        cfg.world_origin,
        "[world.skybox_3d].world_origin",
        manifest_path,
    )?;
    validate_vec3_finite(
        cfg.portal_origin,
        "[world.skybox_3d].portal_origin",
        manifest_path,
    )?;
    validate_vec3_finite(
        cfg.rotation_deg,
        "[world.skybox_3d].rotation_deg",
        manifest_path,
    )?;
    if let Some(fog) = cfg.fog {
        validate_skybox_fog(fog, manifest_path)?;
    }
    validate_clip_planes(cfg.clip_near, cfg.clip_far, manifest_path)?;

    Ok(EgwSkybox3d {
        model,
        scale,
        world_origin: cfg.world_origin,
        portal_origin: cfg.portal_origin,
        rotation_deg: cfg.rotation_deg,
        fog: cfg.fog,
        clip_near: cfg.clip_near,
        clip_far: cfg.clip_far,
    })
}

/// Extract a TrenchBroom `sky_camera` entity from parsed BSP/map entities (#147).
///
/// Accepts `scale` either as a direct parallax fraction (`0.0..=1.0`, e.g. `0.0625`) or as a
/// Source-style integer divisor (`> 1.0`, e.g. `16` -> `1/16`, `64` -> `1/64`).
#[must_use]
pub fn extract_sky_camera_entity(entities: &[BspEntity]) -> Option<SkyCameraEntity> {
    let ent = entities.iter().find(|e| {
        e.classname()
            .is_some_and(|c| c.eq_ignore_ascii_case("sky_camera"))
    })?;
    let origin = ent.origin()?;
    if !origin.is_finite() {
        return None;
    }

    let raw_scale = ent
        .get_f32("scale")
        .filter(|v| v.is_finite())
        .unwrap_or(DEFAULT_SKYBOX_3D_SCALE);
    let scale = if raw_scale > 1.0 {
        (1.0 / raw_scale).clamp(MIN_SKYBOX_3D_SCALE, MAX_SKYBOX_3D_SCALE)
    } else {
        raw_scale.clamp(MIN_SKYBOX_3D_SCALE, MAX_SKYBOX_3D_SCALE)
    };

    let rotation_deg = ent
        .angles()
        .filter(|a| a.is_finite())
        .map_or([0.0; 3], |a| [a.x, a.y, a.z]);

    let model = ent
        .get("model")
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);

    let fog = parse_entity_fog(ent);
    let clip_near = ent
        .get_f32("clip_near")
        .filter(|&v| v.is_finite() && v > 0.0);
    let effective_near = clip_near.unwrap_or(DEFAULT_SKYBOX_3D_CLIP_NEAR);
    let clip_far = ent
        .get_f32("clip_far")
        .filter(|&v| v.is_finite() && v > effective_near);

    Some(SkyCameraEntity {
        model,
        portal_origin: [origin.x, origin.y, origin.z],
        scale,
        rotation_deg,
        fog,
        clip_near,
        clip_far,
    })
}

/// Merge an optional `[world.skybox_3d]` config with an optional map `sky_camera` entity (#147).
///
/// Explicit `pack.toml` settings take precedence; unset `portal_origin` / `fog` / clip overrides
/// inherit cleanly from a placed TrenchBroom `sky_camera` entity.
pub fn merge_skybox_3d_with_entity(
    config: Option<&WorldSkybox3dConfig>,
    entities: &[BspEntity],
    manifest_path: &Path,
) -> Result<Option<EgwSkybox3d>, ModkitError> {
    let entity = extract_sky_camera_entity(entities);
    match (config, entity) {
        (Some(cfg), Some(ent)) => {
            let mut merged = validate_skybox_3d(cfg, manifest_path)?;
            if merged.portal_origin == [0.0, 0.0, 0.0] {
                merged.portal_origin = ent.portal_origin;
            }
            if merged.fog.is_none() {
                merged.fog = ent.fog;
            }
            if merged.clip_near.is_none() {
                merged.clip_near = ent.clip_near;
            }
            if merged.clip_far.is_none() {
                merged.clip_far = ent.clip_far;
            }
            validate_clip_planes(merged.clip_near, merged.clip_far, manifest_path)?;
            Ok(Some(merged))
        }
        (Some(cfg), None) => validate_skybox_3d(cfg, manifest_path).map(Some),
        (None, Some(ent)) => {
            let model = match ent.model {
                Some(ref path) => validate_vista_model_path(path, manifest_path)?,
                None => String::new(),
            };
            Ok(Some(EgwSkybox3d {
                model,
                scale: ent.scale,
                world_origin: [0.0, 0.0, 0.0],
                portal_origin: ent.portal_origin,
                rotation_deg: ent.rotation_deg,
                fog: ent.fog,
                clip_near: ent.clip_near,
                clip_far: ent.clip_far,
            }))
        }
        (None, None) => Ok(None),
    }
}

/// Verify that a validated [`EgwSkybox3d`]'s `.glb` miniature vista file exists in `pack_dir`,
/// starts with a valid binary glTF 2.0 header (`"glTF"`), and return a visual-only packaging
/// descriptor (never emitting `CollisionWorld` brushes).
pub fn validate_vista_glb_package(
    pack_dir: &Path,
    skybox: &EgwSkybox3d,
) -> Result<PackagedSkybox3dAsset, ModkitError> {
    let manifest_path = pack_dir.join("pack.toml");
    let vfs_model_path = validate_vista_model_path(&skybox.model, &manifest_path)?;
    let src_candidate = pack_dir.join(SOURCE_DIR).join(&vfs_model_path);
    let direct_candidate = pack_dir.join(&vfs_model_path);
    let source_path = if src_candidate.is_file() {
        src_candidate
    } else if direct_candidate.is_file() {
        direct_candidate
    } else {
        return Err(ModkitError::Content(format!(
            "3D skybox vista model '{vfs_model_path}' not found under {} or {}",
            src_candidate.display(),
            direct_candidate.display()
        )));
    };

    let mut file = File::open(&source_path).map_err(|source| ModkitError::Io {
        path: source_path.clone(),
        source,
    })?;
    let mut header = [0u8; 4];
    file.read_exact(&mut header)
        .map_err(|source| ModkitError::Io {
            path: source_path.clone(),
            source,
        })?;
    if header != GLB_MAGIC {
        return Err(ModkitError::Content(format!(
            "3D skybox vista '{}' is not a valid binary glTF (.glb) file (bad magic header)",
            source_path.display()
        )));
    }

    Ok(PackagedSkybox3dAsset {
        manifest_entry: skybox.clone(),
        source_path,
        vfs_model_path,
        visual_only: true,
    })
}

fn validate_vista_model_path(raw: &str, manifest_path: &Path) -> Result<String, ModkitError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(manifest_err(
            manifest_path,
            "[world.skybox_3d].model must not be empty".to_owned(),
        ));
    }
    if trimmed.contains('\\') || trimmed.starts_with('/') {
        return Err(manifest_err(
            manifest_path,
            format!(
                "[world.skybox_3d].model '{trimmed}' must be a forward-slash relative VFS path"
            ),
        ));
    }
    let path = Path::new(trimmed);
    for comp in path.components() {
        if !matches!(comp, Component::Normal(_)) {
            return Err(manifest_err(
                manifest_path,
                format!("[world.skybox_3d].model '{trimmed}' must not contain path traversal"),
            ));
        }
    }
    let ext_ok = path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("glb"));
    if !ext_ok {
        return Err(manifest_err(
            manifest_path,
            format!("[world.skybox_3d].model '{trimmed}' must reference a .glb asset"),
        ));
    }
    Ok(trimmed.to_owned())
}

fn validate_vec3_finite(v: [f32; 3], field: &str, manifest_path: &Path) -> Result<(), ModkitError> {
    if v.iter().all(|c| c.is_finite()) {
        Ok(())
    } else {
        Err(manifest_err(
            manifest_path,
            format!("{field} must contain only finite coordinates"),
        ))
    }
}

fn validate_skybox_fog(fog: EgwSkybox3dFog, manifest_path: &Path) -> Result<(), ModkitError> {
    if !fog
        .color
        .iter()
        .all(|&c| c.is_finite() && (0.0..=1.0).contains(&c))
    {
        return Err(manifest_err(
            manifest_path,
            "[world.skybox_3d].fog.color channels must be finite in 0.0..=1.0".to_owned(),
        ));
    }
    if !fog.near.is_finite() || fog.near < 0.0 {
        return Err(manifest_err(
            manifest_path,
            "[world.skybox_3d].fog.near must be finite and >= 0.0".to_owned(),
        ));
    }
    if !fog.far.is_finite() || fog.far <= fog.near {
        return Err(manifest_err(
            manifest_path,
            "[world.skybox_3d].fog.far must be finite and > fog.near".to_owned(),
        ));
    }
    Ok(())
}

fn validate_clip_planes(
    clip_near: Option<f32>,
    clip_far: Option<f32>,
    manifest_path: &Path,
) -> Result<(), ModkitError> {
    if let Some(near) = clip_near
        && (!near.is_finite() || near <= 0.0)
    {
        return Err(manifest_err(
            manifest_path,
            format!("[world.skybox_3d].clip_near must be finite and > 0.0, got {near}"),
        ));
    }
    if let Some(far) = clip_far {
        let min_far = clip_near.unwrap_or(0.0);
        if !far.is_finite() || far <= min_far {
            return Err(manifest_err(
                manifest_path,
                format!(
                    "[world.skybox_3d].clip_far must be finite and > clip_near ({min_far}), \
                     got {far}"
                ),
            ));
        }
    }
    Ok(())
}

fn parse_entity_fog(ent: &BspEntity) -> Option<EgwSkybox3dFog> {
    let raw_color = ent
        .get_vec3("fog_color")
        .or_else(|| ent.get_vec3("fogcolor"))
        .filter(|c| c.is_finite())?;
    let scale = if raw_color.max_element() > 1.0 {
        1.0 / 255.0
    } else {
        1.0
    };
    let color = [
        (raw_color.x * scale).clamp(0.0, 1.0),
        (raw_color.y * scale).clamp(0.0, 1.0),
        (raw_color.z * scale).clamp(0.0, 1.0),
    ];
    let near = ent
        .get_f32("fog_near")
        .or_else(|| ent.get_f32("fognear"))
        .filter(|&v| v.is_finite() && v >= 0.0)
        .unwrap_or(0.0);
    let far = ent
        .get_f32("fog_far")
        .or_else(|| ent.get_f32("fogfar"))
        .filter(|&v| v.is_finite() && v > near)?;
    Some(EgwSkybox3dFog { color, near, far })
}

fn manifest_err(path: &Path, message: String) -> ModkitError {
    ModkitError::Manifest {
        path: path.to_path_buf(),
        message,
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::fs;
    use std::time::{SystemTime, UNIX_EPOCH};

    use super::*;

    fn mk_entity(pairs: &[(&str, &str)]) -> BspEntity {
        let mut properties = HashMap::new();
        for &(k, v) in pairs {
            properties.insert(k.to_owned(), v.to_owned());
        }
        BspEntity { properties }
    }

    #[test]
    fn toml_roundtrip_and_valid_skybox_3d_config() {
        let raw = r#"
model = "models/iron_valley/vista_mountains.glb"
scale = 0.0625
world_origin = [1024.0, -512.0, 0.0]
portal_origin = [0.0, 0.0, 64.0]
rotation_deg = [0.0, 90.0, 0.0]
clip_near = 0.5
clip_far = 8192.0

[fog]
color = [0.55, 0.62, 0.70]
near = 400.0
far = 4800.0
"#;
        let cfg: WorldSkybox3dConfig = toml::from_str(raw).expect("parse WorldSkybox3dConfig");
        let validated =
            validate_skybox_3d(&cfg, Path::new("pack.toml")).expect("valid skybox_3d config");
        assert_eq!(validated.model, "models/iron_valley/vista_mountains.glb");
        assert!((validated.scale - 0.0625).abs() < 1e-6);
        assert_eq!(validated.world_origin, [1024.0, -512.0, 0.0]);
        assert_eq!(validated.portal_origin, [0.0, 0.0, 64.0]);
        assert_eq!(validated.rotation_deg, [0.0, 90.0, 0.0]);
        assert_eq!(validated.clip_near, Some(0.5));
        assert_eq!(validated.clip_far, Some(8192.0));
        assert!(validated.fog.is_some());

        let encoded = toml::to_string(&validated).expect("serialize EgwSkybox3d");
        let decoded: EgwSkybox3d = toml::from_str(&encoded).expect("roundtrip EgwSkybox3d");
        assert_eq!(decoded, validated);
    }

    #[test]
    fn extracts_sky_camera_entity_with_fraction_and_divisor_scales_and_fog() {
        // Source-style integer divisor (`scale = 16` -> `1/16 = 0.0625`) + 0..255 fog color.
        let ents = vec![
            mk_entity(&[("classname", "worldspawn")]),
            mk_entity(&[
                ("classname", "sky_camera"),
                ("origin", "128 -256 64"),
                ("scale", "16"),
                ("angles", "0 45 0"),
                ("fog_color", "128 153 204"),
                ("fog_near", "200"),
                ("fog_far", "2400"),
                ("clip_near", "0.5"),
                ("clip_far", "12000"),
            ]),
        ];
        let cam = extract_sky_camera_entity(&ents).expect("extract sky_camera");
        assert_eq!(cam.portal_origin, [128.0, -256.0, 64.0]);
        assert!((cam.scale - 0.0625).abs() < 1e-6);
        assert_eq!(cam.rotation_deg, [0.0, 45.0, 0.0]);
        assert_eq!(cam.clip_near, Some(0.5));
        assert_eq!(cam.clip_far, Some(12_000.0));
        let fog = cam.fog.expect("parsed fog");
        assert!((fog.color[0] - 128.0 / 255.0).abs() < 1e-4);
        assert_eq!(fog.near, 200.0);
        assert_eq!(fog.far, 2400.0);

        // Direct fraction (`scale = 0.015625` = 1:64).
        let ents64 = vec![mk_entity(&[
            ("classname", "sky_camera"),
            ("origin", "0 0 0"),
            ("scale", "0.015625"),
        ])];
        let cam64 = extract_sky_camera_entity(&ents64).expect("extract 1:64");
        assert!((cam64.scale - 0.015_625).abs() < 1e-6);
    }

    #[test]
    fn rejects_invalid_scale_non_glb_and_inverted_fog_or_clip_planes() {
        let base = WorldSkybox3dConfig {
            model: "models/map/vista.glb".to_owned(),
            scale: Some(0.0625),
            world_origin: [0.0; 3],
            portal_origin: [0.0; 3],
            rotation_deg: [0.0; 3],
            fog: None,
            clip_near: None,
            clip_far: None,
        };
        let manifest = Path::new("pack.toml");

        let mut bad_scale = base.clone();
        bad_scale.scale = Some(2.5);
        assert!(validate_skybox_3d(&bad_scale, manifest).is_err());

        let mut bad_ext = base.clone();
        bad_ext.model = "models/map/vista.md3".to_owned();
        assert!(validate_skybox_3d(&bad_ext, manifest).is_err());

        let mut traversal = base.clone();
        traversal.model = "../outside/vista.glb".to_owned();
        assert!(validate_skybox_3d(&traversal, manifest).is_err());

        let mut bad_fog = base.clone();
        bad_fog.fog = Some(EgwSkybox3dFog {
            color: [0.5, 0.5, 0.5],
            near: 1000.0,
            far: 500.0,
        });
        assert!(validate_skybox_3d(&bad_fog, manifest).is_err());

        let mut bad_clip = base;
        bad_clip.clip_near = Some(100.0);
        bad_clip.clip_far = Some(50.0);
        assert!(validate_skybox_3d(&bad_clip, manifest).is_err());
    }

    #[test]
    fn validates_visual_only_vista_glb_package_and_rejects_bad_magic() {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("etgold_skybox_3d_test_{nonce}"));
        let glb_rel = "models/test/vista.glb";
        let glb_path = dir.join(SOURCE_DIR).join(glb_rel);
        fs::create_dir_all(glb_path.parent().unwrap()).unwrap();
        fs::write(&glb_path, b"glTF\x02\x00\x00\x00\x0c\x00\x00\x00").unwrap();

        let skybox = EgwSkybox3d {
            model: glb_rel.to_owned(),
            scale: 0.0625,
            world_origin: [0.0; 3],
            portal_origin: [0.0; 3],
            rotation_deg: [0.0; 3],
            fog: None,
            clip_near: Some(1.0),
            clip_far: Some(16_384.0),
        };
        let pkg = validate_vista_glb_package(&dir, &skybox).expect("valid glb package");
        assert!(pkg.visual_only);
        assert_eq!(pkg.vfs_model_path, glb_rel);

        // Corrupt magic header is rejected.
        fs::write(&glb_path, b"NOPE\x00\x00\x00\x00").unwrap();
        assert!(validate_vista_glb_package(&dir, &skybox).is_err());

        let _ = fs::remove_dir_all(&dir);
    }
}
