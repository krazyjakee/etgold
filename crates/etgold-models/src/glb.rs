//! Bounded reader for binary glTF (`.glb`) scenes: every triangle primitive in the scene with
//! its node transform applied, per-primitive materials with their embedded base-colour image,
//! and nodes named `tag_*` exposed as id Tech 3 style tags.
//!
//! The reader never panics on untrusted input: every accessor is checked against its buffer
//! view and the binary chunk before it is read, sparse accessors and external (URI) buffers or
//! images are rejected, node hierarchies are walked iteratively with a visit cap (so a cyclic
//! hierarchy cannot recurse forever), and vertex, primitive and image sizes are capped by
//! [`GlbLimits`].
//!
//! # Coordinate spaces
//!
//! [`GlbScene::from_bytes`] returns data in **glTF space**: right-handed, `+Y` up, `+Z` the
//! asset's front, counter-clockwise front faces, UV origin at the top-left of the image.
//! [`GlbScene::convert_to_id_tech_axes`] converts to **id Tech 3 space** (`+Z` up) with
//! [`gltf_to_id_tech`], `(x, y, z) -> (x, -z, y)`. This is the exact inverse of the Blender
//! glTF exporter's Z-up to Y-up conversion (and of the client's `et_to_bevy_pos`), so a model
//! authored in Blender in id Tech 3 axes (`+X` forward, `+Y` left, `+Z` up) comes back in those
//! axes. The mapping is a rotation (determinant `+1`), so triangle winding is preserved; MD3
//! output still needs its winding reversed (id Tech 3 models are clockwise).

use std::collections::HashMap;

use etgold_vfs::Vfs;
use glam::{Mat3, Mat4, Vec2, Vec3};

use crate::lod::radius_from_bounds;
use crate::md3::mesh_path_candidates;
use crate::types::TagPose;

/// Hard caps applied while reading a `.glb` (all inclusive).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GlbLimits {
    /// Encoded `.glb` payload size in bytes.
    pub max_file_bytes: usize,
    /// Total vertices across every primitive instance in the scene.
    pub max_vertices: usize,
    /// Total triangle indices across every primitive instance in the scene.
    pub max_indices: usize,
    /// Primitive instances (a mesh used by two nodes counts twice).
    pub max_primitives: usize,
    /// Node visits while walking the scene (bounds cyclic or exploding hierarchies).
    pub max_nodes: usize,
    /// Encoded size of a single embedded image.
    pub max_image_bytes: usize,
    /// Encoded size of all embedded images together.
    pub max_total_image_bytes: usize,
}

impl Default for GlbLimits {
    fn default() -> Self {
        Self {
            max_file_bytes: 128 << 20,
            max_vertices: 1 << 18,
            max_indices: 3 << 19,
            max_primitives: 1024,
            max_nodes: 1 << 14,
            max_image_bytes: 32 << 20,
            max_total_image_bytes: 128 << 20,
        }
    }
}

impl GlbLimits {
    /// Conservative caps for untrusted `.glb` prop overrides loaded from `.pk3` archives at
    /// runtime (#36).
    #[must_use]
    pub const fn runtime_prop() -> Self {
        Self {
            max_file_bytes: 32 << 20,
            max_vertices: 65_536,
            max_indices: 262_144,
            max_primitives: 256,
            max_nodes: 4_096,
            max_image_bytes: 16 << 20,
            max_total_image_bytes: 32 << 20,
        }
    }
}

/// Errors from [`GlbScene::from_bytes`] and [`GlbScene::load_override_from_vfs`].
#[derive(Debug, thiserror::Error)]
pub enum GlbError {
    /// Failed to read the `.glb` entry from the VFS.
    #[error("VFS error: {0}")]
    Vfs(#[from] etgold_vfs::VfsError),
    /// The glTF JSON or binary container is malformed.
    #[error("invalid glTF: {0}")]
    Gltf(String),
    /// The file has no binary (`BIN`) chunk.
    #[error("no BIN chunk (only self-contained .glb files are supported)")]
    NoBinChunk,
    /// The file has no scene to read.
    #[error("no scene")]
    NoScene,
    /// The scene contains no triangle primitives.
    #[error("no triangle mesh in the scene")]
    NoMesh,
    /// A feature this reader deliberately does not support.
    #[error("unsupported: {0}")]
    Unsupported(String),
    /// An accessor, buffer view or attribute is inconsistent or out of bounds.
    #[error("malformed {what}: {detail}")]
    Malformed {
        /// What was being read.
        what: &'static str,
        /// What is wrong with it.
        detail: String,
    },
    /// A [`GlbLimits`] cap was exceeded.
    #[error("{what} limit exceeded: {count} > {max}")]
    LimitExceeded {
        /// Capped quantity.
        what: &'static str,
        /// Count reached.
        count: usize,
        /// Cap.
        max: usize,
    },
}

fn malformed(what: &'static str, detail: impl Into<String>) -> GlbError {
    GlbError::Malformed {
        what,
        detail: detail.into(),
    }
}

/// glTF material alpha mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum GlbAlphaMode {
    /// Fully opaque.
    #[default]
    Opaque,
    /// Alpha-tested against [`GlbMaterial::alpha_cutoff`].
    Mask,
    /// Alpha-blended.
    Blend,
}

/// Texture reference of a [`GlbMaterial`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GlbTextureRef {
    /// Index into [`GlbScene::images`].
    pub image: usize,
    /// `TEXCOORD_n` set the texture samples (already used for [`GlbPrimitive::uvs`]).
    pub tex_coord: u32,
}

