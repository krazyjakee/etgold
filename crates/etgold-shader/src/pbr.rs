//! Automatic PBR surface material hint derivation for ETGold's `Q3EnhancedMaterial`.

mod rules;
#[cfg(test)]
mod tests;

use crate::ir::{BlendFunc, MapSource, ShaderDef, SurfaceParms, TcGen};

use rules::{
    StemTokens, TF_EMISSIVE, TF_GLASS, TF_ICE_NON_WATER, TF_LAVA, TF_PUDDLE, TF_SLIME, TF_WATER,
    classify_from_stem_tokens, classify_from_surface_parms, lookup_dir_family,
    lookup_priority_prefix,
};

/// Coarse physical material family derived for a Quake 3 / W:ET shader.
///
/// Drives base PBR scalars ([`PbrSurfaceHint`]) as well as per-class procedural normal strength,
/// roughness bounds, and cavity AO modulation when no hand-authored PBR sidecar textures exist.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum MaterialClass {
    /// Unpainted structural steel, iron, girders, grates, railings, and pipes.
    BareMetal,
    /// Polished metal, chrome, brass, gold, or environment-mapped bare metal.
    Chrome,
    /// Painted military armor, vehicle hulls, and blued/parkerized weapon finishes (dielectric
    /// satin-matte finish).
    PaintedArmor,
    /// Weathered concrete, plaster, stucco, tiles, roofs, and bunker/town walls.
    WeatheredConcrete,
    /// Rough sandstone, quarry rock, cliff faces, cobblestone, brick, and castle stone.
    RoughStone,
    /// Rain-slicked stone, wet cobblestone, wet asphalt, and damp masonry.
    WetStone,
    /// Dry timber, planks, crates, wooden doors, and furniture.
    DryWood,
    /// Packed or fresh snow surfaces.
    Snow,
    /// Frozen lakes and slick ice sheets.
    Ice,
    /// Loose dirt, sand, gravel, mud, rubble, and dry roads.
    DirtSand,
    /// Grass, foliage, leaves, bushes, and hedges.
    GrassFoliage,
    /// Cloth, flags, banners, carpets, canvas, sandbags, and uniforms.
    Cloth,
    /// Translucent glass panes and windows.
    Glass,
    /// Reflective animated water surfaces.
    Water,
    /// Acid / toxic slime liquids.
    Slime,
    /// Molten lava / magma surfaces.
    Lava,
    /// Unclassified matte dielectric fallback.
    #[default]
    Generic,
}

impl MaterialClass {
    /// Base `(roughness, metallic, reflectance)` scalars for this physical material family.
    #[must_use]
    pub const fn base_pbr(self) -> (f32, f32, f32) {
        match self {
            Self::BareMetal => (0.48, 0.78, 0.50),
            Self::Chrome => (0.20, 0.92, 0.72),
            Self::PaintedArmor => (0.72, 0.0, 0.14),
            Self::WeatheredConcrete => (0.82, 0.0, 0.24),
            Self::RoughStone => (0.88, 0.0, 0.16),
            Self::WetStone => (0.30, 0.0, 0.50),
            Self::DryWood => (0.84, 0.0, 0.18),
            Self::Snow => (0.84, 0.0, 0.26),
            Self::Ice => (0.14, 0.0, 0.60),
            Self::DirtSand => (0.92, 0.0, 0.08),
            Self::GrassFoliage => (0.92, 0.0, 0.06),
            Self::Cloth => (0.92, 0.0, 0.08),
            Self::Glass => (0.06, 0.05, 0.75),
            Self::Water => (0.08, 0.0, 0.55),
            Self::Slime => (0.25, 0.0, 0.45),
            Self::Lava => (0.45, 0.0, 0.35),
            Self::Generic => (0.82, 0.0, 0.28),
        }
    }

    /// Physical `(min, max)` perceptual roughness bounds used for procedural roughness synthesis.
    #[must_use]
    pub const fn roughness_range(self) -> (f32, f32) {
        match self {
            Self::BareMetal => (0.34, 0.62),
            Self::Chrome => (0.10, 0.28),
            Self::PaintedArmor => (0.58, 0.84),
            Self::WeatheredConcrete => (0.70, 0.92),
            Self::RoughStone => (0.82, 0.96),
            Self::WetStone => (0.15, 0.45),
            Self::DryWood => (0.64, 0.88),
            Self::Snow => (0.76, 0.94),
            Self::Ice => (0.09, 0.24),
            Self::DirtSand => (0.82, 0.97),
            Self::GrassFoliage => (0.80, 0.96),
            Self::Cloth => (0.85, 0.98),
            Self::Glass => (0.06, 0.16),
            Self::Water => (0.08, 0.16),
            Self::Slime => (0.16, 0.38),
            Self::Lava => (0.35, 0.65),
            Self::Generic => (0.66, 0.94),
        }
    }

