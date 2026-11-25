//! Bevy 0.20 bridge for `.md3`/`.mdc` props/weapons and `.mdm`/`.mdx` skeletal characters
//! (Issues #24, #25, #81, #82).
//!
//! Converts native id Tech 3 Z-up [`EvaluatedMesh`] and [`TagTransform`] outputs from
//! `etgold-models` into Bevy Y-up [`Mesh`] and [`Transform`] instances so characters,
//! weapons, heads, helmets, and backpacks cast real-time CSM shadows and sample the BSP lightgrid.

use bevy::asset::RenderAssetUsages;
use bevy::light::NotShadowCaster;
use bevy::mesh::{Indices, PrimitiveTopology, VertexAttributeValues};
use bevy::prelude::*;
use etgold_models::{EvaluatedMesh, Md3Model, MdsModel, SkinMapping, TagPose, TagTransform};
use etgold_shader::ShaderLibrary;
use etgold_vfs::Vfs;

use crate::render::bsp_loader::{TextureCache, build_shader_material};
use crate::render::coords::{et_to_bevy_normal, et_to_bevy_pos};
use crate::render::lighting::{LightgridLit, multiply_srgb_colors};
use crate::render::material::{
    Q3_FLAG_BAKED_LIGHT, Q3_FLAG_ET_GAMMA_LIGHT, Q3_FLAG_FULLBRIGHT, Q3_FLAG_IS_EMISSIVE,
    Q3_FLAG_VERTEX_LIGHT, Q3EnhancedMaterial, Q3LightingModel, Q3MaterialAnimations,
    Q3MaterialBuildInputs, build_q3_enhanced_material, lighting_model, map_alpha_mode,
    map_cull_mode, shader_uses_lightmap,
};
use crate::render::presets::RenderSettings;

/// Asset access shared by legacy [`StandardMaterial`]-only model spawners (e.g. `render::weapons`).
pub struct ModelAssetCtx<'a> {
    /// Mesh assets.
    pub meshes: &'a mut Assets<Mesh>,
    /// Material assets.
    pub materials: &'a mut Assets<StandardMaterial>,
    /// Image assets.
    pub images: &'a mut Assets<Image>,
    /// Diffuse texture cache.
    pub textures: &'a mut TextureCache,
    /// Mounted VFS (`None` before a game directory is configured).
    pub vfs: Option<&'a Vfs>,
    /// Parsed shader scripts (resolves shader names to their first stage image).
    pub shaders: Option<&'a ShaderLibrary>,
}

/// Full asset context for model spawners supporting [`Q3EnhancedMaterial`] for scripted model
/// `.shader` definitions (`blendFunc add`, `blendFunc blend`, `tcMod`, `rgbGen`, `animMap`) and
/// [`StandardMaterial`] fallback for bare image textures.
pub struct Q3ModelAssetCtx<'a> {
    /// Mesh assets.
    pub meshes: &'a mut Assets<Mesh>,
    /// Fallback [`StandardMaterial`] assets.
    pub materials: &'a mut Assets<StandardMaterial>,
    /// Enhanced Q3 shader material assets.
    pub q3_materials: &'a mut Assets<Q3EnhancedMaterial>,
    /// Registry of animated `Q3EnhancedMaterial` shaders (`animMap`, `rgbGen wave`).
    pub material_animations: &'a mut Q3MaterialAnimations,
    /// Image assets.
    pub images: &'a mut Assets<Image>,
    /// Diffuse texture cache.
    pub textures: &'a mut TextureCache,
    /// Mounted VFS (`None` before a game directory is configured).
    pub vfs: Option<&'a Vfs>,
    /// Parsed shader scripts.
    pub shaders: Option<&'a ShaderLibrary>,
    /// Active visual quality preset and exposure settings.
    pub settings: &'a RenderSettings,
}

/// Material handle for a dynamic or static model surface.
#[derive(Debug, Clone)]
pub enum ModelMaterial {
    /// Plain [`StandardMaterial`] used when no `.shader` script entry exists for the surface.
    Standard(Handle<StandardMaterial>),
    /// Full [`Q3EnhancedMaterial`] used when the surface shader exists in [`ShaderLibrary`].
    Enhanced(Handle<Q3EnhancedMaterial>),
}