/// Embedded, still-encoded image.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GlbImage {
    /// glTF image name, if any.
    pub name: Option<String>,
    /// MIME type declared by the file (`image/png`, `image/jpeg`, ...).
    pub mime_type: String,
    /// Encoded image bytes, exactly as embedded.
    pub bytes: Vec<u8>,
}

/// Subset of a glTF 2.0 metallic-roughness PBR material used for runtime `.glb` overrides (#36)
/// and id Tech 3 `.md3` conversion.
#[derive(Debug, Clone, PartialEq)]
pub struct GlbMaterial {
    /// glTF material name, if any.
    pub name: Option<String>,
    /// Linear RGBA base-colour factor (multiplies the texture).
    pub base_color_factor: [f32; 4],
    /// Base-colour texture (sRGB), if any.
    pub base_color_texture: Option<GlbTextureRef>,
    /// Metallic factor (`0.0..=1.0`; glTF default `1.0` when omitted on a material).
    pub metallic_factor: f32,
    /// Perceptual roughness factor (`0.0..=1.0`; glTF default `1.0` when omitted on a material).
    pub roughness_factor: f32,
    /// Packed linear metallic-roughness texture (`G` = roughness, `B` = metallic), if any.
    pub metallic_roughness_texture: Option<GlbTextureRef>,
    /// Tangent-space normal map (OpenGL `+Y` up, linear), if any.
    pub normal_texture: Option<GlbTextureRef>,
    /// Ambient occlusion texture (`R` channel, linear), if any.
    pub occlusion_texture: Option<GlbTextureRef>,
    /// Linear RGB emissive factor (default `[0.0; 3]`).
    pub emissive_factor: [f32; 3],
    /// Emissive texture (sRGB), if any.
    pub emissive_texture: Option<GlbTextureRef>,
    /// Alpha mode.
    pub alpha_mode: GlbAlphaMode,
    /// Alpha cutoff for [`GlbAlphaMode::Mask`] (glTF default `0.5`).
    pub alpha_cutoff: f32,
    /// Whether back faces are drawn.
    pub double_sided: bool,
}

impl Default for GlbMaterial {
    fn default() -> Self {
        Self {
            name: None,
            base_color_factor: [1.0; 4],
            base_color_texture: None,
            metallic_factor: 0.0,
            roughness_factor: 0.9,
            metallic_roughness_texture: None,
            normal_texture: None,
            occlusion_texture: None,
            emissive_factor: [0.0; 3],
            emissive_texture: None,
            alpha_mode: GlbAlphaMode::Opaque,
            alpha_cutoff: 0.5,
            double_sided: false,
        }
    }
}

impl GlbMaterial {
    /// Iterates every [`GlbTextureRef`] referenced by this material.
    fn texture_refs(&self) -> impl Iterator<Item = GlbTextureRef> {
        [
            self.base_color_texture,
            self.metallic_roughness_texture,
            self.normal_texture,
            self.occlusion_texture,
            self.emissive_texture,
        ]
        .into_iter()
        .flatten()
    }
}

/// One triangle primitive instance, with its node's world transform applied.
#[derive(Debug, Clone, PartialEq)]
pub struct GlbPrimitive {
    /// Name of the node that instanced the mesh, if any.
    pub node_name: Option<String>,
    /// Name of the mesh, if any.
    pub mesh_name: Option<String>,
    /// Index into [`GlbScene::materials`] (`None`: the glTF default material).
    pub material: Option<usize>,
    /// Positions (one per vertex).
    pub positions: Vec<Vec3>,
    /// Unit normals (one per vertex; computed from the faces when the file has none).
    pub normals: Vec<Vec3>,
    /// Texture coordinates of the base-colour texture's set (zeros when absent).
    pub uvs: Vec<Vec2>,
    /// Optional linear RGBA vertex colours from `COLOR_0` (one per vertex when present; for
    /// ETGold foliage/canopy props, channel `0` carries the `[0, 1]` GPU wind-sway weight).
    pub colors: Option<Vec<[f32; 4]>>,
    /// Counter-clockwise triangle list, every index `< positions.len()`.
    pub indices: Vec<u32>,
}

/// A node named `tag_*`.
#[derive(Debug, Clone, PartialEq)]
pub struct GlbTag {
    /// Node name (e.g. `tag_flash`).
    pub name: String,
    /// World-space origin.
    pub origin: Vec3,
    /// Orthonormal world-space basis; columns are the node's local X, Y and Z axes (after
    /// [`GlbScene::convert_to_id_tech_axes`]: forward, left, up).
    pub axis: Mat3,
}

/// Everything read from a `.glb` scene.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct GlbScene {
    /// Triangle primitive instances in scene order.
    pub primitives: Vec<GlbPrimitive>,
    /// Materials, indexed by [`GlbPrimitive::material`] (same order as the file).
    pub materials: Vec<GlbMaterial>,
    /// Embedded images, indexed by [`GlbTextureRef::image`] (same order as the file).
    pub images: Vec<GlbImage>,
    /// `tag_*` nodes in scene order.
    pub tags: Vec<GlbTag>,
}

/// Converts a glTF (`+Y` up) vector to id Tech 3 axes (`+Z` up): `(x, y, z) -> (x, -z, y)`.
#[inline]
#[must_use]
pub const fn gltf_to_id_tech(v: Vec3) -> Vec3 {
    Vec3::new(v.x, -v.z, v.y)
}

/// Rotation matrix of [`gltf_to_id_tech`].
const GLTF_TO_ID_TECH: Mat3 = Mat3::from_cols(
    Vec3::new(1.0, 0.0, 0.0),
    Vec3::new(0.0, 0.0, 1.0),
    Vec3::new(0.0, -1.0, 0.0),
);