    /// Per-class gradient multiplier for multi-scale procedural tangent-space normal maps.
    ///
    /// Gives crisp mortar and rock relief on stone/brick/wood, subtle grain on painted armor and
    /// snow, and minimal noise on smooth glass, ice, and polished chrome.
    #[must_use]
    pub const fn normal_strength(self) -> f32 {
        match self {
            Self::BareMetal => 0.75,
            Self::Chrome => 0.30,
            Self::PaintedArmor => 0.55,
            Self::WeatheredConcrete => 1.45,
            Self::RoughStone => 1.65,
            Self::WetStone => 1.10,
            Self::DryWood => 1.25,
            Self::Snow => 0.85,
            Self::Ice => 0.30,
            Self::DirtSand => 1.25,
            Self::GrassFoliage => 0.75,
            Self::Cloth => 0.65,
            Self::Glass => 0.10,
            Self::Water => 0.20,
            Self::Slime => 0.35,
            Self::Lava => 0.70,
            Self::Generic => 1.05,
        }
    }

    /// Indirect cavity ambient occlusion strength derived from broad-vs-fine luminance dips.
    #[must_use]
    pub const fn cavity_ao_strength(self) -> f32 {
        match self {
            Self::BareMetal => 0.28,
            Self::Chrome => 0.10,
            Self::PaintedArmor => 0.25,
            Self::WeatheredConcrete => 0.52,
            Self::RoughStone => 0.58,
            Self::WetStone => 0.35,
            Self::DryWood => 0.45,
            Self::Snow => 0.32,
            Self::Ice => 0.10,
            Self::DirtSand => 0.45,
            Self::GrassFoliage => 0.32,
            Self::Cloth => 0.28,
            Self::Glass | Self::Water => 0.0,
            Self::Slime => 0.10,
            Self::Lava => 0.15,
            Self::Generic => 0.36,
        }
    }
}

/// Physically-based rendering material hints automatically derived from Quake 3 / W:ET
/// `SurfaceParms`, shader naming conventions, and render stages.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PbrSurfaceHint {
    /// Perceptual roughness in `[0.0, 1.0]` (`0.0` = mirror smooth, `1.0` = completely matte).
    pub roughness: f32,
    /// Metallic factor in `[0.0, 1.0]` (`0.0` = dielectric, `1.0` = bare metal).
    pub metallic: f32,
    /// Dielectric specular reflectance in `[0.0, 1.0]`.
    pub reflectance: f32,
    /// True if this shader represents a water/liquid surface.
    pub is_water: bool,
    /// True if this shader represents a glass/window surface.
    pub is_glass: bool,
    /// True if this shader emits light (surfacelight, lava, or post-light additive glow stage).
    pub is_emissive: bool,
    /// Coarse physical material class used for procedural PBR map synthesis.
    pub material_class: MaterialClass,
}

impl Default for PbrSurfaceHint {
    fn default() -> Self {
        Self {
            roughness: 0.80,
            metallic: 0.0,
            reflectance: 0.35,
            is_water: false,
            is_glass: false,
            is_emissive: false,
            material_class: MaterialClass::Generic,
        }
    }
}

impl PbrSurfaceHint {
    /// Automatically derive PBR material hints from a compiled [`ShaderDef`].
    #[must_use]
    pub fn derive(shader: &ShaderDef) -> Self {
        derive_pbr_hint(shader)
    }
}