impl ModelMaterial {
    /// Returns `true` if this material receives dynamic/lightgrid lighting (i.e. not unlit,
    /// additive, fullbright, or emissive).
    #[must_use]
    pub fn receives_lightgrid(
        &self,
        std_mats: &Assets<StandardMaterial>,
        q3_mats: &Assets<Q3EnhancedMaterial>,
    ) -> bool {
        match self {
            Self::Standard(h) => std_mats
                .get(h)
                .is_some_and(|m| !m.unlit && m.alpha_mode != AlphaMode::Add),
            Self::Enhanced(h) => q3_mats.get(h).is_some_and(|m| {
                !m.base.unlit
                    && m.base.alpha_mode != AlphaMode::Add
                    && (m.extension.params.flags & (Q3_FLAG_FULLBRIGHT | Q3_FLAG_IS_EMISSIVE)) == 0
            }),
        }
    }

    /// Returns the material's current `base_color` (`Color::WHITE` if missing).
    #[must_use]
    pub fn base_color(
        &self,
        std_mats: &Assets<StandardMaterial>,
        q3_mats: &Assets<Q3EnhancedMaterial>,
    ) -> Color {
        match self {
            Self::Standard(h) => std_mats.get(h).map_or(Color::WHITE, |m| m.base_color),
            Self::Enhanced(h) => q3_mats.get(h).map_or(Color::WHITE, |m| m.base.base_color),
        }
    }

    /// Clones the underlying material asset into a unique per-instance handle so per-entity
    /// BSP lightgrid tinting never mutates shared cached materials.
    #[must_use]
    pub fn clone_for_instance(
        &self,
        std_mats: &mut Assets<StandardMaterial>,
        q3_mats: &mut Assets<Q3EnhancedMaterial>,
        animations: &mut Q3MaterialAnimations,
    ) -> Self {
        match self {
            Self::Standard(h) => match std_mats.get(h).cloned() {
                Some(mat) => Self::Standard(std_mats.add(mat)),
                None => Self::Standard(h.clone()),
            },
            Self::Enhanced(h) => match q3_mats.get(h).cloned() {
                Some(mat) => {
                    let cloned = q3_mats.add(mat);
                    animations.clone_entry(h, &cloned);
                    Self::Enhanced(cloned)
                }
                None => Self::Enhanced(h.clone()),
            },
        }
    }

    /// Multiplies the material's `base_color` by `tint` if it receives lightgrid lighting, or
    /// applies Visual Lab directional BSP lightgrid uniforms (`#189`) when `directional` is `Some`.
    pub fn apply_lightgrid_tint(
        &self,
        base_tint: Color,
        tint: Color,
        std_mats: &mut Assets<StandardMaterial>,
        q3_mats: &mut Assets<Q3EnhancedMaterial>,
    ) {
        self.apply_lightgrid(base_tint, tint, None, std_mats, q3_mats);
    }

    /// Applies either flat lightgrid tint or Visual Lab directional lightgrid shading (`#189`).
    pub fn apply_lightgrid(
        &self,
        base_tint: Color,
        tint: Color,
        directional: Option<(Vec3, Vec3, Vec3)>,
        std_mats: &mut Assets<StandardMaterial>,
        q3_mats: &mut Assets<Q3EnhancedMaterial>,
    ) {
        if !self.receives_lightgrid(std_mats, q3_mats) {
            return;
        }
        let color = multiply_srgb_colors(base_tint, tint);
        match self {
            Self::Standard(h) => {
                if let Some(mut mat) = std_mats.get_mut(h) {
                    mat.base_color = color;
                }
            }
            Self::Enhanced(h) => {
                if let Some(mut mat) = q3_mats.get_mut(h) {
                    if let Some((amb, dir_col, dir_bevy)) = directional {
                        mat.base.base_color = base_tint;
                        mat.extension.params.exp_info.x |= super::material::Q3_EXP_DIR_LIGHTGRID;
                        mat.extension.params.exp_lg_ambient = Vec4::new(amb.x, amb.y, amb.z, 1.0);
                        mat.extension.params.exp_lg_directed = Vec4::new(
                            dir_col.x,
                            dir_col.y,
                            dir_col.z,
                            mat.extension.params.exp_lg_directed.w,
                        );
                        mat.extension.params.exp_lg_dir =
                            Vec4::new(dir_bevy.x, dir_bevy.y, dir_bevy.z, 0.0);
                    } else {
                        mat.extension.params.exp_info.x &= !super::material::Q3_EXP_DIR_LIGHTGRID;
                        mat.extension.params.exp_lg_ambient.w = 0.0;
                        mat.base.base_color = color;
                    }
                }
            }
        }
    }

