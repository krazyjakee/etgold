use bevy::ecs::system::SystemParam;
use bevy::light::NotShadowCaster;
use bevy::prelude::*;
use bevy::render::render_resource::Face;
use etgold_shader::ShaderLibrary;
use etgold_vfs::Vfs;

use crate::render::bsp_loader::{
    MapVfsResource, StagedImages, TextureCache, build_model_shader_material, load_shader_textures,
};
use crate::render::lighting::{LightgridLit, LightgridTemplate, multiply_srgb_colors};
use crate::render::material::{
    LightgridVariantKey, ModelMaterialCache, Q3_EXP_DIR_LIGHTGRID, Q3_FLAG_BAKED_LIGHT,
    Q3_FLAG_ET_GAMMA_LIGHT, Q3_FLAG_FULLBRIGHT, Q3_FLAG_IS_EMISSIVE, Q3_FLAG_VERTEX_LIGHT,
    Q3_META_ALLOW_POM, Q3_META_IS_DYNAMIC_MODEL, Q3EnhancedMaterial, Q3LightingModel,
    Q3MaterialAnimations, Q3MaterialBuildInputs, build_q3_enhanced_material, lighting_model,
    plain_q3_material,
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
    /// and therefore needs [`Mesh::ATTRIBUTE_TANGENT`] on its mesh.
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
                    || (m.extension.params.exp_info.z & Q3_META_ALLOW_POM) != 0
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
                        mat.extension.params.exp_info.x |= Q3_EXP_DIR_LIGHTGRID;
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
                        mat.extension.params.exp_info.x &= !Q3_EXP_DIR_LIGHTGRID;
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

/// Returns `true` when an unscripted texture path belongs to world architecture or static map
/// props whose PBR hints, procedural maps, and cosmetic PBR sidecars should be synthesized via
/// [`ShaderLibrary::default_for_texture`] (while leaving unscripted player/character skins on the
/// matte cloth fallback).
fn is_synthetic_pbr_model_texture(path: &str) -> bool {
    const PREFIXES: [&str; 4] = [
        "textures/",
        "models/mapobjects/",
        "models/furniture/",
        "models/props/",
    ];
    PREFIXES.iter().any(|prefix| {
        path.get(..prefix.len())
            .is_some_and(|head| head.eq_ignore_ascii_case(prefix))
    })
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
        None if is_synthetic_pbr_model_texture(shader_trimmed) => {
            let def = ShaderLibrary::default_for_texture(shader_trimmed);
            load_shader_textures(&def, false, true, vfs, settings, textures, images);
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
    let synthetic_world_tex;
    let is_synthetic_world_tex;
    let shader_def = if let Some(def) = ctx.shaders.and_then(|lib| lib.get(shader_trimmed)) {
        is_synthetic_world_tex = false;
        Some(def)
    } else if is_synthetic_pbr_model_texture(shader_trimmed) {
        // Unscripted world textures (`textures/...`) and map props (`models/mapobjects/...`,
        // `models/furniture/...`, `models/props/...`) derive `PbrSurfaceHint`, cosmetic PBR
        // sidecars, and deblocked procedural maps just like BSP faces instead of falling back
        // to flat matte chalk (`#213`, `#215`).
        synthetic_world_tex = ShaderLibrary::default_for_texture(shader_trimmed);
        is_synthetic_world_tex = true;
        Some(&synthetic_world_tex)
    } else {
        is_synthetic_world_tex = false;
        None
    };

    if let Some(def) = shader_def {
        if def.is_nodraw() {
            return None;
        }
        let synthetic_has_alpha = if is_synthetic_world_tex {
            ctx.vfs.is_some_and(|vfs| {
                ctx.textures
                    .load_diffuse_with_alpha(vfs, ctx.images, shader_trimmed, false)
                    .1
            })
        } else {
            false
        };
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
            mat.extension.params.exp_info.z |= Q3_META_IS_DYNAMIC_MODEL;
            // Dynamic models are never static architectural POM walls.
            mat.extension.params.exp_info.z &= !Q3_META_ALLOW_POM;
            if lighting_model(def, false) == Q3LightingModel::VertexLight {
                mat.base.unlit = false;
                mat.extension.params.flags &=
                    !(Q3_FLAG_VERTEX_LIGHT | Q3_FLAG_BAKED_LIGHT | Q3_FLAG_ET_GAMMA_LIGHT);
            }
            if synthetic_has_alpha {
                let (alpha_mode, cull_mode, double_sided) = unscripted_model_alpha_cull(true);
                mat.base.alpha_mode = alpha_mode;
                mat.base.cull_mode = cull_mode;
                mat.base.double_sided = double_sided;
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
            // dark olive/grey cloth and painted military surfaces in shadow.
            perceptual_roughness: 0.90,
            reflectance: 0.10,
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
