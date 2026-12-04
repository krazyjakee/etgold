//! GLB scene to static MD3 conversion for one `[[model]]` entry.
//!
//! Transform order (all in id Tech 3 axes, game units):
//! 1. glTF `+Y` up to id Tech 3 `+Z` up: `(x, y, z) -> (x, -z, y)` ([`gltf_to_id_tech`]);
//! 2. yaw so the manifest's `face` axis points along `+X` (id Tech 3 forward);
//! 3. extra yaw of `rotate_z_deg`;
//! 4. scale about the origin: `fit_width` / `fit_height` measured on the rotated bounds;
//! 5. translate by `offset`.
//!
//! Primitives sharing a material are merged into one MD3 surface; each surface gets its own
//! shader and texture. Triangle winding is reversed (glTF is counter-clockwise, id Tech 3
//! models are clockwise).
//!
//! [`gltf_to_id_tech`]: etgold_models::gltf_to_id_tech

use std::collections::BTreeMap;

use etgold_models::{
    GlbAlphaMode, GlbMaterial, GlbScene, Md3Limits, Md3StaticModel, Md3StaticSurface, Md3StaticTag,
    TagPose,
};
use glam::{Mat3, Vec3};

use crate::manifest::{ModelEntry, TextureFormat};
use crate::texture;

/// A converted model: MD3 bytes plus the textures and shader text its surfaces need.
#[derive(Debug, Clone)]
pub struct ConvertedModel {
    /// MD3 file contents.
    pub md3: Vec<u8>,
    /// `(pk3 path, bytes)` of each surface texture.
    pub textures: Vec<(String, Vec<u8>)>,
    /// Shader script entries, one per surface.
    pub shaders: Vec<String>,
    /// Human-readable summary.
    pub summary: String,
}