/// Automatically derive [`PbrSurfaceHint`] from a shader's [`SurfaceParms`], name, and stages.
#[must_use]
pub fn derive_pbr_hint(shader: &ShaderDef) -> PbrSurfaceHint {
    let parms = shader.surface_parms;
    let name = shader.name.as_str();
    let diffuse_path = primary_material_texture(shader);
    let shader_stem = filename_stem(name);
    let diffuse_stem = diffuse_path.map(filename_stem);
    let tokens = StemTokens::from_stems(shader_stem, diffuse_stem);
    let is_sky = parms.contains(SurfaceParms::SKY) || shader.sky_parms.is_some();

    let is_lava = parms.contains(SurfaceParms::LAVA) || tokens.has(TF_LAVA);
    let is_slime = parms.contains(SurfaceParms::SLIME) || tokens.has(TF_SLIME);

    let is_puddle = tokens.has(TF_PUDDLE);
    let is_ice_or_non_water = parms.contains(SurfaceParms::SLICK)
        || parms.contains(SurfaceParms::GLASS)
        || shader.polygon_offset
        || is_puddle
        || tokens.has(TF_ICE_NON_WATER);

    // Name heuristics only classify surfaces whose base stage is actually see-through:
    // an opaque shader merely *named* `water` / `glass` — or an opaque envmap base stage with a
    // masked diffuse overlay like `blitz_sd_windows` (`GL_ONE GL_ONE_MINUS_SRC_ALPHA`) — must not
    // be forced translucent and tinted.
    let primary_stage = shader
        .stages
        .iter()
        .find(|s| !matches!(s.map, Some(MapSource::Lightmap)));
    let base_is_translucent = primary_stage.is_some_and(|s| {
        s.blend_func
            .is_some_and(|b| b.is_translucent() && !b.is_filter())
    });
    let see_through = parms.contains(SurfaceParms::TRANSLUCENT) || base_is_translucent;

    let is_water = parms.contains(SurfaceParms::WATER)
        || (!is_lava
            && !is_slime
            && !is_ice_or_non_water
            && see_through
            && (tokens.has(TF_WATER)
                || has_dir_segment(name, &["liquids", "liquids_sd"])
                || diffuse_path.is_some_and(|p| has_dir_segment(p, &["liquids", "liquids_sd"]))));

    let is_glass = parms.contains(SurfaceParms::GLASS) || (see_through && tokens.has(TF_GLASS));

    let has_env_map = shader
        .stages
        .iter()
        .any(|s| matches!(s.tc_gen, TcGen::Environment));

    // Multi-stage shaders whose opaque Stage 0 is an envmap with an alpha-masked diffuse coat
    // layered on top (`churchill_flat`, `mg42turret`, `blitz_sd_windows`, `road_puddle1`) already
    // composite their own selective specular reflection in the shader; keep the overall surface
    // satin-matte rather than chrome.
    let envmap_under_diffuse_coat = has_env_map
        && primary_stage.is_some_and(|s| matches!(s.tc_gen, TcGen::Environment))
        && shader.stages.iter().skip(1).any(|s| {
            !matches!(s.map, Some(MapSource::Lightmap))
                && s.blend_func
                    .is_some_and(|b| b.is_translucent() && !b.is_additive() && !b.is_filter())
        });

    let has_additive_glow = has_additive_glow_stage(shader);
    let has_emissive_name = tokens.has(TF_EMISSIVE) || has_dir_segment(name, &["lights"]);

    let is_emissive = !is_sky
        && (is_lava
            || shader.surface_light.is_some_and(|v| v > 0.0)
            || (!is_water && !is_glass && has_additive_glow)
            || has_emissive_name);

    let (material_class, roughness, metallic, reflectance) = classify_material(
        parms,
        name,
        diffuse_path,
        tokens,
        is_water,
        is_glass,
        is_slime,
        is_lava,
        is_puddle,
        has_env_map,
        envmap_under_diffuse_coat,
    );

    PbrSurfaceHint {
        roughness: roughness.clamp(0.0, 1.0),
        metallic: metallic.clamp(0.0, 1.0),
        reflectance: reflectance.clamp(0.0, 1.0),
        is_water,
        is_glass,
        is_emissive,
        material_class,
    }
}

/// Returns `true` if `shader` contains a genuine post-light, unmasked additive glow stage.
///
/// Pre-mask or pre-lightmap additive specular/reflection stages (such as Radar's `road_puddle1`,
/// `road_bigpuddle`, `metal_wet1`, `metal_wet2`, or environment-mapped specular overlays like
/// `envmap_gold.tga`) do NOT represent whole-surface emission.
fn has_additive_glow_stage(shader: &ShaderDef) -> bool {
    shader.stages.iter().enumerate().any(|(idx, stage)| {
        if !stage.blend_func.is_some_and(BlendFunc::is_additive) {
            return false;
        }
        if matches!(stage.map, Some(MapSource::Lightmap)) {
            return false;
        }
        if matches!(stage.tc_gen, TcGen::Environment) {
            return false;
        }
        // Only unmasked post-light additive passes count as emissive glow. If any subsequent
        // stage is a lightmap, multiplicative filter, opaque layer, or alpha-blended diffuse coat,
        // this additive pass is composited in albedo/reflection space instead of emitting light.
        let masked_or_lit_after = shader.stages[idx + 1..].iter().any(|later| {
            matches!(later.map, Some(MapSource::Lightmap))
                || !later.blend_func.is_some_and(BlendFunc::is_additive)
        });
        !masked_or_lit_after
    })
}

