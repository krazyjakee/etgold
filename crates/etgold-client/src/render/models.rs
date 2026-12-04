//! Bevy 0.20 bridge for `.md3`/`.mdc` props/weapons and `.mdm`/`.mdx` skeletal characters.
//!
//! Converts native id Tech 3 Z-up [`EvaluatedMesh`] and [`TagTransform`] outputs from
//! `etgold-models` into Bevy Y-up [`Mesh`] and [`Transform`] instances so characters,
//! weapons, heads, helmets, and backpacks cast real-time CSM shadows and sample the BSP lightgrid.

use bevy::asset::RenderAssetUsages;
use bevy::camera::visibility::NoAutoAabb;
use bevy::ecs::system::SystemParam;
use bevy::light::NotShadowCaster;
use bevy::mesh::{Indices, PrimitiveTopology, VertexAttributeValues};
use bevy::prelude::*;
use bevy::render::render_resource::Face;
use etgold_models::{EvaluatedMesh, Md3Model, MdsModel, SkinMapping, TagPose, TagTransform};
use etgold_shader::ShaderLibrary;
use etgold_vfs::Vfs;

use crate::render::bsp_loader::{
    MapVfsResource, StagedImages, TextureCache, build_model_shader_material, load_shader_textures,
};
use crate::render::coords::{et_to_bevy_normal, et_to_bevy_pos};
use crate::render::lighting::{LightgridLit, LightgridTemplate, multiply_srgb_colors};
use crate::render::material::{
    LightgridVariantKey, ModelMaterialCache, Q3_FLAG_BAKED_LIGHT, Q3_FLAG_ET_GAMMA_LIGHT,
    Q3_FLAG_FULLBRIGHT, Q3_FLAG_IS_EMISSIVE, Q3_FLAG_VERTEX_LIGHT, Q3EnhancedMaterial,
    Q3LightingModel, Q3MaterialAnimations, Q3MaterialBuildInputs, build_q3_enhanced_material,
    lighting_model, plain_q3_material,
};
use crate::render::presets::RenderSettings;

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
    /// Shared model material templates and lightgrid variants. `Some`: every surface
    /// shader resolves to one shared template handle (never mutate it; lightgrid tinting swaps
    /// in [`ModelMaterialCache`] variants). `None`: each call builds a fresh, caller-owned
    /// material (the first-person viewmodel tints its own materials in place).
    pub material_cache: Option<&'a mut ModelMaterialCache>,
}

/// The Bevy asset resources behind a [`Q3ModelAssetCtx`].
#[derive(SystemParam)]
pub struct Q3ModelAssetParams<'w> {
    pub meshes: ResMut<'w, Assets<Mesh>>,
    pub materials: ResMut<'w, Assets<StandardMaterial>>,
    pub q3_materials: ResMut<'w, Assets<Q3EnhancedMaterial>>,
    pub material_animations: ResMut<'w, Q3MaterialAnimations>,
    pub images: ResMut<'w, Assets<Image>>,
    pub textures: ResMut<'w, TextureCache>,
    pub settings: Res<'w, RenderSettings>,
}