/// Converts `scene` (as read from the GLB, still in glTF axes) according to `entry`.
pub fn convert(
    mut scene: GlbScene,
    entry: &ModelEntry,
    limits: &Md3Limits,
) -> Result<ConvertedModel, String> {
    scene.convert_to_id_tech_axes();

    // Steps 2-3: yaw.
    let yaw = entry.face.yaw_to_forward() + entry.rotate_z_deg.to_radians();
    let rotation = Mat3::from_rotation_z(yaw);
    for prim in &mut scene.primitives {
        for p in &mut prim.positions {
            *p = rotation * *p;
        }
        for n in &mut prim.normals {
            *n = rotation * *n;
        }
    }
    for tag in &mut scene.tags {
        tag.origin = rotation * tag.origin;
        tag.axis = rotation * tag.axis;
    }

    // Step 4: fit.
    let (lo, hi) = scene.bounds().ok_or("model has no vertices")?;
    let size = hi - lo;
    let width = size.x.max(size.y);
    let fit = |target: Option<f32>, extent: f32, what: &str| -> Result<Option<f32>, String> {
        match target {
            None => Ok(None),
            Some(_) if extent <= f32::EPSILON => Err(format!("model has zero {what}")),
            Some(t) => Ok(Some(t / extent)),
        }
    };
    let sw = fit(entry.fit_width, width, "width")?;
    let sh = fit(entry.fit_height, size.z, "height")?;
    let scale = match (sw, sh) {
        (Some(w), Some(h)) => Vec3::new(w, w, h),
        (Some(s), None) | (None, Some(s)) => Vec3::splat(s),
        (None, None) => Vec3::ONE,
    };
    let offset = Vec3::from(entry.offset);
    let normal_scale = scale.recip();
    for prim in &mut scene.primitives {
        for p in &mut prim.positions {
            *p = *p * scale + offset;
        }
        for n in &mut prim.normals {
            *n = (*n * normal_scale).normalize_or(Vec3::Z);
        }
    }
    let tags = scene
        .tags
        .iter()
        .map(|tag| Md3StaticTag {
            name: tag.name.clone(),
            pose: TagPose {
                origin: tag.origin * scale + offset,
                axis: tag.axis,
            },
        })
        .collect();

    // Group primitives by material into surfaces.
    let mut groups: BTreeMap<Option<usize>, Vec<usize>> = BTreeMap::new();
    for (i, prim) in scene.primitives.iter().enumerate() {
        groups.entry(prim.material).or_default().push(i);
    }
    let single = groups.len() == 1;
    if (entry.surface_name.is_some() || !entry.skin_shaders.is_empty()) && !single {
        return Err(format!(
            "surface_name / skin_shaders need a single-surface model (one glTF material), \
             found {}",
            groups.len()
        ));
    }
    let mut surfaces = Vec::new();
    let mut textures = Vec::new();
    let mut shaders = Vec::new();
    let mut used_names: Vec<String> = Vec::new();
    for (material, prims) in &groups {
        let mat = material.map(|m| &scene.materials[m]);
        let first = &scene.primitives[prims[0]];
        let base = mat
            .and_then(|m| m.name.as_deref())
            .or(first.mesh_name.as_deref())
            .or(first.node_name.as_deref())
            .unwrap_or("surface");
        let name = unique_surface_name(
            entry.surface_name.as_deref().unwrap_or(base),
            &mut used_names,
        );
        let shader = if single {
            entry.shader_prefix.clone()
        } else {
            format!("{}_{name}", entry.shader_prefix)
        };

        let mut positions = Vec::new();
        let mut normals = Vec::new();
        let mut uvs = Vec::new();
        let mut triangles = Vec::new();
        for &pi in prims {
            let prim = &scene.primitives[pi];
            let base_index = u32::try_from(positions.len()).map_err(|_| "too many vertices")?;
            positions.extend_from_slice(&prim.positions);
            normals.extend_from_slice(&prim.normals);
            uvs.extend(prim.uvs.iter().map(|uv| uv.to_array()));
            // Counter-clockwise (glTF) to clockwise (id Tech 3).
            triangles.extend(
                prim.indices
                    .as_chunks::<3>()
                    .0
                    .iter()
                    .map(|t| [base_index + t[0], base_index + t[2], base_index + t[1]]),
            );
        }

        let image_path = format!("{shader}.{}", entry.texture_format.extension());
        if image_path.len() >= etgold_models::MAX_QPATH {
            return Err(format!(
                "texture path '{image_path}' is longer than 63 bytes"
            ));
        }
        let (image, has_alpha) = surface_texture(&scene, mat, entry.texture_format)
            .map_err(|e| format!("surface '{name}': {e}"))?;
        textures.push((image_path.clone(), image));
        shaders.push(shader_text(&shader, &image_path, mat, has_alpha));
        for skin_shader in &entry.skin_shaders {
            shaders.push(shader_text(skin_shader, &image_path, mat, has_alpha));
        }
        let surface = Md3StaticSurface {
            name,
            shader,
            positions,
            normals,
            uvs,
            triangles,
        };
        surfaces.extend(split_surface(surface, limits, &mut used_names));
    }

    if entry.surface_name.is_some() && surfaces.len() > 1 {
        return Err(format!(
            "surface_name: the model splits into {} surfaces (MD3 limits); skins can only \
             name one",
            surfaces.len()
        ));
    }

    let model = Md3StaticModel {
        name: entry.out.clone(),
        surfaces,
        tags,
    };
    let md3 = model.to_bytes(limits).map_err(|e| e.to_string())?;
    let bounds = model.frame_bounds(limits).map_err(|e| e.to_string())?;
    let summary = format!(
        "{} surface(s), {} vertices, {} triangles, {} tag(s), bounds {:?}..{:?}",
        model.surfaces.len(),
        model
            .surfaces
            .iter()
            .map(|s| s.positions.len())
            .sum::<usize>(),
        model
            .surfaces
            .iter()
            .map(|s| s.triangles.len())
            .sum::<usize>(),
        model.tags.len(),
        bounds.mins.to_array(),
        bounds.maxs.to_array(),
    );
    Ok(ConvertedModel {
        md3,
        textures,
        shaders,
        summary,
    })
}