#[allow(clippy::too_many_arguments)]
fn classify_material(
    parms: SurfaceParms,
    name: &str,
    diffuse_path: Option<&str>,
    tokens: StemTokens,
    is_water: bool,
    is_glass: bool,
    is_slime: bool,
    is_lava: bool,
    is_puddle: bool,
    has_env_map: bool,
    envmap_under_diffuse_coat: bool,
) -> (MaterialClass, f32, f32, f32) {
    // 1. Liquids and translucent glass.
    let class_from_liquid = if is_water {
        Some(MaterialClass::Water)
    } else if is_glass {
        Some(MaterialClass::Glass)
    } else if is_slime {
        Some(MaterialClass::Slime)
    } else if is_lava {
        Some(MaterialClass::Lava)
    } else {
        None
    };
    if let Some(class) = class_from_liquid {
        let (r, m, f) = class.base_pbr();
        return (class, r, m, f);
    }

    // 2. Explicit mapmaker-authored `SurfaceParms` always take precedence over path heuristics.
    if let Some(class) =
        classify_from_surface_parms(parms, tokens, has_env_map, envmap_under_diffuse_coat)
    {
        let (r, m, f) = class.base_pbr();
        return (class, r, m, f);
    }

    // 3. Multi-stage puddle/road envmap coats (e.g. `textures/radar/road_puddle1` and
    // `road_bigpuddle`): keep matte road roughness outside the puddle alpha mask so rectangular
    // puddle brushes blend seamlessly into surrounding road brushes without a sheen seam.
    if is_puddle && envmap_under_diffuse_coat {
        return (MaterialClass::WeatheredConcrete, 0.80, 0.0, 0.35);
    }

    // 4. High-priority curated stock overrides (camouflaged military vehicles, gold bars).
    if let Some(class) = lookup_priority_prefix(name, diffuse_path) {
        let (r, m, f) = class.base_pbr();
        return (class, r, m, f);
    }

    // 5. Filename-token classification on the shader's final path segment and primary diffuse
    // texture stem (never arbitrary substrings of parent map folder names like `mp_railgun`).
    if let Some(class) = classify_from_stem_tokens(tokens, has_env_map, envmap_under_diffuse_coat) {
        let (r, m, f) = class.base_pbr();
        return (class, r, m, f);
    }

    // 6. Curated stock `pak0.pk3` directory-family fallbacks (checked on both shader path and
    // primary diffuse texture path).
    if let Some(class) = lookup_dir_family(name, diffuse_path) {
        let (r, m, f) = class.base_pbr();
        return (class, r, m, f);
    }

    // 7. Stage-only envmap fallback vs. generic matte dielectric.
    if envmap_under_diffuse_coat {
        (MaterialClass::Generic, 0.62, 0.0, 0.38)
    } else if has_env_map {
        (MaterialClass::BareMetal, 0.28, 0.25, 0.60)
    } else {
        let (r, m, f) = MaterialClass::Generic.base_pbr();
        (MaterialClass::Generic, r, m, f)
    }
}

/// Returns the primary material diffuse texture path, skipping `$lightmap` and `tcGen environment`
/// reflection stages (e.g. `envmap_radar.tga`) so multi-stage shaders inspect their actual surface
/// texture (`road_puddle1.tga`, `metal_ref1.tga`, `snow_var01_big.tga`).
fn primary_material_texture(shader: &ShaderDef) -> Option<&str> {
    shader.primary_material_texture()
}

/// Extracts the filename stem (final path segment with common image extensions stripped).
fn filename_stem(path: &str) -> &str {
    let trimmed = path.trim_matches(|c| c == '/' || c == '\\');
    let last = trimmed.rsplit(['/', '\\']).next().unwrap_or(trimmed);
    match last.rsplit_once('.') {
        Some((stem, ext))
            if ext.eq_ignore_ascii_case("tga")
                || ext.eq_ignore_ascii_case("jpg")
                || ext.eq_ignore_ascii_case("jpeg")
                || ext.eq_ignore_ascii_case("png")
                || ext.eq_ignore_ascii_case("webp")
                || ext.eq_ignore_ascii_case("dds")
                || ext.eq_ignore_ascii_case("bmp") =>
        {
            stem
        }
        _ => last,
    }
}

/// Returns `true` if any non-final directory segment of `path` matches one of `segments`
/// case-insensitively.
fn has_dir_segment(path: &str, segments: &[&str]) -> bool {
    let trimmed = path.trim_matches(|c| c == '/' || c == '\\');
    let mut parts = trimmed.split(['/', '\\']).peekable();
    while let Some(part) = parts.next() {
        if parts.peek().is_none() {
            break;
        }
        if segments.iter().any(|seg| part.eq_ignore_ascii_case(seg)) {
            return true;
        }
    }
    false
}