    /// Spawns a child mesh entity using this material under `parent`.
    pub fn spawn_child(
        &self,
        commands: &mut Commands,
        mesh: Handle<Mesh>,
        local: Transform,
        parent: Entity,
        shadow_caster: bool,
        lightgrid_lit: Option<LightgridLit>,
    ) -> Entity {
        let mut ec = match self {
            Self::Standard(h) => commands.spawn((
                Mesh3d(mesh),
                MeshMaterial3d(h.clone()),
                local,
                ChildOf(parent),
            )),
            Self::Enhanced(h) => commands.spawn((
                Mesh3d(mesh),
                MeshMaterial3d(h.clone()),
                local,
                ChildOf(parent),
            )),
        };
        if !shadow_caster {
            ec.insert(NotShadowCaster);
        }
        if let Some(lit) = lightgrid_lit {
            ec.insert(lit);
        }
        ec.id()
    }
}

/// Resolve a model shader / skin entry to a diffuse texture path: the first image stage of a
/// scripted shader, or the name itself (implicit texture). `None` for `nodraw` shaders.
#[must_use]
pub fn resolve_model_texture(shaders: Option<&ShaderLibrary>, shader: &str) -> Option<String> {
    let shader = shader.trim();
    if shader.is_empty() {
        return None;
    }
    if let Some(def) = shaders.and_then(|lib| lib.get(shader)) {
        if def.is_nodraw() {
            return None;
        }
        if let Some(tex) = def
            .stages
            .iter()
            .find_map(|stage| stage.map.as_ref().and_then(|m| m.primary_texture()))
        {
            return Some(tex.to_owned());
        }
    }
    Some(shader.to_owned())
}

/// Material for a model surface shader in legacy [`StandardMaterial`] pipelines (`None` for
/// `nodraw`), honouring Q3 shader blend/cull/fullbright directives when present in `ShaderLibrary`.
pub fn model_material(
    ctx: &mut ModelAssetCtx<'_>,
    shader: &str,
) -> Option<Handle<StandardMaterial>> {
    let texture = resolve_model_texture(ctx.shaders, shader)?;
    let base_color_texture = ctx.vfs.map(|vfs| {
        ctx.textures
            .load_diffuse(vfs, ctx.images, &texture, false)
            .0
    });
    let def = ctx.shaders.and_then(|lib| lib.get(shader.trim()));
    let (alpha_mode, cull_mode, double_sided, unlit, base_color) = if let Some(def) = def {
        let alpha_mode = map_alpha_mode(def);
        let (cull_mode, double_sided) = map_cull_mode(def.cull);
        let unlit = alpha_mode == AlphaMode::Add
            || matches!(lighting_model(def, false), Q3LightingModel::Fullbright);
        let base_color = if def.pbr_hint.is_glass {
            Color::srgba(0.92, 0.96, 1.0, 0.38)
        } else {
            Color::WHITE
        };
        (alpha_mode, cull_mode, double_sided, unlit, base_color)
    } else {
        (AlphaMode::Mask(0.5), None, true, false, Color::WHITE)
    };
    Some(ctx.materials.add(StandardMaterial {
        base_color,
        base_color_texture,
        alpha_mode,
        cull_mode,
        double_sided,
        unlit,
        perceptual_roughness: 0.85,
        ..default()
    }))
}