/// Splits `surface` into parts that each fit the per-surface vertex / triangle `limits`
/// (sharing its shader), so a dense mesh needs no manual splitting. The first part keeps the
/// name; the others are named `<name>_part<n>`. A surface within the limits is returned as is.
pub fn split_surface(
    surface: Md3StaticSurface,
    limits: &Md3Limits,
    used_names: &mut Vec<String>,
) -> Vec<Md3StaticSurface> {
    let max_vertices = limits.max_surface_vertices.max(3);
    let max_triangles = limits.max_surface_triangles.max(1);
    if surface.positions.len() <= max_vertices && surface.triangles.len() <= max_triangles {
        return vec![surface];
    }
    let mut parts = Vec::new();
    let mut remap: Vec<Option<u32>> = vec![None; surface.positions.len()];
    let mut touched: Vec<usize> = Vec::new();
    let new_part = |name: String| Md3StaticSurface {
        name,
        shader: surface.shader.clone(),
        positions: Vec::new(),
        normals: Vec::new(),
        uvs: Vec::new(),
        triangles: Vec::new(),
    };
    let mut part = new_part(surface.name.clone());
    for tri in &surface.triangles {
        let Some(corners) = tri
            .iter()
            .map(|&i| {
                usize::try_from(i)
                    .ok()
                    .filter(|&i| i < surface.positions.len())
            })
            .collect::<Option<Vec<usize>>>()
        else {
            continue;
        };
        let new_vertices = corners.iter().filter(|&&i| remap[i].is_none()).count();
        if part.positions.len() + new_vertices > max_vertices
            || part.triangles.len() + 1 > max_triangles
        {
            for i in touched.drain(..) {
                remap[i] = None;
            }
            let index = parts.len() + 2;
            let name = unique_surface_name(&format!("{}_part{index}", surface.name), used_names);
            parts.push(std::mem::replace(&mut part, new_part(name)));
        }
        let mut out = [0u32; 3];
        for (slot, &i) in out.iter_mut().zip(&corners) {
            *slot = match remap[i] {
                Some(new) => new,
                None => {
                    let new = part.positions.len() as u32;
                    part.positions.push(surface.positions[i]);
                    part.normals
                        .push(surface.normals.get(i).copied().unwrap_or(Vec3::Z));
                    part.uvs
                        .push(surface.uvs.get(i).copied().unwrap_or([0.0, 0.0]));
                    remap[i] = Some(new);
                    touched.push(i);
                    new
                }
            };
        }
        part.triangles.push(out);
    }
    if !part.triangles.is_empty() {
        parts.push(part);
    }
    parts
}

/// Lowercase `[a-z0-9_-]` surface name, unique within the model and not ending in `_` plus one
/// character (which `R_LoadMD3` strips).
fn unique_surface_name(base: &str, used: &mut Vec<String>) -> String {
    let mut name: String = base
        .chars()
        .map(|c| match c.to_ascii_lowercase() {
            c @ ('a'..='z' | '0'..='9' | '-') => c,
            _ => '_',
        })
        .take(40)
        .collect();
    let trimmed = name.trim_matches('_');
    name = if trimmed.is_empty() {
        "surface".to_owned()
    } else {
        trimmed.to_owned()
    };
    let mut candidate = name.clone();
    let mut n = 2;
    loop {
        let len = candidate.len();
        if len > 2 && candidate.as_bytes()[len - 2] == b'_' {
            candidate.push('x');
        }
        if !used.contains(&candidate) {
            break;
        }
        candidate = format!("{name}{n}");
        n += 1;
    }
    used.push(candidate.clone());
    candidate
}

fn surface_texture(
    scene: &GlbScene,
    material: Option<&GlbMaterial>,
    format: TextureFormat,
) -> Result<(Vec<u8>, bool), String> {
    let factor = material.map_or([1.0; 4], |m| m.base_color_factor);
    let image = match material.and_then(|m| m.base_color_texture) {
        Some(tex) => {
            let source = &scene.images[tex.image];
            let mut image = texture::decode(&source.bytes, &source.mime_type)?;
            texture::apply_factor(&mut image, factor);
            texture::to_power_of_two(image)
        }
        None => texture::solid(factor),
    };
    let has_alpha = texture::has_alpha(&image);
    if format == TextureFormat::Jpg && has_alpha {
        if material.is_some_and(|m| m.alpha_mode != GlbAlphaMode::Opaque) {
            return Err("material uses alpha, which JPEG cannot store (use tga)".to_owned());
        }
        tracing::warn!("texture alpha channel dropped by JPEG export");
    }
    Ok((texture::encode(&image, format)?, has_alpha))
}

