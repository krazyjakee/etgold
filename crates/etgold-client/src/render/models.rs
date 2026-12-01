//! Bevy 0.20 bridge for `.md3`/`.mdc` props/weapons and `.mdm`/`.mdx` skeletal characters
//! (Issues #24, #25, #81, #82).
//!
//! Converts native id Tech 3 Z-up [`EvaluatedMesh`] and [`TagTransform`] outputs from
//! `etgold-models` into Bevy Y-up [`Mesh`] and [`Transform`] instances so characters,
//! weapons, heads, helmets, and backpacks cast real-time CSM shadows and sample the BSP lightgrid.

use bevy::asset::RenderAssetUsages;
use bevy::camera::visibility::NoAutoAabb;
use bevy::light::NotShadowCaster;
use bevy::mesh::{Indices, PrimitiveTopology, VertexAttributeValues};
use bevy::prelude::*;
use bevy::render::render_resource::Face;
use etgold_models::{EvaluatedMesh, Md3Model, MdsModel, SkinMapping, TagPose, TagTransform};
use etgold_shader::ShaderLibrary;
use etgold_vfs::Vfs;

use crate::render::bsp_loader::{
    StagedImages, TextureCache, build_model_shader_material, load_shader_textures,
};
use crate::render::coords::{et_to_bevy_normal, et_to_bevy_pos};
use crate::render::lighting::{LightgridLit, LightgridTemplate, multiply_srgb_colors};
use crate::render::material::{
    LightgridVariantKey, ModelMaterialCache, Q3_FLAG_BAKED_LIGHT, Q3_FLAG_ET_GAMMA_LIGHT,
    Q3_FLAG_FULLBRIGHT, Q3_FLAG_IS_EMISSIVE, Q3_FLAG_VERTEX_LIGHT, Q3EnhancedMaterial,
    Q3LightingModel, Q3MaterialAnimations, Q3MaterialBuildInputs, build_q3_enhanced_material,
    lighting_model, map_alpha_mode, map_cull_mode, plain_q3_material,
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
    /// Shared model material templates and lightgrid variants (#206). `Some`: every surface
    /// shader resolves to one shared template handle (never mutate it; lightgrid tinting swaps
    /// in [`ModelMaterialCache`] variants). `None`: each call builds a fresh, caller-owned
    /// material (the first-person viewmodel tints its own materials in place).
    pub material_cache: Option<&'a mut ModelMaterialCache>,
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

    /// Shared [`ModelMaterialCache`] lightgrid variant of this template (#206): `q3_key` (flat
    /// or Visual Lab directional) for [`Q3EnhancedMaterial`]s, `flat_key` for
    /// [`StandardMaterial`]s (flat tint only). Templates that do not receive lightgrid lighting
    /// are returned unchanged, so identical models in the same lightgrid bucket share handles.
    #[must_use]
    pub fn lightgrid_variant(
        &self,
        flat_key: LightgridVariantKey,
        q3_key: LightgridVariantKey,
        cache: &mut ModelMaterialCache,
        std_mats: &mut Assets<StandardMaterial>,
        q3_mats: &mut Assets<Q3EnhancedMaterial>,
        animations: &mut Q3MaterialAnimations,
    ) -> Self {
        match self {
            Self::Standard(h) => Self::Standard(cache.standard_variant(h, flat_key, std_mats)),
            Self::Enhanced(h) => Self::Enhanced(cache.q3_variant(h, q3_key, q3_mats, animations)),
        }
    }

    /// Turns this (caller-owned, uncached) lit material into a lightgrid-only one, like ET's
    /// first-person weapon (`rgbGen lightingDiffuse` = texture x BSP lightgrid): it is drawn
    /// unlit, so Bevy's sun, ambient and specular no longer apply and
    /// [`Self::apply_lightgrid`] is its only lighting. Under the map sun, PBR specular swamped
    /// the dark stock weapon / glove textures and the hint-derived metallic gun reflected white,
    /// so the viewmodel read as untextured grey.
    pub fn make_lightgrid_only(
        &self,
        std_mats: &mut Assets<StandardMaterial>,
        q3_mats: &mut Assets<Q3EnhancedMaterial>,
    ) {
        match self {
            Self::Standard(h) => {
                if let Some(mut mat) = std_mats.get_mut(h) {
                    mat.unlit = true;
                }
            }
            Self::Enhanced(h) => {
                if let Some(mut mat) = q3_mats.get_mut(h) {
                    mat.base.unlit = true;
                }
            }
        }
    }

    /// Applies either flat lightgrid tint or directional lightgrid shading (`#189`) to this
    /// (caller-owned, uncached, [`Self::make_lightgrid_only`]) material in place.
    pub fn apply_lightgrid(
        &self,
        base_tint: Color,
        tint: Color,
        directional: Option<(Vec3, Vec3, Vec3)>,
        std_mats: &mut Assets<StandardMaterial>,
        q3_mats: &mut Assets<Q3EnhancedMaterial>,
    ) {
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

    /// Spawns a `Mesh3d` + this material under `parent`.
    pub(crate) fn spawn_mesh<'c>(
        &self,
        commands: &'c mut Commands<'_, '_>,
        mesh: Handle<Mesh>,
        local: Transform,
        parent: Entity,
    ) -> EntityCommands<'c> {
        match self {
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
        }
    }

    /// Spawns a child mesh entity using this material under `parent`.
    ///
    /// A [`LightgridLit`] given here samples the lightgrid at the child itself; prefer
    /// [`Self::spawn_lightgrid_child`] with one [`LightgridLit`] on the model root.
    pub fn spawn_child(
        &self,
        commands: &mut Commands,
        mesh: Handle<Mesh>,
        local: Transform,
        parent: Entity,
        shadow_caster: bool,
        lightgrid_lit: Option<LightgridLit>,
    ) -> Entity {
        let mut ec = self.spawn_mesh(commands, mesh, local, parent);
        if !shadow_caster {
            ec.insert(NotShadowCaster);
        }
        if let Some(lit) = lightgrid_lit {
            ec.insert(lit);
        }
        ec.id()
    }

    /// Spawns a child mesh entity with this (shared template) material under `parent`. With
    /// `lightgrid`, the child carries a [`LightgridTemplate`] and its material handle is swapped
    /// for the [`ModelMaterialCache`] variant of the lightgrid bucket sampled once at the nearest
    /// ancestor carrying [`LightgridLit`] (#206).
    pub fn spawn_lightgrid_child(
        &self,
        commands: &mut Commands,
        mesh: Handle<Mesh>,
        local: Transform,
        parent: Entity,
        shadow_caster: bool,
        lightgrid: bool,
    ) -> Entity {
        let mut ec = self.spawn_mesh(commands, mesh, local, parent);
        if !shadow_caster {
            ec.insert(NotShadowCaster);
        }
        if lightgrid {
            ec.insert(LightgridTemplate(self.clone()));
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

/// Alpha/cull state for an unscripted model surface based on whether its decoded diffuse texture
/// carries any non-opaque pixels (`alpha < 255`, #354).
const fn unscripted_model_alpha_cull(has_alpha: bool) -> (AlphaMode, Option<Face>, bool) {
    if has_alpha {
        (AlphaMode::Mask(0.5), None, true)
    } else {
        (AlphaMode::Opaque, Some(Face::Back), false)
    }
}

/// Material for a model surface shader in legacy [`StandardMaterial`] pipelines (`None` for
/// `nodraw`), honouring Q3 shader blend/cull/fullbright directives when present in `ShaderLibrary`.
pub fn model_material(
    ctx: &mut ModelAssetCtx<'_>,
    shader: &str,
) -> Option<Handle<StandardMaterial>> {
    let texture = resolve_model_texture(ctx.shaders, shader)?;
    let (base_color_texture, has_alpha) = match ctx.vfs {
        Some(vfs) => {
            let (handle, has_alpha) = ctx
                .textures
                .load_diffuse_with_alpha(vfs, ctx.images, &texture, false);
            (Some(handle), has_alpha)
        }
        None => (None, false),
    };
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
        let (alpha_mode, cull_mode, double_sided) = unscripted_model_alpha_cull(has_alpha);
        (alpha_mode, cull_mode, double_sided, false, Color::WHITE)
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
/// glass/visors, `tcMod`, `rgbGen`, `animMap`) and bare unscripted textures through a neutral
/// [`plain_q3_material`] (shaded like a plain [`StandardMaterial`], plus the Classic preset's
/// in-shader SDR grading, #208). `None` for `nodraw`.
///
/// With [`Q3ModelAssetCtx::material_cache`], the material is built once per shader name and
/// the shared template handle is returned on every later call (#206).
pub fn model_material_q3(ctx: &mut Q3ModelAssetCtx<'_>, shader: &str) -> Option<ModelMaterial> {
    let shader_trimmed = shader.trim();
    if shader_trimmed.is_empty() {
        return None;
    }
    if let Some(cache) = ctx.material_cache.as_deref() {
        if let Some(handle) = cache.q3_template(shader_trimmed) {
            return Some(ModelMaterial::Enhanced(handle));
        }
        if let Some(handle) = cache.standard_template(shader_trimmed) {
            return Some(ModelMaterial::Standard(handle));
        }
    }
    let material = build_model_material_q3(ctx, shader_trimmed)?;
    if let Some(cache) = ctx.material_cache.as_deref_mut() {
        match &material {
            ModelMaterial::Enhanced(h) => cache.insert_q3_template(shader_trimmed, h.clone()),
            ModelMaterial::Standard(h) => cache.insert_standard_template(shader_trimmed, h.clone()),
        }
    }
    Some(material)
}

/// Decodes (on a background map-load worker, #211) every texture [`model_material_q3`] would
/// load for the model surface `shader`, into `textures` / `images`.
pub fn prewarm_model_shader_textures(
    shader: &str,
    vfs: &Vfs,
    shaders: &ShaderLibrary,
    settings: &RenderSettings,
    textures: &mut TextureCache,
    images: &mut StagedImages,
) {
    let shader_trimmed = shader.trim();
    if shader_trimmed.is_empty() {
        return;
    }
    match shaders.get(shader_trimmed) {
        Some(def) if def.is_nodraw() => {}
        Some(def) => {
            load_shader_textures(def, false, true, vfs, settings, textures, images);
        }
        None => {
            textures.load_diffuse(vfs, images, shader_trimmed, false);
        }
    }
}

/// Uncached body of [`model_material_q3`] for a trimmed, non-empty shader name.
fn build_model_material_q3(
    ctx: &mut Q3ModelAssetCtx<'_>,
    shader_trimmed: &str,
) -> Option<ModelMaterial> {
    if let Some(def) = ctx.shaders.and_then(|lib| lib.get(shader_trimmed)) {
        if def.is_nodraw() {
            return None;
        }
        let handle = if let Some(vfs) = ctx.vfs {
            build_model_shader_material(
                def,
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

        // Dynamic models (`.md3`/`.mdc`/`.mdm`) do not carry BSP lightmaps or baked world
        // vertex colours (`Mesh::ATTRIBUTE_COLOR` is absent/white): switch every `VertexLight`
        // shader (`implicitMap`, `rgbGen vertex`, `rgbGen exactVertex`, e.g. `c_box_allied`,
        // `blitz_sd_arches`, `jagdpanther_additions_des_s`) to real-time + BSP lightgrid lighting
        // rather than unlit fullbright vertex light (#317).
        if let Some(mut mat) = ctx.q3_materials.get_mut(&handle) {
            mat.extension.params.exp_info.z |= super::material::Q3_META_IS_DYNAMIC_MODEL;
            // Dynamic models are never static architectural POM walls.
            mat.extension.params.exp_info.z &= !super::material::Q3_META_ALLOW_POM;
            if lighting_model(def, false) == Q3LightingModel::VertexLight {
                mat.base.unlit = false;
                mat.extension.params.flags &=
                    !(Q3_FLAG_VERTEX_LIGHT | Q3_FLAG_BAKED_LIGHT | Q3_FLAG_ET_GAMMA_LIGHT);
            }
        }
        return Some(ModelMaterial::Enhanced(handle));
    }

    let (base_color_texture, has_alpha) = match ctx.vfs {
        Some(vfs) => {
            let (handle, has_alpha) =
                ctx.textures
                    .load_diffuse_with_alpha(vfs, ctx.images, shader_trimmed, false);
            (Some(handle), has_alpha)
        }
        None => (None, false),
    };
    let (alpha_mode, cull_mode, double_sided) = unscripted_model_alpha_cull(has_alpha);
    let handle = ctx.q3_materials.add(plain_q3_material(
        StandardMaterial {
            base_color_texture,
            alpha_mode,
            cull_mode,
            double_sided,
            // Unscripted model skins (character uniforms, faces, matte props) should not carry
            // Bevy's default 0.5 dielectric reflectance, which adds a milky Fresnel haze over
            // dark olive/grey cloth and painted military surfaces.
            perceptual_roughness: 0.90,
            reflectance: 0.20,
            ..default()
        },
        ctx.settings,
    ));
    Some(ModelMaterial::Enhanced(handle))
}

/// Shared flat-coloured model material (e.g. the per-team player capsule fallback): a
/// [`plain_q3_material`] of `base`, so it receives the Classic preset's in-shader SDR grading
/// (#208), cached under `key` in [`Q3ModelAssetCtx::material_cache`] when present (#206).
pub fn plain_model_material(
    ctx: &mut Q3ModelAssetCtx<'_>,
    key: &str,
    base: StandardMaterial,
) -> ModelMaterial {
    if let Some(handle) = ctx
        .material_cache
        .as_deref()
        .and_then(|cache| cache.q3_template(key))
    {
        return ModelMaterial::Enhanced(handle);
    }
    let handle = ctx.q3_materials.add(plain_q3_material(base, ctx.settings));
    if let Some(cache) = ctx.material_cache.as_deref_mut() {
        cache.insert_q3_template(key, handle.clone());
    }
    ModelMaterial::Enhanced(handle)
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
    md3_parts_q3_custom(model, frame, skin, None, ctx)
        .into_iter()
        .map(|(_, mesh, material)| (mesh, material))
        .collect()
}

/// [`md3_parts_q3`] with an optional `customShader` replacing every surface shader (e.g. the
/// `textures/sfx/construction` blueprint stage), returning each part's surface index too.
/// Custom-shader surfaces carry no `deformVertexes` of their own model shader.
pub fn md3_parts_q3_custom(
    model: &Md3Model,
    frame: usize,
    skin: Option<&SkinMapping>,
    custom_shader: Option<&str>,
    ctx: &mut Q3ModelAssetCtx<'_>,
) -> Vec<(usize, Handle<Mesh>, ModelMaterial)> {
    let mut parts = Vec::new();
    for idx in 0..model.surfaces.len() {
        let frame = frame.min(model.surfaces[idx].num_frames.saturating_sub(1));
        let Ok(eval) = model.evaluate_surface(idx, frame, frame, 0.0) else {
            continue;
        };
        // `nodraw` surfaces stay hidden under a custom shader too.
        let Some(shader) = model.resolve_shader(idx, skin) else {
            continue;
        };
        let shader = custom_shader.unwrap_or(shader);
        let Some(material) = model_material_q3(ctx, shader) else {
            continue;
        };
        let mesh = ctx.meshes.add(evaluated_mesh_to_bevy_mesh(&eval));
        register_model_deform(ctx, Some(shader), &mesh, &eval);
        parts.push((idx, mesh, material));
    }
    parts
}

/// Marker component attached to mesh entities whose [`Mesh3d`] asset has registered CPU
/// `deformVertexes` in [`Q3MaterialAnimations::model_deforms`], so
/// [`crate::render::bsp_loader::update_q3_deforms_system`] only checks deformed model entities
/// instead of scanning every `Mesh3d` in the world.
#[derive(Component, Debug, Clone, Copy, Default)]
pub struct HasModelDeform;

/// Attaches [`HasModelDeform`] (plus conservative [`bevy::camera::primitives::Aabb`] and
/// [`NoAutoAabb`]) to `entity` when `mesh` has registered CPU `deformVertexes` in `animations`.
pub fn tag_model_deform_entity(
    commands: &mut Commands,
    entity: Entity,
    mesh: &Handle<Mesh>,
    animations: &Q3MaterialAnimations,
) {
    if let Some(deform) = animations.model_deforms.get(&mesh.id()) {
        let mut ec = commands.entity(entity);
        ec.insert(HasModelDeform);
        if let Some(aabb) = deform.surface.conservative_aabb() {
            ec.insert((aabb, NoAutoAabb));
        }
    }
}

/// Registers CPU `deformVertexes` (#283) for a model surface mesh whose shader animates its
/// vertices (e.g. `models/mapobjects/cmarker/cflag_*` checkpoint flags).
fn register_model_deform(
    ctx: &mut Q3ModelAssetCtx<'_>,
    shader: Option<&str>,
    mesh: &Handle<Mesh>,
    eval: &EvaluatedMesh,
) {
    let Some(def) = shader.and_then(|name| ctx.shaders.and_then(|lib| lib.get(name))) else {
        return;
    };
    if let Some(surface) = crate::render::bsp_loader::Q3DeformedSurface::for_model(
        &def.deform_vertexes,
        &eval.positions,
        &eval.normals,
        &eval.uvs,
    ) {
        ctx.material_animations.register_model_deform(mesh, surface);
    }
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

/// The "ERROR" marker quad + material for models that failed to load (#27): the single shared
/// [`ModelMaterialCache::placeholder`] when the context carries the cache (#206). Spawn it with
/// [`super::missing_model::spawn_missing_model_marker`].
pub fn missing_model_placeholder(
    ctx: &mut Q3ModelAssetCtx<'_>,
) -> (Handle<Mesh>, Handle<StandardMaterial>) {
    if let Some(cache) = ctx.material_cache.as_deref_mut() {
        return cache.placeholder(ctx.meshes, ctx.materials, ctx.images);
    }
    ModelMaterialCache::default().placeholder(ctx.meshes, ctx.materials, ctx.images)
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
///
/// Non-finite or near-zero (`< 1e-4`) components fall back to `1.0` so untrusted server/model
/// scales never produce singular or NaN transforms (#361).
#[must_use]
pub fn et_scale_to_bevy(scale: glam::Vec3) -> Vec3 {
    let sanitize = |v: f32| {
        let a = v.abs();
        if a.is_finite() && a >= 1e-4 { a } else { 1.0 }
    };
    Vec3::new(sanitize(scale.x), sanitize(scale.z), sanitize(scale.y))
}

/// Reverse id Tech 3 / W:ET clockwise (`CW`) triangle winding to Bevy's counter-clockwise (`CCW`)
/// front-face convention in place (`[i0, i1, i2]` -> `[i0, i2, i1]`).
///
/// Quake 3 / W:ET `.md3`, `.mdc`, `.mdm`, and `.mds` models are authored with CW front faces
/// (the stock renderer calls `glCullFace(GL_FRONT)`). Because [`et_to_bevy_pos`] is a proper
/// rotation (`det = +1`), keeping raw model indices makes single-sided `CullMode::Front`
/// materials cull the outer shell and render vehicles, props, and characters inside out.
pub fn flip_q3_triangle_winding(indices: &mut [u32]) {
    for tri in indices.as_chunks_mut::<3>().0 {
        tri.swap(1, 2);
    }
}

/// Computes a finite, unit-length tangent orthogonal to `normal` with positive handedness (`+1.0`),
/// used as a fallback when MikkTSpace encounters degenerate UVs or zero-area triangles (`#14`).
#[inline]
pub(crate) fn fallback_orthogonal_tangent(normal: Vec3) -> [f32; 4] {
    let n = normal.normalize_or(Vec3::Y);
    let ref_axis = if n.y.abs() < 0.9 { Vec3::Y } else { Vec3::X };
    let t = ref_axis.cross(n).normalize_or(Vec3::X);
    [t.x, t.y, t.z, 1.0]
}

/// Ensures `mesh` carries a valid, finite, non-degenerate [`Mesh::ATTRIBUTE_TANGENT`] attribute
/// matching Bevy's MikkTSpace normal-map convention (`T` along `+dP/du`, `B = w * (N × T)` along
/// `-dP/dv`), replacing any zero/degenerate UV vertices with [`fallback_orthogonal_tangent`] (`#14`).
pub(crate) fn ensure_valid_mesh_tangents(mesh: &mut Mesh) {
    let normals: Vec<Vec3> = match mesh.attribute(Mesh::ATTRIBUTE_NORMAL) {
        Some(VertexAttributeValues::Float32x3(ns)) => ns
            .iter()
            .map(|&n| Vec3::from_array(n).normalize_or(Vec3::Y))
            .collect(),
        _ => return,
    };
    let vert_count = normals.len();
    if vert_count == 0 {
        return;
    }

    let _ = mesh.generate_tangents();
    if let Some(VertexAttributeValues::Float32x4(tangents)) =
        mesh.attribute_mut(Mesh::ATTRIBUTE_TANGENT)
        && tangents.len() == vert_count
    {
        for (dst, &n) in tangents.iter_mut().zip(&normals) {
            let t = Vec3::new(dst[0], dst[1], dst[2]);
            let w = dst[3];
            let valid = t.is_finite()
                && w.is_finite()
                && w.abs() >= 0.5
                && t.length_squared() >= 1e-6
                && t.cross(n).length_squared() >= 1e-6;
            if !valid {
                *dst = fallback_orthogonal_tangent(n);
            }
        }
        return;
    }

    let fallback: Vec<[f32; 4]> = normals
        .into_iter()
        .map(fallback_orthogonal_tangent)
        .collect();
    mesh.insert_attribute(Mesh::ATTRIBUTE_TANGENT, fallback);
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
    let mut indices = eval.indices.clone();
    flip_q3_triangle_winding(&mut indices);

    let colors = vec![[1.0_f32; 4]; positions.len()];
    mesh.insert_attribute(Mesh::ATTRIBUTE_POSITION, positions);
    mesh.insert_attribute(Mesh::ATTRIBUTE_NORMAL, normals);
    mesh.insert_attribute(Mesh::ATTRIBUTE_UV_0, uvs);
    // Unified `VERTEX_COLORS` attribute shares `q3_enhanced.wgsl` pipelines with world batches.
    mesh.insert_attribute(Mesh::ATTRIBUTE_COLOR, colors);
    mesh.insert_indices(Indices::U32(indices));
    // Generate MikkTSpace tangents (with orthogonal fallback for degenerate UVs) so MD3/MDC/MDS
    // props and weapons support tangent-space normal maps (`#14`).
    ensure_valid_mesh_tangents(&mut mesh);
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
    if count == 0 {
        return true;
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
    let raw_translation = et_to_bevy_pos(tag.origin);
    let translation = if raw_translation.is_finite() {
        raw_translation
    } else {
        Vec3::ZERO
    };
    // Transform the 3 basis columns from ET Z-up to Bevy Y-up:
    // ET forward (+X), left (+Y), up (+Z) -> Bevy basis columns.
    let col_x = et_to_bevy_normal(tag.axis.x_axis);
    let col_y = et_to_bevy_normal(tag.axis.z_axis);
    let col_z = -et_to_bevy_normal(tag.axis.y_axis);
    let rot_mat = Mat3::from_cols(col_x, col_y, col_z);
    let rotation = if rot_mat.determinant() > f32::EPSILON {
        Vec4::from(Quat::from_mat3(&rot_mat))
            .try_normalize()
            .map_or(Quat::IDENTITY, Quat::from_vec4)
    } else {
        Quat::IDENTITY
    };
    Transform {
        translation,
        rotation,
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
        // Q3/W:ET CW model winding is flipped to Bevy CCW front-face winding.
        let Some(Indices::U32(indices)) = mesh.indices() else {
            panic!("expected U32 indices");
        };
        assert_eq!(indices, &[0, 2, 1]);
    }

    #[test]
    fn evaluated_mesh_flips_q3_cw_triangles_to_outward_ccw_winding() {
        // A Z-up triangle facing +Z with Q3 CW winding: (0,0,0), (0,1,0), (1,0,0).
        // Cross((p1-p0), (p2-p0)) = (0,1,0) x (1,0,0) = (0,0,-1) (opposite normal +Z).
        // After CW->CCW flip and et_to_bevy_pos, the Bevy geometric normal must align with +Y.
        let eval = EvaluatedMesh {
            positions: vec![
                glam::Vec3::new(0.0, 0.0, 0.0),
                glam::Vec3::new(0.0, 1.0, 0.0),
                glam::Vec3::new(1.0, 0.0, 0.0),
            ],
            normals: vec![glam::Vec3::Z; 3],
            uvs: vec![glam::Vec2::ZERO; 3],
            indices: vec![0, 1, 2],
        };
        let mesh = evaluated_mesh_to_bevy_mesh(&eval);
        let Some(VertexAttributeValues::Float32x3(pos)) = mesh.attribute(Mesh::ATTRIBUTE_POSITION)
        else {
            panic!("positions");
        };
        let Some(Indices::U32(idx)) = mesh.indices() else {
            panic!("indices");
        };
        let p0 = Vec3::from_array(pos[idx[0] as usize]);
        let p1 = Vec3::from_array(pos[idx[1] as usize]);
        let p2 = Vec3::from_array(pos[idx[2] as usize]);
        let geom_n = (p1 - p0).cross(p2 - p0).normalize();
        assert!(
            geom_n.dot(Vec3::Y) > 0.99,
            "expected outward +Y CCW normal, got {geom_n:?}"
        );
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
        assert!(update_bevy_mesh_skinned_prefix_in_place(
            &mut mesh, &positions, &normals
        ));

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
        assert!(!update_bevy_mesh_skinned_prefix_in_place(
            &mut mesh, &too_many, &too_many
        ));
        assert!(!update_bevy_mesh_skinned_prefix_in_place(
            &mut mesh,
            &positions,
            &normals[..1]
        ));
    }

    #[test]
    fn md3_surfaces_with_deform_shaders_register_model_deforms() {
        use etgold_models::{Md3Frame, Md3Shader, Md3Surface, Md3Vertex};
        let mut lib = ShaderLibrary::new();
        lib.add_script(
            r"
            models/mapobjects/cmarker/cflag_axis
            {
                cull disable
                deformVertexes wave 194 sin 0 3 0 0.4
                {
                    map models/mapobjects/cmarker/cflag_axis.tga
                    rgbGen lightingDiffuse
                }
            }
            models/mapobjects/cmarker/pole
            {
                { map models/mapobjects/cmarker/pole.tga }
            }
            ",
        );
        let surface = |name: &str, shader: &str| Md3Surface {
            name: name.to_owned(),
            flags: 0,
            num_frames: 1,
            num_verts: 3,
            shaders: vec![Md3Shader {
                name: shader.to_owned(),
                shader_index: 0,
            }],
            triangles: vec![[0, 1, 2]],
            uvs: vec![[0.0, 0.0], [1.0, 0.0], [0.0, 1.0]],
            vertices: [[0, 0, 0], [640, 0, 0], [0, 0, 640]]
                .map(|xyz| Md3Vertex {
                    xyz,
                    normal_encoded: 0,
                })
                .to_vec(),
        };
        let model = Md3Model {
            name: "flag".to_owned(),
            flags: 0,
            num_tags: 0,
            frames: vec![Md3Frame {
                mins: glam::Vec3::ZERO,
                maxs: glam::Vec3::splat(10.0),
                local_origin: glam::Vec3::ZERO,
                radius: 10.0,
                name: "frame0".to_owned(),
            }],
            tag_names: Vec::new(),
            tag_poses: Vec::new(),
            surfaces: vec![
                surface("flag", "models/mapobjects/cmarker/cflag_axis"),
                surface("pole", "models/mapobjects/cmarker/pole"),
            ],
        };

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
            material_cache: None,
        };
        let parts = md3_parts_q3(&model, 0, None, &mut ctx);
        assert_eq!(parts.len(), 2);
        // Only the waving flag surface is driven by the CPU deform system.
        assert_eq!(anims.model_deforms.len(), 1);
        let deform = anims
            .model_deforms
            .get(&parts[0].0.id())
            .expect("flag surface registered");
        assert_eq!(deform.surface.et_positions.len(), 3);
        assert!(!anims.model_deforms.contains_key(&parts[1].0.id()));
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
            material_cache: None,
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

        // Unscripted bare texture -> neutral plain Q3 material (StandardMaterial look plus SDR
        // grading) receiving lightgrid; opaque back-face culled without alpha pixels (#354).
        let bare = model_material_q3(&mut ctx, "models/props/crate.tga").expect("bare");
        match &bare {
            ModelMaterial::Enhanced(h) => {
                let mat = ctx.q3_materials.get(h).expect("plain mat");
                assert_eq!(mat.base.alpha_mode, AlphaMode::Opaque);
                assert_eq!(mat.base.cull_mode, Some(Face::Back));
                assert!(!mat.base.double_sided);
                assert_eq!(mat.extension.params.layers[0].modes.z, 0);
            }
            ModelMaterial::Standard(_) => panic!("expected plain Q3EnhancedMaterial"),
        }
        assert!(bare.receives_lightgrid(ctx.materials, ctx.q3_materials));

        // Without a cache every call builds a fresh, caller-owned material.
        let again = model_material_q3(&mut ctx, "models/props/crate.tga").expect("bare");
        assert!(!same_material(&bare, &again));
    }

    fn same_material(a: &ModelMaterial, b: &ModelMaterial) -> bool {
        match (a, b) {
            (ModelMaterial::Standard(a), ModelMaterial::Standard(b)) => a == b,
            (ModelMaterial::Enhanced(a), ModelMaterial::Enhanced(b)) => a == b,
            _ => false,
        }
    }

    #[test]
    fn cached_model_materials_share_templates_variants_and_placeholder() {
        let mut lib = ShaderLibrary::new();
        lib.add_script(
            r#"
            models/players/body
            {
                {
                    map models/players/body.tga
                    rgbGen lightingDiffuse
                }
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
        let mut cache = ModelMaterialCache::default();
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
            material_cache: Some(&mut cache),
        };

        // Every instance / LOD of the same surface shader resolves to one template handle
        // (case- and slash-insensitive), without building a new asset.
        let a = model_material_q3(&mut ctx, "models/players/body").expect("body");
        let assets_after_first = ctx.q3_materials.len();
        let b = model_material_q3(&mut ctx, " Models\\Players\\BODY ").expect("body");
        assert!(same_material(&a, &b));
        assert_eq!(ctx.q3_materials.len(), assets_after_first);
        let bare = model_material_q3(&mut ctx, "models/props/crate.tga").expect("bare");
        let bare_again = model_material_q3(&mut ctx, "models/props/crate.tga").expect("bare");
        assert!(same_material(&bare, &bare_again));
        assert!(!same_material(&a, &bare));

        // Per-team capsule materials are cached per key.
        let axis = plain_model_material(&mut ctx, "*capsule/axis", StandardMaterial::default());
        let axis2 = plain_model_material(&mut ctx, "*capsule/axis", StandardMaterial::default());
        let allies = plain_model_material(&mut ctx, "*capsule/allies", StandardMaterial::default());
        assert!(same_material(&axis, &axis2));
        assert!(!same_material(&axis, &allies));

        // One shared missing-model placeholder.
        let (mesh1, mat1) = missing_model_placeholder(&mut ctx);
        let (mesh2, mat2) = missing_model_placeholder(&mut ctx);
        assert_eq!((mesh1, mat1), (mesh2, mat2));

        // Lightgrid variants are shared per bucket and never mutate the template.
        let ModelMaterial::Enhanced(template) = a.clone() else {
            panic!("expected Q3EnhancedMaterial template");
        };
        let template_color = ctx.q3_materials.get(&template).unwrap().base.base_color;
        let key = LightgridVariantKey::flat(Color::srgb(0.5, 0.25, 0.25));
        let cache = ctx.material_cache.as_deref_mut().expect("cache");
        let v1 = a.lightgrid_variant(
            key,
            key,
            cache,
            ctx.materials,
            ctx.q3_materials,
            ctx.material_animations,
        );
        let v2 = b.lightgrid_variant(
            key,
            key,
            cache,
            ctx.materials,
            ctx.q3_materials,
            ctx.material_animations,
        );
        assert!(same_material(&v1, &v2));
        assert!(!same_material(&v1, &a));
        assert_eq!(
            ctx.q3_materials.get(&template).unwrap().base.base_color,
            template_color
        );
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

    #[test]
    fn unscripted_model_materials_use_opaque_unless_texture_has_alpha() {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("etgold_models_alpha_{unique}"));
        let dir = root.join("etmain/models/props");
        std::fs::create_dir_all(&dir).expect("create temp vfs dir");

        let opaque_img = image::RgbaImage::from_pixel(2, 2, image::Rgba([120, 140, 100, 255]));
        opaque_img
            .save(dir.join("opaque_crate.png"))
            .expect("write opaque png");
        let mut cutout_img = image::RgbaImage::from_pixel(2, 2, image::Rgba([80, 160, 60, 255]));
        cutout_img.put_pixel(0, 0, image::Rgba([0, 0, 0, 0]));
        cutout_img
            .save(dir.join("leaf_cutout.png"))
            .expect("write cutout png");

        let vfs =
            Vfs::mount(etgold_vfs::VfsConfig::new(&root, "", "etmain")).expect("mount temp VFS");
        let mut meshes = Assets::<Mesh>::default();
        let mut std_mats = Assets::<StandardMaterial>::default();
        let mut q3_mats = Assets::<Q3EnhancedMaterial>::default();
        let mut anims = Q3MaterialAnimations::default();
        let mut images = Assets::<Image>::default();
        let mut textures = TextureCache::default();
        let settings = RenderSettings::default();

        {
            let mut ctx = Q3ModelAssetCtx {
                meshes: &mut meshes,
                materials: &mut std_mats,
                q3_materials: &mut q3_mats,
                material_animations: &mut anims,
                images: &mut images,
                textures: &mut textures,
                vfs: Some(&vfs),
                shaders: None,
                settings: &settings,
                material_cache: None,
            };
            let ModelMaterial::Enhanced(opaque_h) =
                model_material_q3(&mut ctx, "models/props/opaque_crate").expect("opaque q3")
            else {
                panic!("expected Enhanced");
            };
            let opaque_mat = ctx.q3_materials.get(&opaque_h).expect("opaque mat");
            assert_eq!(opaque_mat.base.alpha_mode, AlphaMode::Opaque);
            assert_eq!(opaque_mat.base.cull_mode, Some(Face::Back));
            assert!(!opaque_mat.base.double_sided);

            let ModelMaterial::Enhanced(cutout_h) =
                model_material_q3(&mut ctx, "models/props/leaf_cutout").expect("cutout q3")
            else {
                panic!("expected Enhanced");
            };
            let cutout_mat = ctx.q3_materials.get(&cutout_h).expect("cutout mat");
            assert_eq!(cutout_mat.base.alpha_mode, AlphaMode::Mask(0.5));
            assert_eq!(cutout_mat.base.cull_mode, None);
            assert!(cutout_mat.base.double_sided);
        }

        {
            let mut ctx = ModelAssetCtx {
                meshes: &mut meshes,
                materials: &mut std_mats,
                images: &mut images,
                textures: &mut textures,
                vfs: Some(&vfs),
                shaders: None,
            };
            let opaque_std =
                model_material(&mut ctx, "models/props/opaque_crate").expect("opaque std");
            let opaque_mat = ctx.materials.get(&opaque_std).expect("opaque std mat");
            assert_eq!(opaque_mat.alpha_mode, AlphaMode::Opaque);
            assert_eq!(opaque_mat.cull_mode, Some(Face::Back));
            assert!(!opaque_mat.double_sided);

            let cutout_std =
                model_material(&mut ctx, "models/props/leaf_cutout").expect("cutout std");
            let cutout_mat = ctx.materials.get(&cutout_std).expect("cutout std mat");
            assert_eq!(cutout_mat.alpha_mode, AlphaMode::Mask(0.5));
            assert_eq!(cutout_mat.cull_mode, None);
            assert!(cutout_mat.double_sided);
        }

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn scale_and_tag_pose_sanitize_non_finite_and_degenerate_inputs() {
        assert_eq!(
            et_scale_to_bevy(glam::Vec3::new(f32::NAN, f32::INFINITY, 0.0)),
            Vec3::ONE
        );
        assert_eq!(
            et_scale_to_bevy(glam::Vec3::new(1e-6, -2.5, 3.0)),
            Vec3::new(1.0, 3.0, 2.5)
        );

        let bad_tag = TagPose {
            origin: glam::Vec3::new(f32::NAN, f32::INFINITY, 5.0),
            axis: glam::Mat3::from_cols(
                glam::Vec3::splat(f32::NAN),
                glam::Vec3::ZERO,
                glam::Vec3::splat(f32::INFINITY),
            ),
        };
        let tf = tag_pose_to_bevy(&bad_tag);
        assert_eq!(tf.translation, Vec3::ZERO);
        assert_eq!(tf.rotation, Quat::IDENTITY);
        assert!(tf.translation.is_finite() && tf.rotation.is_finite());
    }

    #[test]
    fn evaluated_mesh_generates_mikktspace_tangents_with_consistent_handedness_and_fallback() {
        // Standard UV orientation on a +Z (Bevy +Y) face with Q3 CW indices `[0, 1, 2]`:
        // +U maps to +X (Bevy +X), +V maps to -Y (Bevy +Z), so `-dP/dv = (0, 0, -1)`.
        let standard = EvaluatedMesh {
            positions: vec![
                glam::Vec3::new(0.0, 0.0, 0.0),
                glam::Vec3::new(10.0, 0.0, 0.0),
                glam::Vec3::new(0.0, -10.0, 0.0),
            ],
            normals: vec![glam::Vec3::Z; 3],
            uvs: vec![
                glam::Vec2::new(0.0, 0.0),
                glam::Vec2::new(1.0, 0.0),
                glam::Vec2::new(0.0, 1.0),
            ],
            indices: vec![0, 1, 2],
        };
        let mesh = evaluated_mesh_to_bevy_mesh(&standard);
        let Some(VertexAttributeValues::Float32x4(tangents)) =
            mesh.attribute(Mesh::ATTRIBUTE_TANGENT)
        else {
            panic!("MD3/MDC mesh must include ATTRIBUTE_TANGENT");
        };
        assert_eq!(tangents.len(), 3);
        for &t in tangents {
            let dir = Vec3::new(t[0], t[1], t[2]);
            assert!((dir.length() - 1.0).abs() < 1e-4, "unit tangent: {t:?}");
            assert!(dir.dot(Vec3::Y).abs() < 1e-4, "orthogonal to +Y: {t:?}");
            assert!(dir.dot(Vec3::X) > 0.99, "aligned with +dP/du: {t:?}");
            let bitangent = Vec3::Y.cross(dir) * t[3];
            assert!(
                bitangent.dot(Vec3::NEG_Z) > 0.99,
                "Bevy bitangent B = w*(N×T) must align with -dP/dv (-Z), got {bitangent:?} (w={})",
                t[3]
            );
        }

        // Mirrored V (`+V` along Bevy `-Z`, `-dP/dv = +Z`) flips handedness `w` to -1.0.
        let mirrored = EvaluatedMesh {
            uvs: vec![
                glam::Vec2::new(0.0, 0.0),
                glam::Vec2::new(1.0, 0.0),
                glam::Vec2::new(0.0, -1.0),
            ],
            ..standard.clone()
        };
        let mirrored_mesh = evaluated_mesh_to_bevy_mesh(&mirrored);
        let Some(VertexAttributeValues::Float32x4(m_tangents)) =
            mirrored_mesh.attribute(Mesh::ATTRIBUTE_TANGENT)
        else {
            panic!("mirrored mesh tangents");
        };
        for &t in m_tangents {
            let dir = Vec3::new(t[0], t[1], t[2]);
            let bitangent = Vec3::Y.cross(dir) * t[3];
            assert!(
                bitangent.dot(Vec3::Z) > 0.99,
                "mirrored UV bitangent must align with -dP/dv (+Z), got {bitangent:?} (w={})",
                t[3]
            );
        }

        // Degenerate zero-area UVs must still yield finite, unit, orthogonal fallback tangents.
        let degenerate = EvaluatedMesh {
            uvs: vec![glam::Vec2::ZERO; 3],
            ..standard
        };
        let degen_mesh = evaluated_mesh_to_bevy_mesh(&degenerate);
        let Some(VertexAttributeValues::Float32x4(d_tangents)) =
            degen_mesh.attribute(Mesh::ATTRIBUTE_TANGENT)
        else {
            panic!("degenerate mesh fallback tangents");
        };
        assert_eq!(d_tangents.len(), 3);
        for &t in d_tangents {
            let dir = Vec3::new(t[0], t[1], t[2]);
            assert!(dir.is_finite() && t[3].is_finite());
            assert!((dir.length() - 1.0).abs() < 1e-4);
            assert!(dir.dot(Vec3::Y).abs() < 1e-4);
            assert!((t[3].abs() - 1.0).abs() < 1e-4);
        }
    }
}