/// Build a [`ModelMaterial`] for a model surface shader, routing surfaces whose shader exists in
/// [`ShaderLibrary`] through [`Q3EnhancedMaterial`] (additive muzzle flashes/glows, blend
/// glass/visors, `tcMod`, `rgbGen`, `animMap`) and falling back to [`StandardMaterial`] for bare
/// unscripted textures (`None` for `nodraw`).
pub fn model_material_q3(ctx: &mut Q3ModelAssetCtx<'_>, shader: &str) -> Option<ModelMaterial> {
    let shader_trimmed = shader.trim();
    if shader_trimmed.is_empty() {
        return None;
    }

    if let Some(def) = ctx.shaders.and_then(|lib| lib.get(shader_trimmed)) {
        if def.is_nodraw() {
            return None;
        }
        let handle = if let Some(vfs) = ctx.vfs {
            build_shader_material(
                def,
                false,
                vfs,
                ctx.settings,
                ctx.textures,
                ctx.images,
                ctx.q3_materials,
                ctx.material_animations,
            )
        } else {
            let mat = build_q3_enhanced_material(Q3MaterialBuildInputs {
                shader: def,
                diffuse_texture: Handle::default(),
                normal_texture: None,
                roughness_texture: None,
                height_texture: None,
                diffuse_dims: None,
                has_lightmap: false,
                settings: ctx.settings,
                layer_textures: Default::default(),
            });
            ctx.q3_materials.add(mat)
        };

        // Dynamic models do not carry BSP lightmaps or baked world vertex colours: for implicit
        // lightmap shaders (`implicitMap -`, `implicitMask -`, `implicitBlend -`), use real-time
        // lighting + BSP lightgrid modulation rather than unlit vertex lighting.
        if let Some(mut mat) = ctx.q3_materials.get_mut(&handle) {
            mat.extension.params.exp_info.z |= super::material::Q3_META_IS_DYNAMIC_MODEL;
            // Dynamic models are never static architectural POM walls.
            mat.extension.params.exp_info.z &= !super::material::Q3_META_ALLOW_POM;
            if shader_uses_lightmap(def)
                && lighting_model(def, false) == Q3LightingModel::VertexLight
            {
                mat.base.unlit = false;
                mat.extension.params.flags &=
                    !(Q3_FLAG_VERTEX_LIGHT | Q3_FLAG_BAKED_LIGHT | Q3_FLAG_ET_GAMMA_LIGHT);
            }
        }
        return Some(ModelMaterial::Enhanced(handle));
    }

    let base_color_texture = ctx.vfs.map(|vfs| {
        ctx.textures
            .load_diffuse(vfs, ctx.images, shader_trimmed, false)
            .0
    });
    let handle = ctx.materials.add(StandardMaterial {
        base_color_texture,
        alpha_mode: AlphaMode::Mask(0.5),
        cull_mode: None,
        double_sided: true,
        perceptual_roughness: 0.85,
        ..default()
    });
    Some(ModelMaterial::Standard(handle))
}

/// Static meshes + materials for every drawable surface of `model` at `frame`, applying an
/// optional `.skin` (`customSkin`) override.
pub fn md3_parts(
    model: &Md3Model,
    frame: usize,
    skin: Option<&SkinMapping>,
    ctx: &mut ModelAssetCtx<'_>,
) -> Vec<(Handle<Mesh>, Handle<StandardMaterial>)> {
    let mut parts = Vec::new();
    for idx in 0..model.surfaces.len() {
        let frame = frame.min(model.surfaces[idx].num_frames.saturating_sub(1));
        let Ok(eval) = model.evaluate_surface(idx, frame, frame, 0.0) else {
            continue;
        };
        let Some(material) = model
            .resolve_shader(idx, skin)
            .and_then(|shader| model_material(ctx, shader))
        else {
            continue;
        };
        parts.push((ctx.meshes.add(evaluated_mesh_to_bevy_mesh(&eval)), material));
    }
    parts
}

/// Static meshes + [`ModelMaterial`]s for every drawable surface of `model` at `frame`, routing
/// scripted shaders through [`Q3EnhancedMaterial`].
pub fn md3_parts_q3(
    model: &Md3Model,
    frame: usize,
    skin: Option<&SkinMapping>,
    ctx: &mut Q3ModelAssetCtx<'_>,
) -> Vec<(Handle<Mesh>, ModelMaterial)> {
    let mut parts = Vec::new();
    for idx in 0..model.surfaces.len() {
        let frame = frame.min(model.surfaces[idx].num_frames.saturating_sub(1));
        let Ok(eval) = model.evaluate_surface(idx, frame, frame, 0.0) else {
            continue;
        };
        let Some(material) = model
            .resolve_shader(idx, skin)
            .and_then(|shader| model_material_q3(ctx, shader))
        else {
            continue;
        };
        parts.push((ctx.meshes.add(evaluated_mesh_to_bevy_mesh(&eval)), material));
    }
    parts
}