/// One shader script entry: lightgrid-lit texture, with alpha test/blend and culling taken
/// from the glTF material when the texture actually carries transparency (`has_alpha`).
fn shader_text(
    shader: &str,
    image_path: &str,
    material: Option<&GlbMaterial>,
    has_alpha: bool,
) -> String {
    let mut text = format!("{shader}\n{{\n");
    if material.is_some_and(|m| m.double_sided) {
        text.push_str("\tcull disable\n");
    }
    text.push_str(&format!(
        "\t{{\n\t\tmap {image_path}\n\t\trgbGen lightingDiffuse\n"
    ));
    if has_alpha {
        match material.map(|m| (m.alpha_mode, m.alpha_cutoff)) {
            Some((GlbAlphaMode::Mask, cutoff)) => {
                let func = if cutoff <= 0.01 { "GT0" } else { "GE128" };
                text.push_str(&format!("\t\talphaFunc {func}\n"));
            }
            Some((GlbAlphaMode::Blend, _)) => {
                text.push_str("\t\tblendFunc GL_SRC_ALPHA GL_ONE_MINUS_SRC_ALPHA\n");
            }
            _ => {}
        }
    }
    text.push_str("\t}\n}\n");
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn oversized_surfaces_split_within_limits() {
        // A strip of 3000 separate triangles (9000 vertices).
        let mut positions = Vec::new();
        let mut triangles = Vec::new();
        for t in 0..3000u32 {
            let x = t as f32;
            positions.extend([
                Vec3::new(x, 0.0, 0.0),
                Vec3::new(x, 1.0, 0.0),
                Vec3::new(x, 0.0, 1.0),
            ]);
            triangles.push([t * 3, t * 3 + 1, t * 3 + 2]);
        }
        let surface = Md3StaticSurface {
            name: "sleigh".to_owned(),
            shader: "models/x/sleigh".to_owned(),
            normals: vec![Vec3::Z; positions.len()],
            uvs: vec![[0.0, 0.0]; positions.len()],
            positions,
            triangles,
        };
        let limits = Md3Limits::ET_260B;
        let mut used = vec!["sleigh".to_owned()];
        let parts = split_surface(surface, &limits, &mut used);
        assert!(parts.len() >= 9, "{} parts", parts.len());
        assert_eq!(parts[0].name, "sleigh");
        assert_eq!(parts[1].name, "sleigh_part2");
        assert_eq!(parts.iter().map(|p| p.triangles.len()).sum::<usize>(), 3000);
        for part in &parts {
            assert!(part.positions.len() <= limits.max_surface_vertices);
            assert!(part.triangles.len() <= limits.max_surface_triangles);
            assert_eq!(part.shader, "models/x/sleigh");
            assert!(
                part.triangles
                    .iter()
                    .flatten()
                    .all(|&i| (i as usize) < part.positions.len())
            );
        }
    }

    #[test]
    fn surface_names_are_sanitised_and_unique() {
        let mut used = Vec::new();
        assert_eq!(
            unique_surface_name("Wrapping Paper", &mut used),
            "wrapping_paper"
        );
        assert_eq!(
            unique_surface_name("wrapping paper", &mut used),
            "wrapping_paper2"
        );
        assert_eq!(unique_surface_name("box_1", &mut used), "box_1x");
        assert_eq!(unique_surface_name("***", &mut used), "surface");
    }

    #[test]
    fn shader_text_follows_material() {
        let mat = GlbMaterial {
            name: None,
            base_color_factor: [1.0; 4],
            base_color_texture: None,
            alpha_mode: GlbAlphaMode::Mask,
            alpha_cutoff: 0.5,
            double_sided: true,
            ..GlbMaterial::default()
        };
        let text = shader_text("models/x/y", "models/x/y.tga", Some(&mat), true);
        assert!(text.starts_with("models/x/y\n{\n\tcull disable\n"));
        assert!(text.contains("map models/x/y.tga"));
        assert!(text.contains("alphaFunc GE128"));

        // Opaque textures must not emit `blendFunc GL_SRC_ALPHA GL_ONE_MINUS_SRC_ALPHA`
        // (disables depth writes and causes back-face sorting holes on solid meshes).
        let blend_mat = GlbMaterial {
            alpha_mode: GlbAlphaMode::Blend,
            double_sided: true,
            ..GlbMaterial::default()
        };
        let opaque_text = shader_text("models/x/hat", "models/x/hat.tga", Some(&blend_mat), false);
        assert!(!opaque_text.contains("blendFunc"));
        let alpha_text = shader_text("models/x/hat", "models/x/hat.tga", Some(&blend_mat), true);
        assert!(alpha_text.contains("blendFunc GL_SRC_ALPHA GL_ONE_MINUS_SRC_ALPHA"));
    }
}