/// Returns the sibling `.glb` override path for an `.md3`/`.mdc` model path, or `None` for
/// other model formats (`.mdm`, `.mdx`, `.mds`, `.tag`, etc.).
#[must_use]
pub fn glb_override_path(path: &str) -> Option<String> {
    let lower = path.to_ascii_lowercase();
    if !(lower.ends_with(".md3") || lower.ends_with(".mdc")) {
        return None;
    }
    let stem = &path[..path.len() - 4];
    Some(format!("{stem}.glb"))
}

#[inline]
fn sanitize_unit(v: f32, default: f32) -> f32 {
    if v.is_finite() {
        v.clamp(0.0, 1.0)
    } else {
        default
    }
}

#[inline]
fn sanitize_non_negative(v: f32) -> f32 {
    if v.is_finite() { v.max(0.0) } else { 0.0 }
}

impl GlbScene {
    /// Reads the default scene (or the first scene) of a binary glTF file.
    ///
    /// # Errors
    /// [`GlbError`] when the file is malformed, uses an unsupported feature (external buffers
    /// or images, sparse accessors) or exceeds `limits`.
    pub fn from_bytes(bytes: &[u8], limits: &GlbLimits) -> Result<Self, GlbError> {
        if bytes.len() > limits.max_file_bytes {
            return Err(GlbError::LimitExceeded {
                what: "file bytes",
                count: bytes.len(),
                max: limits.max_file_bytes,
            });
        }
        let gltf = gltf::Gltf::from_slice(bytes).map_err(|e| GlbError::Gltf(e.to_string()))?;
        let blob = gltf.blob.as_deref().ok_or(GlbError::NoBinChunk)?;
        let scene = gltf
            .default_scene()
            .or_else(|| gltf.scenes().next())
            .ok_or(GlbError::NoScene)?;

        let mut out = Self::default();
        let mut image_bytes_total = 0usize;
        for image in gltf.images() {
            let encoded = match image.source() {
                gltf::image::Source::View { view, mime_type } => {
                    let data = view_slice(&view, blob, "image buffer view")?;
                    if data.len() > limits.max_image_bytes {
                        return Err(GlbError::LimitExceeded {
                            what: "image bytes",
                            count: data.len(),
                            max: limits.max_image_bytes,
                        });
                    }
                    image_bytes_total = image_bytes_total.saturating_add(data.len());
                    if image_bytes_total > limits.max_total_image_bytes {
                        return Err(GlbError::LimitExceeded {
                            what: "total image bytes",
                            count: image_bytes_total,
                            max: limits.max_total_image_bytes,
                        });
                    }
                    GlbImage {
                        name: image.name().map(str::to_owned),
                        mime_type: mime_type.to_owned(),
                        bytes: data.to_vec(),
                    }
                }
                gltf::image::Source::Uri { .. } => {
                    return Err(GlbError::Unsupported(format!(
                        "image {} references an external URI (embed textures in the .glb)",
                        image.index()
                    )));
                }
            };
            out.images.push(encoded);
        }

        for material in gltf.materials() {
            let pbr = material.pbr_metallic_roughness();
            let base_color_texture = pbr.base_color_texture().map(|info| GlbTextureRef {
                image: info.texture().source().index(),
                tex_coord: info.tex_coord(),
            });
            let metallic_roughness_texture =
                pbr.metallic_roughness_texture().map(|info| GlbTextureRef {
                    image: info.texture().source().index(),
                    tex_coord: info.tex_coord(),
                });
            let normal_texture = material.normal_texture().map(|info| GlbTextureRef {
                image: info.texture().source().index(),
                tex_coord: info.tex_coord(),
            });
            let occlusion_texture = material.occlusion_texture().map(|info| GlbTextureRef {
                image: info.texture().source().index(),
                tex_coord: info.tex_coord(),
            });
            let emissive_texture = material.emissive_texture().map(|info| GlbTextureRef {
                image: info.texture().source().index(),
                tex_coord: info.tex_coord(),
            });
            out.materials.push(GlbMaterial {
                name: material.name().map(str::to_owned),
                base_color_factor: pbr.base_color_factor().map(|c| sanitize_unit(c, 1.0)),
                base_color_texture,
                metallic_factor: sanitize_unit(pbr.metallic_factor(), 1.0),
                roughness_factor: sanitize_unit(pbr.roughness_factor(), 1.0),
                metallic_roughness_texture,
                normal_texture,
                occlusion_texture,
                emissive_factor: material.emissive_factor().map(sanitize_non_negative),
                emissive_texture,
                alpha_mode: match material.alpha_mode() {
                    gltf::material::AlphaMode::Opaque => GlbAlphaMode::Opaque,
                    gltf::material::AlphaMode::Mask => GlbAlphaMode::Mask,
                    gltf::material::AlphaMode::Blend => GlbAlphaMode::Blend,
                },
                alpha_cutoff: sanitize_unit(material.alpha_cutoff().unwrap_or(0.5), 0.5),
                double_sided: material.double_sided(),
            });
        }
        // Validate image indices up front so consumers can index without checks.
        for material in &out.materials {
            if material
                .texture_refs()
                .any(|tex| tex.image >= out.images.len())
            {
                return Err(malformed("material", "texture source out of range"));
            }
        }

        let mut totals = Totals::default();
        let mut visits = 0usize;
        let mut stack: Vec<(gltf::Node<'_>, Mat4)> =
            scene.nodes().map(|n| (n, Mat4::IDENTITY)).collect();
        stack.reverse();
        while let Some((node, parent)) = stack.pop() {
            visits += 1;
            if visits > limits.max_nodes {
                return Err(GlbError::LimitExceeded {
                    what: "node visits (cyclic hierarchy?)",
                    count: visits,
                    max: limits.max_nodes,
                });
            }
            let local = Mat4::from_cols_array_2d(&node.transform().matrix());
            let world = parent * local;
            if !world.is_finite() {
                return Err(malformed("node transform", "non-finite matrix"));
            }

            if let Some(name) = node.name()
                && name.len() > 4
                && name
                    .get(..4)
                    .is_some_and(|p| p.eq_ignore_ascii_case("tag_"))
            {
                out.tags.push(GlbTag {
                    name: name.to_owned(),
                    origin: world.w_axis.truncate(),
                    axis: orthonormal_basis(Mat3::from_mat4(world)),
                });
            }

            if let Some(mesh) = node.mesh() {
                for primitive in mesh.primitives() {
                    if primitive.mode() != gltf::mesh::Mode::Triangles {
                        tracing::warn!(
                            mesh = mesh.name().unwrap_or(""),
                            mode = ?primitive.mode(),
                            "skipping non-triangle glTF primitive"
                        );
                        continue;
                    }
                    let prim = read_primitive(&primitive, blob, &out.materials, world, limits)?;
                    totals.add(&prim, limits)?;
                    out.primitives.push(GlbPrimitive {
                        node_name: node.name().map(str::to_owned),
                        mesh_name: mesh.name().map(str::to_owned),
                        ..prim
                    });
                }
            }

            let children: Vec<_> = node.children().collect();
            if stack.len().saturating_add(children.len()) > limits.max_nodes {
                return Err(GlbError::LimitExceeded {
                    what: "pending nodes",
                    count: stack.len().saturating_add(children.len()),
                    max: limits.max_nodes,
                });
            }
            for child in children.into_iter().rev() {
                stack.push((child, world));
            }
        }

        if out.primitives.is_empty() {
            return Err(GlbError::NoMesh);
        }
        Ok(out)
    }

    /// Converts every position, normal and tag from glTF axes to id Tech 3 axes with
    /// [`gltf_to_id_tech`] (see the module docs). Tags are conjugated, so a tag node authored
    /// with id Tech 3 local axes keeps `axis` columns forward, left, up.
    pub fn convert_to_id_tech_axes(&mut self) {
        for prim in &mut self.primitives {
            for p in &mut prim.positions {
                *p = gltf_to_id_tech(*p);
            }
            for n in &mut prim.normals {
                *n = gltf_to_id_tech(*n);
            }
        }
        let inv = GLTF_TO_ID_TECH.transpose();
        for tag in &mut self.tags {
            tag.origin = gltf_to_id_tech(tag.origin);
            tag.axis = GLTF_TO_ID_TECH * tag.axis * inv;
        }
    }

    /// Axis-aligned bounds of every primitive position.
    #[must_use]
    pub fn bounds(&self) -> Option<(Vec3, Vec3)> {
        let mut points = self.primitives.iter().flat_map(|p| p.positions.iter());
        let first = *points.next()?;
        Some(points.fold((first, first), |(lo, hi), &p| (lo.min(p), hi.max(p))))
    }

    /// Bounding radius of the scene scaled by `scale` (`RadiusFromBounds`).
    #[must_use]
    pub fn radius(&self, scale: Vec3) -> f32 {
        self.bounds()
            .map_or(0.0, |(lo, hi)| radius_from_bounds(lo * scale, hi * scale))
    }

    /// Looks up a `tag_*` node by name (case-insensitive).
    #[must_use]
    pub fn find_tag(&self, name: &str) -> Option<TagPose> {
        self.tags
            .iter()
            .find(|tag| tag.name.eq_ignore_ascii_case(name))
            .map(|tag| TagPose {
                origin: tag.origin,
                axis: tag.axis,
            })
    }

    /// Loads an optional sibling `.glb` override for an `.md3`/`.mdc` `path` from `vfs` when the
    /// `.glb` exists in an active VFS layer at the same or higher search priority than the
    /// resolved `.md3`/`.mdc` (respecting `sv_pure 1`, `dlcache` quarantine, and map-pak
    /// scoping, #36).
    ///
    /// Returns:
    /// - `Ok(None)` when `path` is not `.md3`/`.mdc`, no `.glb` exists, or a higher-priority
    ///   `.md3`/`.mdc` shadows the `.glb`;
    /// - `Ok(Some(scene))` when an eligible `.glb` parsed within `limits`, already converted to
    ///   id Tech 3 `+Z`-up axes via [`Self::convert_to_id_tech_axes`];
    /// - `Err(err)` when an eligible `.glb` exists but failed to read or parse.
    pub fn load_override_from_vfs(
        vfs: &Vfs,
        path: &str,
        limits: &GlbLimits,
    ) -> Result<Option<Self>, GlbError> {
        let Some(glb_path) = glb_override_path(path) else {
            return Ok(None);
        };
        let Some([md3_path, mdc_path]) = mesh_path_candidates(path) else {
            return Ok(None);
        };
        let Some(bytes) =
            vfs.read_priority_override(&glb_path, &[md3_path.as_str(), mdc_path.as_str()])?
        else {
            return Ok(None);
        };
        let mut scene = Self::from_bytes(&bytes, limits)?;
        scene.convert_to_id_tech_axes();
        Ok(Some(scene))
    }
}

#[derive(Default)]
struct Totals {
    vertices: usize,
    indices: usize,
    primitives: usize,
}

impl Totals {
    fn add(&mut self, prim: &GlbPrimitive, limits: &GlbLimits) -> Result<(), GlbError> {
        self.vertices = self.vertices.saturating_add(prim.positions.len());
        self.indices = self.indices.saturating_add(prim.indices.len());
        self.primitives += 1;
        for (what, count, max) in [
            ("vertices", self.vertices, limits.max_vertices),
            ("indices", self.indices, limits.max_indices),
            ("primitives", self.primitives, limits.max_primitives),
        ] {
            if count > max {
                return Err(GlbError::LimitExceeded { what, count, max });
            }
        }
        Ok(())
    }
}

/// Normalised columns of `m` made orthogonal (Gram-Schmidt), falling back to identity axes
/// for degenerate transforms.
fn orthonormal_basis(m: Mat3) -> Mat3 {
    let x = m.x_axis.try_normalize().unwrap_or(Vec3::X);
    let y = (m.y_axis - x * x.dot(m.y_axis))
        .try_normalize()
        .unwrap_or_else(|| x.any_orthonormal_vector());
    let mut z = x.cross(y);
    if m.z_axis.dot(z) < 0.0 {
        // Mirrored node: keep the authored Z direction.
        z = -z;
    }
    Mat3::from_cols(x, y, z)
}

/// The bytes of `view`, checked against the binary chunk.
fn view_slice<'b>(
    view: &gltf::buffer::View<'_>,
    blob: &'b [u8],
    what: &'static str,
) -> Result<&'b [u8], GlbError> {
    if !matches!(view.buffer().source(), gltf::buffer::Source::Bin) {
        return Err(GlbError::Unsupported(format!(
            "{what} references an external buffer (only the .glb BIN chunk is supported)"
        )));
    }
    let start = view.offset();
    start
        .checked_add(view.length())
        .and_then(|end| blob.get(start..end))
        .ok_or_else(|| malformed(what, "buffer view outside the BIN chunk"))
}