/// Evaluates an `.mds` skeletal model at `frame` into Bevy meshes + [`ModelMaterial`]s.
pub fn mds_parts_q3(
    model: &MdsModel,
    frame: usize,
    skin: Option<&SkinMapping>,
    ctx: &mut Q3ModelAssetCtx<'_>,
) -> Vec<(usize, Handle<Mesh>, ModelMaterial)> {
    if model.frames.is_empty() || model.surfaces.is_empty() {
        return Vec::new();
    }
    let f = frame.min(model.frames.len().saturating_sub(1));
    let Ok(pose) = model.evaluate_pose(f, f, 0.0, f, f, 0.0, glam::Vec3::ZERO) else {
        return Vec::new();
    };
    let mut parts = Vec::new();
    for idx in 0..model.surfaces.len() {
        let Ok(eval) = model.skin_surface(idx, &pose) else {
            continue;
        };
        let Some(material) = model
            .resolve_shader(idx, skin)
            .and_then(|shader| model_material_q3(ctx, shader))
        else {
            continue;
        };
        parts.push((
            idx,
            ctx.meshes.add(evaluated_mesh_to_bevy_mesh(&eval)),
            material,
        ));
    }
    parts
}

/// Debug placeholder (a small magenta cube) for models that failed to load.
pub fn missing_model_placeholder(
    meshes: &mut Assets<Mesh>,
    materials: &mut Assets<StandardMaterial>,
) -> (Handle<Mesh>, Handle<StandardMaterial>) {
    (
        meshes.add(Cuboid::new(8.0, 8.0, 8.0)),
        materials.add(StandardMaterial {
            base_color: Color::srgb(1.0, 0.0, 1.0),
            unlit: true,
            ..default()
        }),
    )
}

/// Bevy rotation for an ET basis (`[forward, left, up]` columns, Z-up model space).
#[must_use]
pub fn et_axis_to_bevy_rotation(axis: glam::Mat3) -> Quat {
    tag_pose_to_bevy(&TagPose {
        origin: glam::Vec3::ZERO,
        axis,
    })
    .rotation
}

/// Bevy local scale for an ET model-space scale (`modelscale_vec`, X/Y/Z in Z-up space).
#[must_use]
pub fn et_scale_to_bevy(scale: glam::Vec3) -> Vec3 {
    Vec3::new(scale.x.abs(), scale.z.abs(), scale.y.abs())
}

/// Convert a Z-up [`EvaluatedMesh`] from `etgold-models` into a Bevy Y-up [`Mesh`].
#[must_use]
pub fn evaluated_mesh_to_bevy_mesh(eval: &EvaluatedMesh) -> Mesh {
    let mut mesh = Mesh::new(
        PrimitiveTopology::TriangleList,
        RenderAssetUsages::MAIN_WORLD | RenderAssetUsages::RENDER_WORLD,
    );

    let positions: Vec<[f32; 3]> = eval
        .positions
        .iter()
        .map(|&p| et_to_bevy_pos(p).to_array())
        .collect();
    let normals: Vec<[f32; 3]> = eval
        .normals
        .iter()
        .map(|&n| et_to_bevy_normal(n).to_array())
        .collect();
    let uvs: Vec<[f32; 2]> = eval.uvs.iter().map(|&uv| [uv.x, uv.y]).collect();

    mesh.insert_attribute(Mesh::ATTRIBUTE_POSITION, positions);
    mesh.insert_attribute(Mesh::ATTRIBUTE_NORMAL, normals);
    mesh.insert_attribute(Mesh::ATTRIBUTE_UV_0, uvs);
    mesh.insert_indices(Indices::U32(eval.indices.clone()));
    mesh
}

/// Update an existing Bevy [`Mesh`]'s `ATTRIBUTE_POSITION` and `ATTRIBUTE_NORMAL` vertex buffers
/// directly from Z-up `positions` and `normals` slices with zero intermediate allocations.
///
/// Returns `true` when both buffers were updated in place, or `false` if vertex counts or
/// attribute layouts did not match.
pub fn update_bevy_mesh_positions_normals_in_place(
    mesh: &mut Mesh,
    positions: &[glam::Vec3],
    normals: &[glam::Vec3],
) -> bool {
    let count = positions.len();
    if normals.len() != count {
        return false;
    }
    let updated_pos = if let Some(VertexAttributeValues::Float32x3(buf)) =
        mesh.attribute_mut(Mesh::ATTRIBUTE_POSITION)
        && buf.len() == count
    {
        for (dst, &src) in buf.iter_mut().zip(positions) {
            *dst = et_to_bevy_pos(src).to_array();
        }
        true
    } else {
        false
    };

    if !updated_pos {
        return false;
    }

    if let Some(VertexAttributeValues::Float32x3(buf)) = mesh.attribute_mut(Mesh::ATTRIBUTE_NORMAL)
        && buf.len() == count
    {
        for (dst, &src) in buf.iter_mut().zip(normals) {
            *dst = et_to_bevy_normal(src).to_array();
        }
        true
    } else {
        false
    }
}