impl Q3ModelAssetParams<'_> {
    /// Model asset context over these resources, `vfs` and an optional shared material cache.
    pub fn ctx<'a>(
        &'a mut self,
        vfs: Option<&'a MapVfsResource>,
        material_cache: Option<&'a mut ModelMaterialCache>,
    ) -> Q3ModelAssetCtx<'a> {
        Q3ModelAssetCtx {
            meshes: &mut self.meshes,
            materials: &mut self.materials,
            q3_materials: &mut self.q3_materials,
            material_animations: &mut self.material_animations,
            images: &mut self.images,
            textures: &mut self.textures,
            vfs: vfs.map(|v| &*v.vfs),
            shaders: vfs.map(|v| &*v.shaders),
            settings: &self.settings,
            material_cache,
        }
    }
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

    /// Returns `true` when this material samples a tangent-space normal map or height/POM map
    /// and therefore needs [`Mesh::ATTRIBUTE_TANGENT`] on its mesh (#122).
    #[must_use]
    pub fn needs_tangents(
        &self,
        std_mats: &Assets<StandardMaterial>,
        q3_mats: &Assets<Q3EnhancedMaterial>,
    ) -> bool {
        match self {
            Self::Standard(h) => std_mats
                .get(h)
                .is_some_and(|m| m.normal_map_texture.is_some()),
            Self::Enhanced(h) => q3_mats.get(h).is_some_and(|m| {
                m.base.normal_map_texture.is_some()
                    || m.extension.height_texture.is_some()
                    || (m.extension.params.exp_info.z & super::material::Q3_META_ALLOW_POM) != 0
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

    /// Shared [`ModelMaterialCache`] lightgrid variant of this template: `q3_key` (flat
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

    /// Applies either flat lightgrid tint or directional lightgrid shading to this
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
    /// ancestor carrying [`LightgridLit`].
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

/// Alpha/cull state for an unscripted model surface based on whether its decoded diffuse texture
/// carries any non-opaque pixels (`alpha < 255`).
const fn unscripted_model_alpha_cull(has_alpha: bool) -> (AlphaMode, Option<Face>, bool) {
    if has_alpha {
        (AlphaMode::Mask(0.5), None, true)
    } else {
        (AlphaMode::Opaque, Some(Face::Back), false)
    }
}

/// Build a [`ModelMaterial`] for a model surface shader, routing surfaces whose shader exists in
/// [`ShaderLibrary`] through [`Q3EnhancedMaterial`] (additive muzzle flashes/glows, blend
/// glass/visors, `tcMod`, `rgbGen`, `animMap`) and bare unscripted textures through a neutral
/// [`plain_q3_material`] (shaded like a plain [`StandardMaterial`], plus the Classic preset's
/// in-shader SDR grading). `None` for `nodraw`.
///
/// With [`Q3ModelAssetCtx::material_cache`], the material is built once per shader name and
/// the shared template handle is returned on every later call.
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

/// Decodes (on a background map-load worker) every texture [`model_material_q3`] would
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
        // rather than unlit fullbright vertex light.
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
/// [`plain_q3_material`] of `base`, so it receives the Classic preset's in-shader SDR grading,
/// cached under `key` in [`Q3ModelAssetCtx::material_cache`] when present.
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

/// [`md3_parts_q3`] with an optional `customShader` override, falling back to the model's own
/// surface shaders when the override resolves nothing.
pub fn md3_parts_q3_or_custom(
    model: &Md3Model,
    frame: usize,
    skin: Option<&SkinMapping>,
    custom_shader: Option<&str>,
    ctx: &mut Q3ModelAssetCtx<'_>,
) -> Vec<(Handle<Mesh>, ModelMaterial)> {
    if custom_shader.is_some() {
        let custom: Vec<_> = md3_parts_q3_custom(model, frame, skin, custom_shader, ctx)
            .into_iter()
            .map(|(_, mesh, material)| (mesh, material))
            .collect();
        if !custom.is_empty() {
            return custom;
        }
    }
    md3_parts_q3(model, frame, skin, ctx)
}

/// [`md3_parts_q3`] with an optional `customShader` replacing every surface shader (e.g. the
/// `textures/sfx/construction` blueprint stage), returning each part's surface index too.
/// Custom-shader surfaces carry no `deformVertexes` of their own model shader.
///
/// Meshes are GPU-only (`RENDER_WORLD`) unless their shader deforms vertexes; use
/// [`md3_parts_q3_animated`] for surfaces re-posed on the CPU every frame.
pub fn md3_parts_q3_custom(
    model: &Md3Model,
    frame: usize,
    skin: Option<&SkinMapping>,
    custom_shader: Option<&str>,
    ctx: &mut Q3ModelAssetCtx<'_>,
) -> Vec<(usize, Handle<Mesh>, ModelMaterial)> {
    md3_parts_q3_inner(model, frame, skin, custom_shader, false, ctx)
}

/// [`md3_parts_q3_custom`] for vertex-animated surfaces: every mesh keeps its `MAIN_WORLD` copy so
/// [`update_bevy_mesh_in_place`] can rewrite positions/normals after render-world extraction.
pub fn md3_parts_q3_animated(
    model: &Md3Model,
    frame: usize,
    skin: Option<&SkinMapping>,
    custom_shader: Option<&str>,
    ctx: &mut Q3ModelAssetCtx<'_>,
) -> Vec<(usize, Handle<Mesh>, ModelMaterial)> {
    md3_parts_q3_inner(model, frame, skin, custom_shader, true, ctx)
}

fn md3_parts_q3_inner(
    model: &Md3Model,
    frame: usize,
    skin: Option<&SkinMapping>,
    custom_shader: Option<&str>,
    cpu_mutable: bool,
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
        let has_deform = ctx
            .shaders
            .and_then(|lib| lib.get(shader))
            .is_some_and(|def| !def.deform_vertexes.is_empty());
        let usage = if has_deform || cpu_mutable {
            RenderAssetUsages::MAIN_WORLD | RenderAssetUsages::RENDER_WORLD
        } else {
            RenderAssetUsages::RENDER_WORLD
        };
        let needs_tangents = material.needs_tangents(ctx.materials, ctx.q3_materials);
        let mesh = ctx.meshes.add(evaluated_mesh_to_bevy_mesh_with_options(
            &eval,
            usage,
            true,
            needs_tangents,
        ));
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

/// Registers CPU `deformVertexes` for a model surface mesh whose shader animates its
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
/// [`ModelMaterialCache::placeholder`] when the context carries the cache. Spawn it with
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
/// scales never produce singular or NaN transforms.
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
/// used as a fallback when MikkTSpace encounters degenerate UVs or zero-area triangles.
#[inline]
pub(crate) fn fallback_orthogonal_tangent(normal: Vec3) -> [f32; 4] {
    let n = normal.normalize_or(Vec3::Y);
    let ref_axis = if n.y.abs() < 0.9 { Vec3::Y } else { Vec3::X };
    let t = ref_axis.cross(n).normalize_or(Vec3::X);
    [t.x, t.y, t.z, 1.0]
}

/// Ensures `mesh` carries a valid, finite, non-degenerate [`Mesh::ATTRIBUTE_TANGENT`] attribute
/// matching Bevy's MikkTSpace normal-map convention (`T` along `+dP/du`, `B = w * (N × T)` along
/// `-dP/dv`), replacing any zero/degenerate UV vertices with [`fallback_orthogonal_tangent`].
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

/// Pack triangle indices as [`Indices::U16`] whenever `vertex_count <= u16::MAX` (halving
/// index buffer memory), falling back to [`Indices::U32`] for larger meshes (#122).
#[must_use]
pub(crate) fn build_compact_indices(indices: Vec<u32>, vertex_count: usize) -> Indices {
    let max_u16 = u32::from(u16::MAX);
    if vertex_count <= usize::from(u16::MAX) && indices.iter().all(|&i| i <= max_u16) {
        Indices::U16(indices.into_iter().map(|i| i as u16).collect())
    } else {
        Indices::U32(indices)
    }
}

/// Convert a Z-up [`EvaluatedMesh`] from `etgold-models` into a Bevy Y-up [`Mesh`] with explicit
/// asset usage (`RENDER_WORLD` for static props vs `MAIN_WORLD | RENDER_WORLD` for CPU-mutated
/// meshes), optional compact `Indices::U16`, and optional MikkTSpace tangent generation (#122).
#[must_use]
pub fn evaluated_mesh_to_bevy_mesh_with_options(
    eval: &EvaluatedMesh,
    usage: RenderAssetUsages,
    compact_indices: bool,
    needs_tangents: bool,
) -> Mesh {
    let mut mesh = Mesh::new(PrimitiveTopology::TriangleList, usage);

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

    let vert_count = positions.len();
    let colors = vec![[1.0_f32; 4]; vert_count];
    mesh.insert_attribute(Mesh::ATTRIBUTE_POSITION, positions);
    mesh.insert_attribute(Mesh::ATTRIBUTE_NORMAL, normals);
    mesh.insert_attribute(Mesh::ATTRIBUTE_UV_0, uvs);
    // Unified `VERTEX_COLORS` attribute shares `q3_enhanced.wgsl` pipelines with world batches.
    mesh.insert_attribute(Mesh::ATTRIBUTE_COLOR, colors);
    let mesh_indices = if compact_indices {
        build_compact_indices(indices, vert_count)
    } else {
        Indices::U32(indices)
    };
    mesh.insert_indices(mesh_indices);
    if needs_tangents {
        // Generate MikkTSpace tangents (with orthogonal fallback for degenerate UVs) when the
        // surface's material actually samples a normal or height/POM map.
        ensure_valid_mesh_tangents(&mut mesh);
    }
    mesh
}

/// Convert a static Z-up [`EvaluatedMesh`] into a GPU-only (`RENDER_WORLD`) Bevy Y-up [`Mesh`]
/// with compact [`Indices::U16`] when `verts <= 65535` and normal-map-gated MikkTSpace tangents
/// (#122).
#[must_use]
pub fn evaluated_static_mesh_to_bevy_mesh(eval: &EvaluatedMesh, needs_tangents: bool) -> Mesh {
    evaluated_mesh_to_bevy_mesh_with_options(
        eval,
        RenderAssetUsages::RENDER_WORLD,
        true,
        needs_tangents,
    )
}

/// Convert a Z-up [`EvaluatedMesh`] from `etgold-models` into a compact CPU-skinned Bevy Y-up
/// [`Mesh`] (`MAIN_WORLD | RENDER_WORLD`, [`Indices::U16`] when `verts <= 65535`, omitting
/// constant-white `ATTRIBUTE_COLOR` and stale frame-0 `ATTRIBUTE_TANGENT`: 32 B/vert vs 64 B/vert,
/// #91, #121).
#[must_use]
pub fn evaluated_cpu_skinned_mesh_to_bevy_mesh(eval: &EvaluatedMesh) -> Mesh {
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

    let vert_count = positions.len();
    mesh.insert_attribute(Mesh::ATTRIBUTE_POSITION, positions);
    mesh.insert_attribute(Mesh::ATTRIBUTE_NORMAL, normals);
    mesh.insert_attribute(Mesh::ATTRIBUTE_UV_0, uvs);
    mesh.insert_indices(build_compact_indices(indices, vert_count));
    mesh
}

/// Rebuild a CPU-skinned [`Mesh`]'s index buffer (`Indices::U16` or `Indices::U32`) in place for
/// an `R_MDM` continuous-LOD vertex budget (`lod_verts`), flipping triangle winding to Bevy CCW
/// (#91, #121).
pub fn update_bevy_mesh_skinned_lod_indices(
    mesh: &mut Mesh,
    surface: &etgold_models::MdmSurface,
    lod_verts: usize,
    scratch_indices: &mut Vec<u32>,
) {
    match mesh.indices_mut() {
        Some(Indices::U16(indices)) => {
            etgold_models::lod_indices_into(surface, lod_verts, scratch_indices);
            flip_q3_triangle_winding(scratch_indices);
            indices.clear();
            indices.reserve(scratch_indices.len());
            indices.extend(scratch_indices.iter().map(|&i| i as u16));
        }
        Some(Indices::U32(indices)) => {
            etgold_models::lod_indices_into(surface, lod_verts, indices);
            flip_q3_triangle_winding(indices);
        }
        None => {}
    }
}

/// Convert a Z-up [`EvaluatedMesh`] from `etgold-models` into a CPU-retained Bevy Y-up [`Mesh`]
/// (`MAIN_WORLD | RENDER_WORLD`, `Indices::U32`, with tangents) for CPU-skinned or dynamically
/// mutated models.
#[must_use]
pub fn evaluated_mesh_to_bevy_mesh(eval: &EvaluatedMesh) -> Mesh {
    evaluated_mesh_to_bevy_mesh_with_options(
        eval,
        RenderAssetUsages::MAIN_WORLD | RenderAssetUsages::RENDER_WORLD,
        false,
        true,
    )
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
        // Unit normals: the `et_to_bevy_pos` swizzle skips `et_to_bevy_normal`'s normalisation.
        *dst = et_to_bevy_pos(n).to_array();
    }
    true
}

/// Update an existing Bevy [`Mesh`]'s `ATTRIBUTE_POSITION` and `ATTRIBUTE_NORMAL` vertex buffers
/// in place from `eval`, eliminating per-frame `Mesh` asset allocations and index/UV rebuilds.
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

mod glb_override;
pub use glb_override::{
    ResolvedStaticModel, glb_parts_q3, glb_primitive_to_bevy_mesh,
    glb_primitive_to_bevy_mesh_with_tangents, load_static_model_parts,
};

#[cfg(test)]
mod tests;

#[cfg(test)]
mod static_mesh_tests {
    use super::*;

    fn sample_eval_triangle() -> EvaluatedMesh {
        EvaluatedMesh {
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
        }
    }

    #[test]
    fn static_mesh_uses_render_world_u16_indices_and_gates_tangents() {
        let eval = sample_eval_triangle();
        let plain = evaluated_static_mesh_to_bevy_mesh(&eval, false);
        assert_eq!(plain.asset_usage, RenderAssetUsages::RENDER_WORLD);
        let Some(Indices::U16(plain_idx)) = plain.indices() else {
            panic!("expected U16 indices for plain static mesh");
        };
        assert_eq!(plain_idx, &[0, 2, 1]);
        assert!(plain.attribute(Mesh::ATTRIBUTE_TANGENT).is_none());

        let normal_mapped = evaluated_static_mesh_to_bevy_mesh(&eval, true);
        assert_eq!(normal_mapped.asset_usage, RenderAssetUsages::RENDER_WORLD);
        assert!(matches!(normal_mapped.indices(), Some(Indices::U16(_))));
        assert!(normal_mapped.attribute(Mesh::ATTRIBUTE_TANGENT).is_some());

        // Meshes exceeding u16::MAX vertices fall back cleanly to Indices::U32.
        let large_indices = build_compact_indices(vec![0, 1, 70_000], 70_001);
        let Indices::U32(large_idx) = large_indices else {
            panic!("expected U32 indices when vertex_count exceeds u16::MAX");
        };
        assert_eq!(large_idx, vec![0, 1, 70_000]);

        // GLB primitive conversion also defaults to RENDER_WORLD + U16 + optional tangents.
        let prim = etgold_models::GlbPrimitive {
            node_name: None,
            mesh_name: None,
            material: None,
            positions: eval.positions.clone(),
            normals: eval.normals.clone(),
            uvs: eval.uvs.clone(),
            colors: None,
            indices: vec![0, 1, 2],
        };
        let glb_plain = glb_primitive_to_bevy_mesh_with_tangents(&prim, false);
        assert_eq!(glb_plain.asset_usage, RenderAssetUsages::RENDER_WORLD);
        let Some(Indices::U16(glb_idx)) = glb_plain.indices() else {
            panic!("expected U16 indices for GLB primitive");
        };
        assert_eq!(glb_idx, &[0, 1, 2]);
        assert!(glb_plain.attribute(Mesh::ATTRIBUTE_TANGENT).is_none());

        let glb_normal = glb_primitive_to_bevy_mesh_with_tangents(&prim, true);
        assert!(glb_normal.attribute(Mesh::ATTRIBUTE_TANGENT).is_some());
    }

    #[test]
    fn model_material_needs_tangents_only_for_normal_or_pom_maps() {
        let mut std_mats = Assets::<StandardMaterial>::default();
        let mut q3_mats = Assets::<Q3EnhancedMaterial>::default();
        let mut images = Assets::<Image>::default();
        let dummy_img = images.add(Image::default());

        let std_plain = ModelMaterial::Standard(std_mats.add(StandardMaterial::default()));
        let std_norm = ModelMaterial::Standard(std_mats.add(StandardMaterial {
            normal_map_texture: Some(dummy_img.clone()),
            ..default()
        }));
        assert!(!std_plain.needs_tangents(&std_mats, &q3_mats));
        assert!(std_norm.needs_tangents(&std_mats, &q3_mats));

        let settings = RenderSettings::default();
        let q3_plain_mat = plain_q3_material(StandardMaterial::default(), &settings);
        let q3_plain = ModelMaterial::Enhanced(q3_mats.add(q3_plain_mat));
        let q3_norm_mat = plain_q3_material(
            StandardMaterial {
                normal_map_texture: Some(dummy_img),
                ..default()
            },
            &settings,
        );
        let q3_norm = ModelMaterial::Enhanced(q3_mats.add(q3_norm_mat));
        assert!(!q3_plain.needs_tangents(&std_mats, &q3_mats));
        assert!(q3_norm.needs_tangents(&std_mats, &q3_mats));
    }

    #[test]
    fn cpu_skinned_body_mesh_drops_color_and_stale_tangent_with_u16_indices() {
        let eval = sample_eval_triangle();
        let mesh = evaluated_cpu_skinned_mesh_to_bevy_mesh(&eval);
        assert_eq!(
            mesh.asset_usage,
            RenderAssetUsages::MAIN_WORLD | RenderAssetUsages::RENDER_WORLD
        );
        assert!(mesh.attribute(Mesh::ATTRIBUTE_POSITION).is_some());
        assert!(mesh.attribute(Mesh::ATTRIBUTE_NORMAL).is_some());
        assert!(mesh.attribute(Mesh::ATTRIBUTE_UV_0).is_some());
        assert!(mesh.attribute(Mesh::ATTRIBUTE_COLOR).is_none());
        assert!(mesh.attribute(Mesh::ATTRIBUTE_TANGENT).is_none());
        let Some(Indices::U16(idx)) = mesh.indices() else {
            panic!("expected compact U16 indices for CPU-skinned mesh");
        };
        assert_eq!(idx, &[0, 2, 1]);
    }
}