/// Checks that reading `accessor` with the `gltf` crate stays in bounds and matches one of the
/// expected layouts, returning its element count.
fn check_accessor(
    accessor: &gltf::Accessor<'_>,
    blob: &[u8],
    what: &'static str,
    dims: gltf::accessor::Dimensions,
    types: &[gltf::accessor::DataType],
    max_count: usize,
) -> Result<usize, GlbError> {
    if accessor.sparse().is_some() {
        return Err(GlbError::Unsupported(format!("sparse {what} accessor")));
    }
    if accessor.dimensions() != dims || !types.contains(&accessor.data_type()) {
        return Err(malformed(
            what,
            format!(
                "unexpected layout {:?} {:?}",
                accessor.dimensions(),
                accessor.data_type()
            ),
        ));
    }
    let count = accessor.count();
    if count == 0 {
        return Err(malformed(what, "empty accessor"));
    }
    if count > max_count {
        return Err(GlbError::LimitExceeded {
            what,
            count,
            max: max_count,
        });
    }
    let view = accessor
        .view()
        .ok_or_else(|| malformed(what, "accessor has no buffer view"))?;
    let data = view_slice(&view, blob, what)?;
    let elem = accessor.size();
    let stride = view.stride().unwrap_or(elem);
    if stride < elem {
        return Err(malformed(
            what,
            format!("stride {stride} < element size {elem}"),
        ));
    }
    let end = stride
        .checked_mul(count - 1)
        .and_then(|n| n.checked_add(elem))
        .and_then(|n| n.checked_add(accessor.offset()));
    if end.is_none_or(|end| end > data.len()) {
        return Err(malformed(what, "accessor runs past its buffer view"));
    }
    Ok(count)
}