/// Overwrite the leading `positions.len()` vertices of a CPU-skinned [`Mesh`] from Z-up skinned
/// positions and **unit** normals (as returned by [`etgold_models::skin_surface_into`]).
///
/// The slices may be a continuous-LOD vertex prefix: vertices past it are not referenced by the
/// collapsed index buffer and are left untouched. Normals are only swizzled into Y-up (the basis
/// change is orthonormal, so no re-normalisation is needed). Returns `false` when an attribute
/// is missing or shorter than the input.
pub fn update_bevy_mesh_skinned_prefix_in_place(
    mesh: &mut Mesh,
    positions: &[glam::Vec3],
    unit_normals: &[glam::Vec3],
) -> bool {
    let count = positions.len();
    if unit_normals.len() != count {
        return false;
    }
    let Some(VertexAttributeValues::Float32x3(buf)) = mesh.attribute_mut(Mesh::ATTRIBUTE_POSITION)
    else {
        return false;
    };
    if buf.len() < count {
        return false;
    }
    for (dst, &src) in buf.iter_mut().zip(positions) {
        *dst = et_to_bevy_pos(src).to_array();
    }
    let Some(VertexAttributeValues::Float32x3(buf)) = mesh.attribute_mut(Mesh::ATTRIBUTE_NORMAL)
    else {
        return false;
    };
    if buf.len() < count {
        return false;
    }
    for (dst, &n) in buf.iter_mut().zip(unit_normals) {
        // `et_to_bevy_normal` without its normalisation.
        *dst = [n.x, n.z, -n.y];
    }
    true
}

/// Update an existing Bevy [`Mesh`]'s `ATTRIBUTE_POSITION` and `ATTRIBUTE_NORMAL` vertex buffers
/// in place from `eval`, eliminating per-frame `Mesh` asset allocations and index/UV rebuilds
/// (#128 item 6).
///
/// Falls back to full replacement only when the vertex count changes or an attribute buffer is
/// absent.
pub fn update_bevy_mesh_in_place(mesh: &mut Mesh, eval: &EvaluatedMesh) {
    if !update_bevy_mesh_positions_normals_in_place(mesh, &eval.positions, &eval.normals) {
        *mesh = evaluated_mesh_to_bevy_mesh(eval);
    }
}

/// Convert an allocation-free id Tech 3 Z-up [`TagPose`] into a Bevy Y-up [`Transform`].
#[must_use]
pub fn tag_pose_to_bevy(tag: &TagPose) -> Transform {
    let translation = et_to_bevy_pos(tag.origin);
    // Transform the 3 basis columns from ET Z-up to Bevy Y-up:
    // ET forward (+X), left (+Y), up (+Z) -> Bevy basis columns.
    let col_x = et_to_bevy_normal(tag.axis.x_axis).normalize_or_zero();
    let col_y = et_to_bevy_normal(tag.axis.z_axis).normalize_or_zero();
    let col_z = -et_to_bevy_normal(tag.axis.y_axis).normalize_or_zero();
    let rot_mat = Mat3::from_cols(col_x, col_y, col_z);
    Transform {
        translation,
        rotation: Quat::from_mat3(&rot_mat).normalize(),
        scale: Vec3::ONE,
    }
}