fn read_primitive(
    primitive: &gltf::Primitive<'_>,
    blob: &[u8],
    materials: &[GlbMaterial],
    world: Mat4,
    limits: &GlbLimits,
) -> Result<GlbPrimitive, GlbError> {
    use gltf::Semantic;
    use gltf::accessor::{DataType, Dimensions};

    let material = primitive.material().index();
    if material.is_some_and(|m| m >= materials.len()) {
        return Err(malformed("primitive", "material index out of range"));
    }
    let tex_coord_set = material
        .and_then(|m| materials[m].texture_refs().next())
        .map_or(0, |t| t.tex_coord);

    let position_accessor = primitive
        .get(&Semantic::Positions)
        .ok_or_else(|| malformed("primitive", "no POSITION attribute"))?;
    let count = check_accessor(
        &position_accessor,
        blob,
        "POSITION",
        Dimensions::Vec3,
        &[DataType::F32],
        limits.max_vertices,
    )?;
    if let Some(normals) = primitive.get(&Semantic::Normals) {
        let n = check_accessor(
            &normals,
            blob,
            "NORMAL",
            Dimensions::Vec3,
            &[DataType::F32],
            limits.max_vertices,
        )?;
        if n != count {
            return Err(malformed(
                "NORMAL",
                format!("{n} normals for {count} vertices"),
            ));
        }
    }
    if let Some(uvs) = primitive.get(&Semantic::TexCoords(tex_coord_set)) {
        let n = check_accessor(
            &uvs,
            blob,
            "TEXCOORD",
            Dimensions::Vec2,
            &[DataType::F32, DataType::U8, DataType::U16],
            limits.max_vertices,
        )?;
        if n != count {
            return Err(malformed(
                "TEXCOORD",
                format!("{n} UVs for {count} vertices"),
            ));
        }
    }
    if let Some(colors) = primitive.get(&Semantic::Colors(0)) {
        let dims = colors.dimensions();
        if !matches!(dims, Dimensions::Vec3 | Dimensions::Vec4) {
            return Err(malformed(
                "COLOR_0",
                format!("unexpected dimensions {dims:?}"),
            ));
        }
        let n = check_accessor(
            &colors,
            blob,
            "COLOR_0",
            dims,
            &[DataType::F32, DataType::U8, DataType::U16],
            limits.max_vertices,
        )?;
        if n != count {
            return Err(malformed(
                "COLOR_0",
                format!("{n} colors for {count} vertices"),
            ));
        }
    }
    if let Some(indices) = primitive.indices() {
        check_accessor(
            &indices,
            blob,
            "indices",
            Dimensions::Scalar,
            &[DataType::U8, DataType::U16, DataType::U32],
            limits.max_indices,
        )?;
    }

    let reader = primitive.reader(|buffer| match buffer.source() {
        gltf::buffer::Source::Bin => Some(blob),
        gltf::buffer::Source::Uri(_) => None,
    });
    let mut positions: Vec<Vec3> = reader
        .read_positions()
        .ok_or_else(|| malformed("POSITION", "unreadable"))?
        .map(Vec3::from)
        .collect();
    let normals: Option<Vec<Vec3>> = reader.read_normals().map(|it| it.map(Vec3::from).collect());
    let uvs: Vec<Vec2> = reader.read_tex_coords(tex_coord_set).map_or_else(
        || vec![Vec2::ZERO; count],
        |t| t.into_f32().map(Vec2::from).collect(),
    );
    let colors: Option<Vec<[f32; 4]>> =
        reader.read_colors(0).map(|c| c.into_rgba_f32().collect());
    let mut indices: Vec<u32> = match reader.read_indices() {
        Some(it) => it.into_u32().collect(),
        None => (0..count as u32).collect(),
    };

    if positions.len() != count
        || normals.as_ref().is_some_and(|n| n.len() != count)
        || uvs.len() != count
        || colors.as_ref().is_some_and(|c| c.len() != count)
    {
        return Err(malformed("primitive", "attribute counts disagree"));
    }
    if !indices.len().is_multiple_of(3) {
        return Err(malformed("indices", "not a multiple of 3"));
    }
    if indices.iter().any(|&i| i as usize >= count) {
        return Err(malformed("indices", "vertex index out of range"));
    }
    if positions.iter().any(|p| !p.is_finite())
        || normals.iter().flatten().any(|n| !n.is_finite())
        || uvs.iter().any(|t| !t.is_finite())
        || colors
            .iter()
            .flatten()
            .any(|c| c.iter().any(|v| !v.is_finite()))
    {
        return Err(malformed("primitive", "non-finite vertex attribute"));
    }

    // Apply the node transform; normals use the inverse transpose, and a mirroring transform
    // reverses the winding so faces stay front-facing.
    let linear = Mat3::from_mat4(world);
    let det = linear.determinant();
    if !det.is_finite() || det.abs() < 1e-12 {
        return Err(malformed(
            "node transform",
            "degenerate (zero-scale) matrix",
        ));
    }
    let normal_matrix = linear.inverse().transpose();
    for p in &mut positions {
        *p = world.transform_point3(*p);
    }
    if det < 0.0 {
        for tri in indices.as_chunks_mut::<3>().0 {
            tri.swap(1, 2);
        }
    }
    let normals = match normals {
        Some(mut normals) => {
            for n in &mut normals {
                *n = (normal_matrix * *n).normalize_or(Vec3::Z);
            }
            normals
        }
        None => face_normals(&positions, &indices),
    };

    Ok(GlbPrimitive {
        node_name: None,
        mesh_name: None,
        material,
        positions,
        normals,
        uvs,
        colors,
        indices,
    })
}