/// Convert an id Tech 3 Z-up [`TagTransform`] into a Bevy Y-up [`Transform`].
#[must_use]
pub fn tag_transform_to_bevy(tag: &TagTransform) -> Transform {
    tag_pose_to_bevy(&tag.pose())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converts_evaluated_mesh_zup_to_bevy_yup() {
        let eval = EvaluatedMesh {
            positions: vec![
                glam::Vec3::new(10.0, 20.0, 30.0),
                glam::Vec3::new(0.0, 1.0, 0.0),
                glam::Vec3::new(0.0, 0.0, 1.0),
            ],
            normals: vec![glam::Vec3::Z; 3],
            uvs: vec![glam::Vec2::ZERO; 3],
            indices: vec![0, 1, 2],
        };
        let mesh = evaluated_mesh_to_bevy_mesh(&eval);
        assert_eq!(mesh.count_vertices(), 3);
    }

    #[test]
    fn update_bevy_mesh_in_place_updates_positions_and_normals_without_rebuilding_uvs() {
        let initial = EvaluatedMesh {
            positions: vec![
                glam::Vec3::new(1.0, 2.0, 3.0),
                glam::Vec3::new(4.0, 5.0, 6.0),
                glam::Vec3::new(7.0, 8.0, 9.0),
            ],
            normals: vec![glam::Vec3::Z; 3],
            uvs: vec![
                glam::Vec2::new(0.1, 0.2),
                glam::Vec2::new(0.3, 0.4),
                glam::Vec2::new(0.5, 0.6),
            ],
            indices: vec![0, 1, 2],
        };
        let mut mesh = evaluated_mesh_to_bevy_mesh(&initial);
        let pos_ptr_before = match mesh.attribute(Mesh::ATTRIBUTE_POSITION) {
            Some(VertexAttributeValues::Float32x3(v)) => v.as_ptr(),
            _ => panic!("expected Float32x3 position attribute"),
        };

        let next = EvaluatedMesh {
            positions: vec![
                glam::Vec3::new(10.0, 20.0, 30.0),
                glam::Vec3::new(40.0, 50.0, 60.0),
                glam::Vec3::new(70.0, 80.0, 90.0),
            ],
            normals: vec![glam::Vec3::X; 3],
            uvs: vec![glam::Vec2::ZERO; 3],
            indices: vec![0, 1, 2],
        };
        update_bevy_mesh_in_place(&mut mesh, &next);

        let (pos_ptr_after, first_pos) = match mesh.attribute(Mesh::ATTRIBUTE_POSITION) {
            Some(VertexAttributeValues::Float32x3(v)) => (v.as_ptr(), v[0]),
            _ => panic!("expected Float32x3 position attribute"),
        };
        assert_eq!(pos_ptr_before, pos_ptr_after, "buffer mutated in place");
        assert_eq!(first_pos, et_to_bevy_pos(next.positions[0]).to_array());

        let first_norm = match mesh.attribute(Mesh::ATTRIBUTE_NORMAL) {
            Some(VertexAttributeValues::Float32x3(v)) => v[0],
            _ => panic!("expected Float32x3 normal attribute"),
        };
        assert_eq!(first_norm, et_to_bevy_normal(glam::Vec3::X).to_array());

        // UVs from the initial mesh remain untouched when updating in place.
        let first_uv = match mesh.attribute(Mesh::ATTRIBUTE_UV_0) {
            Some(VertexAttributeValues::Float32x2(v)) => v[0],
            _ => panic!("expected Float32x2 uv attribute"),
        };
        assert_eq!(first_uv, [0.1, 0.2]);
    }

    #[test]
    fn skinned_prefix_update_writes_only_the_lod_prefix_and_swizzles_unit_normals() {
        let initial = EvaluatedMesh {
            positions: vec![glam::Vec3::ONE; 4],
            normals: vec![glam::Vec3::Z; 4],
            uvs: vec![glam::Vec2::ZERO; 4],
            indices: vec![0, 1, 2, 1, 2, 3],
        };
        let mut mesh = evaluated_mesh_to_bevy_mesh(&initial);
        let positions = [
            glam::Vec3::new(1.0, 2.0, 3.0),
            glam::Vec3::new(4.0, 5.0, 6.0),
        ];
        let normals = [glam::Vec3::X, glam::Vec3::Y];
        assert!(update_bevy_mesh_skinned_prefix_in_place(&mut mesh, &positions, &normals));

        let Some(VertexAttributeValues::Float32x3(pos)) = mesh.attribute(Mesh::ATTRIBUTE_POSITION)
        else {
            panic!("expected Float32x3 position attribute");
        };
        assert_eq!(pos.len(), 4);
        assert_eq!(pos[1], et_to_bevy_pos(positions[1]).to_array());
        // Vertices past the LOD prefix keep their previous contents.
        assert_eq!(pos[3], et_to_bevy_pos(glam::Vec3::ONE).to_array());
        let Some(VertexAttributeValues::Float32x3(nrm)) = mesh.attribute(Mesh::ATTRIBUTE_NORMAL)
        else {
            panic!("expected Float32x3 normal attribute");
        };
        assert_eq!(nrm[0], et_to_bevy_normal(glam::Vec3::X).to_array());
        assert_eq!(nrm[1], et_to_bevy_normal(glam::Vec3::Y).to_array());
        assert_eq!(nrm[2], et_to_bevy_normal(glam::Vec3::Z).to_array());

        // Inputs longer than the mesh (or mismatched) are rejected.
        let too_many = [glam::Vec3::ZERO; 5];
        assert!(!update_bevy_mesh_skinned_prefix_in_place(&mut mesh, &too_many, &too_many));
        assert!(!update_bevy_mesh_skinned_prefix_in_place(&mut mesh, &positions, &normals[..1]));
    }

    #[test]
    fn q3_model_shader_selection_routes_scripted_shaders_to_enhanced_material() {
        let mut lib = ShaderLibrary::new();
        lib.add_script(
            r#"
            models/weapons2/mp40/f_mp40
            {
                cull disable
                {
                    map models/weapons2/mp40/f_mp40.tga
                    blendFunc GL_ONE GL_ONE
                }
            }
            models/players/visor_glass
            {
                surfaceparm trans
                {
                    map models/players/visor.tga
                    blendFunc blend
                    tcMod scroll 0.1 0.0
                }
            }
            models/common/nodraw
            {
                surfaceparm nodraw
            }
            "#,
        );

        let mut meshes = Assets::<Mesh>::default();
        let mut std_mats = Assets::<StandardMaterial>::default();
        let mut q3_mats = Assets::<Q3EnhancedMaterial>::default();
        let mut anims = Q3MaterialAnimations::default();
        let mut images = Assets::<Image>::default();
        let mut textures = TextureCache::default();
        let settings = RenderSettings::default();

        let mut ctx = Q3ModelAssetCtx {
            meshes: &mut meshes,
            materials: &mut std_mats,
            q3_materials: &mut q3_mats,
            material_animations: &mut anims,
            images: &mut images,
            textures: &mut textures,
            vfs: None,
            shaders: Some(&lib),
            settings: &settings,
        };

        // Scripted additive muzzle flash -> Q3EnhancedMaterial with AlphaMode::Add & unlit.
        let flash = model_material_q3(&mut ctx, "models/weapons2/mp40/f_mp40").expect("flash");
        match &flash {
            ModelMaterial::Enhanced(h) => {
                let mat = ctx.q3_materials.get(h).expect("q3 flash mat");
                assert_eq!(mat.base.alpha_mode, AlphaMode::Add);
                assert!(mat.base.unlit);
                assert!(!flash.receives_lightgrid(ctx.materials, ctx.q3_materials));
            }
            ModelMaterial::Standard(_) => panic!("expected Q3EnhancedMaterial for scripted flash"),
        }

        // Scripted blend glass with tcMod -> Q3EnhancedMaterial with AlphaMode::Blend & tc_mod_a.
        let visor = model_material_q3(&mut ctx, "models/players/visor_glass").expect("visor");
        match &visor {
            ModelMaterial::Enhanced(h) => {
                let mat = ctx.q3_materials.get(h).expect("q3 visor mat");
                assert_eq!(mat.base.alpha_mode, AlphaMode::Blend);
                assert!(mat.extension.params.is_animated());
            }
            ModelMaterial::Standard(_) => panic!("expected Q3EnhancedMaterial for scripted visor"),
        }

        // Nodraw shader -> None.
        assert!(model_material_q3(&mut ctx, "models/common/nodraw").is_none());

        // Unscripted bare texture -> StandardMaterial fallback receiving lightgrid.
        let bare = model_material_q3(&mut ctx, "models/props/crate.tga").expect("bare");
        assert!(matches!(bare, ModelMaterial::Standard(_)));
        assert!(bare.receives_lightgrid(ctx.materials, ctx.q3_materials));
    }

    #[test]
    fn identity_tag_converts_to_unit_transform() {
        let tag = TagTransform {
            name: "tag_weapon".to_string(),
            origin: glam::Vec3::new(1.0, 2.0, 3.0),
            axis: glam::Mat3::IDENTITY,
        };
        let tf = tag_transform_to_bevy(&tag);
        assert!((tf.translation - Vec3::new(1.0, 3.0, -2.0)).length() < 1e-5);
        assert!(tf.rotation.is_normalized());
    }
}