/// Area-weighted smooth vertex normals for a counter-clockwise triangle list; vertices sharing
/// a position share a normal.
fn face_normals(positions: &[Vec3], indices: &[u32]) -> Vec<Vec3> {
    let key = |p: Vec3| (p.x.to_bits(), p.y.to_bits(), p.z.to_bits());
    let mut by_position: HashMap<(u32, u32, u32), Vec3> = HashMap::new();
    for tri in indices.as_chunks::<3>().0 {
        let [a, b, c] = [tri[0], tri[1], tri[2]].map(|i| positions[i as usize]);
        let n = (b - a).cross(c - a);
        for p in [a, b, c] {
            *by_position.entry(key(p)).or_insert(Vec3::ZERO) += n;
        }
    }
    positions
        .iter()
        .map(|&p| {
            by_position
                .get(&key(p))
                .copied()
                .unwrap_or(Vec3::ZERO)
                .normalize_or(Vec3::Z)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Builds a minimal `.glb`: one node (optionally translated) with a single quad, plus a
    /// `tag_test` child node, and an embedded fake PNG referenced by the material.
    fn quad_glb(translation: [f32; 3]) -> Vec<u8> {
        let positions: [[f32; 3]; 4] = [
            [-1.0, 0.0, -1.0],
            [1.0, 0.0, -1.0],
            [1.0, 0.0, 1.0],
            [-1.0, 0.0, 1.0],
        ];
        let normals: [[f32; 3]; 4] = [[0.0, 1.0, 0.0]; 4];
        let uvs: [[f32; 2]; 4] = [[0.0, 1.0], [1.0, 1.0], [1.0, 0.0], [0.0, 0.0]];
        let indices: [u16; 6] = [0, 2, 1, 0, 3, 2];
        let image: &[u8] = b"\x89PNG-not-really";

        let mut bin = Vec::new();
        let mut views = Vec::new();
        let mut push = |bytes: &[u8]| {
            while bin.len() % 4 != 0 {
                bin.push(0);
            }
            views.push((bin.len(), bytes.len()));
            bin.extend_from_slice(bytes);
        };
        push(
            &positions
                .iter()
                .flatten()
                .flat_map(|f| f.to_le_bytes())
                .collect::<Vec<_>>(),
        );
        push(
            &normals
                .iter()
                .flatten()
                .flat_map(|f| f.to_le_bytes())
                .collect::<Vec<_>>(),
        );
        push(
            &uvs.iter()
                .flatten()
                .flat_map(|f| f.to_le_bytes())
                .collect::<Vec<_>>(),
        );
        push(
            &indices
                .iter()
                .flat_map(|i| i.to_le_bytes())
                .collect::<Vec<_>>(),
        );
        push(image);
        while bin.len() % 4 != 0 {
            bin.push(0);
        }
        let view_json: Vec<String> = views
            .iter()
            .map(|(o, l)| format!(r#"{{"buffer":0,"byteOffset":{o},"byteLength":{l}}}"#))
            .collect();
        let [tx, ty, tz] = translation;
        let json = format!(
            r#"{{"asset":{{"version":"2.0"}},"scene":0,"scenes":[{{"nodes":[0]}}],
"nodes":[{{"name":"body","mesh":0,"translation":[{tx},{ty},{tz}],"children":[1]}},
{{"name":"tag_test","translation":[0,2,0]}}],
"meshes":[{{"name":"quad","primitives":[{{"attributes":{{"POSITION":0,"NORMAL":1,"TEXCOORD_0":2}},"indices":3,"material":0}}]}}],
"materials":[{{"name":"Paper","pbrMetallicRoughness":{{"baseColorTexture":{{"index":0}}}}}}],
"textures":[{{"source":0}}],
"images":[{{"bufferView":4,"mimeType":"image/png"}}],
"accessors":[
{{"bufferView":0,"componentType":5126,"count":4,"type":"VEC3","min":[-1,0,-1],"max":[1,0,1]}},
{{"bufferView":1,"componentType":5126,"count":4,"type":"VEC3"}},
{{"bufferView":2,"componentType":5126,"count":4,"type":"VEC2"}},
{{"bufferView":3,"componentType":5123,"count":6,"type":"SCALAR"}}],
"bufferViews":[{}],
"buffers":[{{"byteLength":{}}}]}}"#,
            view_json.join(","),
            bin.len()
        );
        let mut json = json.into_bytes();
        while json.len() % 4 != 0 {
            json.push(b' ');
        }
        let total = 12 + 8 + json.len() + 8 + bin.len();
        let mut glb = Vec::with_capacity(total);
        glb.extend_from_slice(b"glTF");
        glb.extend_from_slice(&2u32.to_le_bytes());
        glb.extend_from_slice(&(total as u32).to_le_bytes());
        glb.extend_from_slice(&(json.len() as u32).to_le_bytes());
        glb.extend_from_slice(b"JSON");
        glb.extend_from_slice(&json);
        glb.extend_from_slice(&(bin.len() as u32).to_le_bytes());
        glb.extend_from_slice(b"BIN\0");
        glb.extend_from_slice(&bin);
        glb
    }

    #[test]
    fn reads_quad_with_transform_material_image_and_tag() {
        let scene =
            GlbScene::from_bytes(&quad_glb([0.0, 5.0, 0.0]), &GlbLimits::default()).expect("parse");
        assert_eq!(scene.primitives.len(), 1);
        let prim = &scene.primitives[0];
        assert_eq!(prim.positions[0], Vec3::new(-1.0, 5.0, -1.0));
        assert_eq!(prim.indices, vec![0, 2, 1, 0, 3, 2]);
        assert_eq!(prim.mesh_name.as_deref(), Some("quad"));
        assert_eq!(prim.material, Some(0));
        let material = &scene.materials[0];
        assert_eq!(material.name.as_deref(), Some("Paper"));
        let tex = material.base_color_texture.expect("texture");
        assert_eq!(scene.images[tex.image].mime_type, "image/png");
        assert_eq!(scene.images[tex.image].bytes, b"\x89PNG-not-really");
        assert_eq!(scene.tags.len(), 1);
        assert_eq!(scene.tags[0].origin, Vec3::new(0.0, 7.0, 0.0));
    }

    #[test]
    fn converts_to_id_tech_axes() {
        let mut scene =
            GlbScene::from_bytes(&quad_glb([0.0, 5.0, 0.0]), &GlbLimits::default()).expect("parse");
        scene.convert_to_id_tech_axes();
        // glTF +Y (up) becomes id Tech 3 +Z.
        assert_eq!(scene.primitives[0].normals[0], Vec3::Z);
        assert_eq!(scene.tags[0].origin, Vec3::new(0.0, 0.0, 7.0));
        let axis = scene.tags[0].axis;
        assert!((axis.x_axis - Vec3::X).length() < 1e-6);
        assert!((axis.y_axis - Vec3::Y).length() < 1e-6);
        assert!((axis.z_axis - Vec3::Z).length() < 1e-6);
        let (lo, hi) = scene.bounds().expect("bounds");
        assert_eq!((lo.z, hi.z), (5.0, 5.0));
    }

    #[test]
    fn rejects_garbage_and_truncation_without_panicking() {
        assert!(GlbScene::from_bytes(b"", &GlbLimits::default()).is_err());
        assert!(GlbScene::from_bytes(b"glTF\x02\0\0\0garbage", &GlbLimits::default()).is_err());
        let glb = quad_glb([0.0; 3]);
        for len in (0..glb.len()).step_by(7) {
            let _ = GlbScene::from_bytes(&glb[..len], &GlbLimits::default());
        }
        let mut flipped = glb.clone();
        for i in (20..flipped.len()).step_by(13) {
            flipped[i] ^= 0x5a;
            let _ = GlbScene::from_bytes(&flipped, &GlbLimits::default());
        }
    }

    #[test]
    fn enforces_vertex_limit() {
        let limits = GlbLimits {
            max_vertices: 3,
            ..GlbLimits::default()
        };
        assert!(matches!(
            GlbScene::from_bytes(&quad_glb([0.0; 3]), &limits),
            Err(GlbError::LimitExceeded { .. })
        ));
    }

    #[test]
    fn enforces_file_byte_limit() {
        let glb = quad_glb([0.0; 3]);
        let limits = GlbLimits {
            max_file_bytes: glb.len() - 1,
            ..GlbLimits::default()
        };
        assert!(matches!(
            GlbScene::from_bytes(&glb, &limits),
            Err(GlbError::LimitExceeded {
                what: "file bytes",
                ..
            })
        ));
    }

    #[test]
    fn glb_override_path_matches_only_md3_and_mdc() {
        assert_eq!(
            glb_override_path("models/multiplayer/medpack/medpack.md3").as_deref(),
            Some("models/multiplayer/medpack/medpack.glb")
        );
        assert_eq!(
            glb_override_path("models/mapobjects/crate/CRATE.MDC").as_deref(),
            Some("models/mapobjects/crate/CRATE.glb")
        );
        assert_eq!(glb_override_path("models/players/body.mdm"), None);
        assert_eq!(glb_override_path("models/players/body.mdx"), None);
        assert_eq!(glb_override_path("models/players/body.mds"), None);
    }

    #[test]
    fn parses_pbr_factors_and_auxiliary_textures() {
        let positions: [[f32; 3]; 3] = [[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]];
        let uvs: [[f32; 2]; 3] = [[0.0, 0.0], [1.0, 0.0], [0.0, 1.0]];
        let indices: [u16; 3] = [0, 1, 2];
        let img = b"\x89PNG-fake";

        let mut bin = Vec::new();
        let mut views = Vec::new();
        let mut push = |bytes: &[u8]| {
            while bin.len() % 4 != 0 {
                bin.push(0);
            }
            views.push((bin.len(), bytes.len()));
            bin.extend_from_slice(bytes);
        };
        push(
            &positions
                .iter()
                .flatten()
                .flat_map(|f| f.to_le_bytes())
                .collect::<Vec<_>>(),
        );
        push(
            &uvs.iter()
                .flatten()
                .flat_map(|f| f.to_le_bytes())
                .collect::<Vec<_>>(),
        );
        push(
            &indices
                .iter()
                .flat_map(|i| i.to_le_bytes())
                .collect::<Vec<_>>(),
        );
        push(img);
        while bin.len() % 4 != 0 {
            bin.push(0);
        }
        let view_json: Vec<String> = views
            .iter()
            .map(|(o, l)| format!(r#"{{"buffer":0,"byteOffset":{o},"byteLength":{l}}}"#))
            .collect();
        let json = format!(
            r#"{{"asset":{{"version":"2.0"}},"scene":0,"scenes":[{{"nodes":[0]}}],
"nodes":[{{"name":"prop","mesh":0}}],
"meshes":[{{"name":"tri","primitives":[{{"attributes":{{"POSITION":0,"TEXCOORD_0":1}},"indices":2,"material":0}}]}}],
"materials":[{{
  "name":"models/multiplayer/medpack/medpack",
  "pbrMetallicRoughness":{{
    "baseColorFactor":[0.8,0.6,0.4,1.0],
    "baseColorTexture":{{"index":0}},
    "metallicFactor":0.25,
    "roughnessFactor":0.75,
    "metallicRoughnessTexture":{{"index":0}}
  }},
  "normalTexture":{{"index":0}},
  "occlusionTexture":{{"index":0}},
  "emissiveFactor":[0.1,0.2,0.3],
  "emissiveTexture":{{"index":0}},
  "alphaMode":"MASK",
  "alphaCutoff":0.4,
  "doubleSided":true
}}],
"textures":[{{"source":0}}],
"images":[{{"bufferView":3,"mimeType":"image/png"}}],
"accessors":[
{{"bufferView":0,"componentType":5126,"count":3,"type":"VEC3","min":[0,0,0],"max":[1,1,0]}},
{{"bufferView":1,"componentType":5126,"count":3,"type":"VEC2"}},
{{"bufferView":2,"componentType":5123,"count":3,"type":"SCALAR"}}],
"bufferViews":[{}],
"buffers":[{{"byteLength":{}}}]}}"#,
            view_json.join(","),
            bin.len()
        );
        let mut json = json.into_bytes();
        while json.len() % 4 != 0 {
            json.push(b' ');
        }
        let total = 12 + 8 + json.len() + 8 + bin.len();
        let mut glb = Vec::with_capacity(total);
        glb.extend_from_slice(b"glTF");
        glb.extend_from_slice(&2u32.to_le_bytes());
        glb.extend_from_slice(&(total as u32).to_le_bytes());
        glb.extend_from_slice(&(json.len() as u32).to_le_bytes());
        glb.extend_from_slice(b"JSON");
        glb.extend_from_slice(&json);
        glb.extend_from_slice(&(bin.len() as u32).to_le_bytes());
        glb.extend_from_slice(b"BIN\0");
        glb.extend_from_slice(&bin);

        let scene = GlbScene::from_bytes(&glb, &GlbLimits::runtime_prop()).expect("parse");
        let mat = &scene.materials[0];
        assert_eq!(mat.metallic_factor, 0.25);
        assert_eq!(mat.roughness_factor, 0.75);
        assert_eq!(mat.emissive_factor, [0.1, 0.2, 0.3]);
        assert!(mat.metallic_roughness_texture.is_some());
        assert!(mat.normal_texture.is_some());
        assert!(mat.occlusion_texture.is_some());
        assert!(mat.emissive_texture.is_some());
        assert_eq!(mat.alpha_mode, GlbAlphaMode::Mask);
        assert!((mat.alpha_cutoff - 0.4).abs() < 1e-6);
        assert!(mat.double_sided);
    }
}
