//! Automatic PBR surface material hint derivation for ETGold's `Q3EnhancedMaterial`.

use crate::ir::{BlendFunc, MapSource, ShaderDef, SurfaceParms, TcGen};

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
            Self::BareMetal => (0.36, 0.82, 0.60),
            Self::Chrome => (0.20, 0.92, 0.72),
            Self::PaintedArmor => (0.72, 0.0, 0.28),
            Self::WeatheredConcrete => (0.80, 0.0, 0.35),
            Self::RoughStone => (0.88, 0.0, 0.32),
            Self::WetStone => (0.30, 0.0, 0.50),
            Self::DryWood => (0.76, 0.0, 0.34),
            Self::Snow => (0.84, 0.0, 0.32),
            Self::Ice => (0.14, 0.0, 0.60),
            Self::DirtSand => (0.90, 0.0, 0.25),
            Self::GrassFoliage => (0.88, 0.0, 0.24),
            Self::Cloth => (0.92, 0.0, 0.20),
            Self::Glass => (0.06, 0.05, 0.75),
            Self::Water => (0.08, 0.0, 0.55),
            Self::Slime => (0.25, 0.0, 0.45),
            Self::Lava => (0.45, 0.0, 0.35),
            Self::Generic => (0.80, 0.0, 0.35),
        }
    }

    /// Physical `(min, max)` perceptual roughness bounds used for procedural roughness synthesis.
    #[must_use]
    pub const fn roughness_range(self) -> (f32, f32) {
        match self {
            Self::BareMetal => (0.22, 0.48),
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

/// Curated stock `pak0.pk3` path prefixes whose material family overrides generic filename tokens
/// (e.g. camouflaged military vehicles and dark blued/parkerized WWII weapons whose shaders
/// already composite selective `envmap_slate` highlights over dark diffuse coats).
const STOCK_PRIORITY_PREFIXES: &[(&str, MaterialClass)] = &[
    ("models/mapobjects/tanks_sd/", MaterialClass::PaintedArmor),
    ("models/mapobjects/blitz_sd/", MaterialClass::PaintedArmor),
    ("models/mapobjects/vehicles/", MaterialClass::PaintedArmor),
    ("models/weapons2/", MaterialClass::PaintedArmor),
    ("models/multiplayer/gold/", MaterialClass::Chrome),
];

/// Curated stock `pak0.pk3` texture/model directory families used as a fallback when neither
/// explicit `SurfaceParms` nor filename tokens identify a more specific material.
///
/// Must stay sorted lexicographically by prefix for binary search in [`lookup_dir_family`].
/// Every entry has exactly two `/`-terminated ASCII lowercase segments of length at most
/// [`MAX_DIR_FAMILY_PREFIX_LEN`].
const STOCK_DIR_FAMILIES: &[(&str, MaterialClass)] = &[
    ("models/characters/", MaterialClass::Cloth),
    ("models/foliage/", MaterialClass::GrassFoliage),
    ("models/furniture/", MaterialClass::DryWood),
    ("models/players/", MaterialClass::Cloth),
    ("textures/assault/", MaterialClass::WeatheredConcrete),
    ("textures/assault_rock/", MaterialClass::RoughStone),
    ("textures/battery_wall/", MaterialClass::WeatheredConcrete),
    ("textures/broken_castle/", MaterialClass::RoughStone),
    ("textures/bunker_sd/", MaterialClass::WeatheredConcrete),
    ("textures/castle_door/", MaterialClass::DryWood),
    ("textures/castle_wall/", MaterialClass::RoughStone),
    ("textures/castle_wood/", MaterialClass::DryWood),
    ("textures/cathedrale_wall/", MaterialClass::RoughStone),
    ("textures/chat_wood/", MaterialClass::DryWood),
    ("textures/chateau/", MaterialClass::RoughStone),
    ("textures/desert_sd/", MaterialClass::DirtSand),
    ("textures/doors/", MaterialClass::DryWood),
    ("textures/egypt_door_sd/", MaterialClass::DryWood),
    ("textures/egypt_floor_sd/", MaterialClass::RoughStone),
    ("textures/egypt_trim_sd/", MaterialClass::RoughStone),
    ("textures/egypt_walls_sd/", MaterialClass::RoughStone),
    ("textures/egypt_walls_xp/", MaterialClass::RoughStone),
    ("textures/egypt_wood_sd/", MaterialClass::DryWood),
    ("textures/factory_sd/", MaterialClass::WeatheredConcrete),
    ("textures/forest_sd/", MaterialClass::DirtSand),
    ("textures/graveyard/", MaterialClass::RoughStone),
    ("textures/metal_misc/", MaterialClass::BareMetal),
    ("textures/metals_sd/", MaterialClass::BareMetal),
    ("textures/miltary_wall/", MaterialClass::WeatheredConcrete),
    ("textures/occult/", MaterialClass::RoughStone),
    ("textures/rubble/", MaterialClass::DirtSand),
    ("textures/seawall_wall/", MaterialClass::WeatheredConcrete),
    ("textures/sleepy/", MaterialClass::WeatheredConcrete),
    ("textures/snow/", MaterialClass::Snow),
    ("textures/snow_sd/", MaterialClass::Snow),
    ("textures/stone/", MaterialClass::RoughStone),
    ("textures/temperate_sd/", MaterialClass::DirtSand),
    ("textures/terrain/", MaterialClass::DirtSand),
    ("textures/tobruk_roof_sd/", MaterialClass::WeatheredConcrete),
    ("textures/tobruk_wall_sd/", MaterialClass::WeatheredConcrete),
    ("textures/town_floor/", MaterialClass::WeatheredConcrete),
    ("textures/town_roof/", MaterialClass::WeatheredConcrete),
    ("textures/town_wall/", MaterialClass::WeatheredConcrete),
    ("textures/town_wood/", MaterialClass::DryWood),
    ("textures/tree/", MaterialClass::GrassFoliage),
    ("textures/village/", MaterialClass::WeatheredConcrete),
    (
        "textures/village_interior/",
        MaterialClass::WeatheredConcrete,
    ),
    ("textures/wood/", MaterialClass::DryWood),
    ("textures/xlab_floor/", MaterialClass::WeatheredConcrete),
    ("textures/xlab_wall/", MaterialClass::WeatheredConcrete),
];

/// Maximum byte length of any prefix in [`STOCK_DIR_FAMILIES`].
const MAX_DIR_FAMILY_PREFIX_LEN: usize = 26;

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

fn classify_from_surface_parms(
    parms: SurfaceParms,
    tokens: StemTokens,
    has_env_map: bool,
    envmap_under_diffuse_coat: bool,
) -> Option<MaterialClass> {
    if parms.contains(SurfaceParms::SLICK) {
        return Some(MaterialClass::Ice);
    }
    if parms.contains(SurfaceParms::METALSTEPS) {
        let is_chrome = (has_env_map && !envmap_under_diffuse_coat) || tokens.has(TF_CHROME);
        return Some(if is_chrome {
            MaterialClass::Chrome
        } else {
            MaterialClass::BareMetal
        });
    }
    if parms.contains(SurfaceParms::SNOWSTEPS) {
        return Some(MaterialClass::Snow);
    }
    if parms.contains(SurfaceParms::WOODSTEPS) {
        return Some(MaterialClass::DryWood);
    }
    if parms.contains(SurfaceParms::GRASSSTEPS) {
        return Some(MaterialClass::GrassFoliage);
    }
    if parms.intersects(SurfaceParms::GRAVELSTEPS | SurfaceParms::RUBBLESTEPS) {
        return Some(MaterialClass::DirtSand);
    }
    if parms.contains(SurfaceParms::CARPETSTEPS) {
        return Some(MaterialClass::Cloth);
    }
    if parms.contains(SurfaceParms::STONESTEPS) {
        return Some(MaterialClass::RoughStone);
    }
    if parms.contains(SurfaceParms::ROOFSTEPS) {
        return Some(MaterialClass::WeatheredConcrete);
    }
    None
}

const TF_LAVA: u32 = 1 << 0;
const TF_SLIME: u32 = 1 << 1;
const TF_PUDDLE: u32 = 1 << 2;
const TF_ICE_NON_WATER: u32 = 1 << 3;
const TF_WATER: u32 = 1 << 4;
const TF_GLASS: u32 = 1 << 5;
const TF_EMISSIVE: u32 = 1 << 6;
const TF_PAINTED_ARMOR: u32 = 1 << 7;
const TF_CHROME: u32 = 1 << 8;
const TF_BARE_METAL: u32 = 1 << 9;
const TF_ICE: u32 = 1 << 10;
const TF_SNOW: u32 = 1 << 11;
const TF_WET: u32 = 1 << 12;
const TF_WOOD: u32 = 1 << 13;
const TF_GRASS: u32 = 1 << 14;
const TF_CLOTH: u32 = 1 << 15;
const TF_DIRT_SAND: u32 = 1 << 16;
const TF_ROUGH_STONE: u32 = 1 << 17;
const TF_CONCRETE: u32 = 1 << 18;
const TF_GENERIC_TERRAIN: u32 = 1 << 19;

/// Maximum byte length of any ASCII lowercase keyword in [`KEYWORD_FLAGS`].
const MAX_KEYWORD_LEN: usize = 14;

/// Sorted ASCII lowercase keyword-to-bitmask table searched once per stem token via binary search.
const KEYWORD_FLAGS: &[(&str, u32)] = &[
    ("acid", TF_SLIME),
    ("afloor", TF_CONCRETE),
    ("alu", TF_BARE_METAL),
    ("aluminium", TF_BARE_METAL),
    ("aluminum", TF_BARE_METAL),
    ("ametal", TF_BARE_METAL),
    ("armor", TF_PAINTED_ARMOR),
    ("armour", TF_PAINTED_ARMOR),
    ("ash", TF_DIRT_SAND),
    ("asphalt", TF_CONCRETE),
    ("atruss", TF_BARE_METAL),
    ("awall", TF_CONCRETE),
    ("bags", TF_CLOTH),
    ("banner", TF_CLOTH),
    ("banners", TF_CLOTH),
    ("barb", TF_BARE_METAL),
    ("bark", TF_WOOD),
    ("barrel", TF_BARE_METAL),
    ("barrels", TF_BARE_METAL),
    ("bars", TF_BARE_METAL),
    ("beam", TF_WOOD),
    ("beams", TF_WOOD),
    ("bedlinen", TF_CLOTH),
    ("bedlinenpillow", TF_CLOTH),
    ("bench", TF_WOOD),
    ("bigblock", TF_ROUGH_STONE),
    ("bigpuddle", TF_PUDDLE | TF_DIRT_SAND),
    ("bigrock", TF_ROUGH_STONE),
    ("blitz", TF_PAINTED_ARMOR),
    ("block", TF_ROUGH_STONE),
    ("board", TF_WOOD),
    ("boards", TF_WOOD),
    ("boots", TF_CLOTH),
    ("borderroad", TF_DIRT_SAND),
    ("boulder", TF_ROUGH_STONE),
    ("branch", TF_GRASS),
    ("branches", TF_GRASS),
    ("brass", TF_CHROME),
    ("brick", TF_ROUGH_STONE),
    ("bricks", TF_ROUGH_STONE),
    ("bricktrim", TF_ROUGH_STONE),
    ("bronze", TF_CHROME),
    ("bulb", TF_EMISSIVE),
    ("bulbs", TF_EMISSIVE),
    ("bunker", TF_CONCRETE),
    ("bunkertrim", TF_CONCRETE),
    ("bunkerwall", TF_CONCRETE),
    ("bush", TF_GRASS),
    ("bushes", TF_GRASS),
    ("cable", TF_BARE_METAL),
    ("cables", TF_BARE_METAL),
    ("canvas", TF_CLOTH),
    ("carpet", TF_CLOTH),
    ("castle", TF_ROUGH_STONE),
    ("cathedral", TF_ROUGH_STONE),
    ("cathedrale", TF_ROUGH_STONE),
    ("ceiling", TF_CONCRETE),
    ("cement", TF_CONCRETE),
    ("chain", TF_BARE_METAL),
    ("chains", TF_BARE_METAL),
    ("chair", TF_WOOD),
    ("chrome", TF_CHROME),
    ("churchill", TF_PAINTED_ARMOR),
    ("chwood", TF_WOOD),
    ("cinder", TF_DIRT_SAND),
    ("cliff", TF_ROUGH_STONE),
    ("cloth", TF_CLOTH),
    ("coal", TF_DIRT_SAND),
    ("cobble", TF_ROUGH_STONE),
    ("cobblestone", TF_ROUGH_STONE),
    ("column", TF_ROUGH_STONE),
    ("concrete", TF_CONCRETE),
    ("copper", TF_CHROME),
    ("crate", TF_WOOD),
    ("crates", TF_WOOD),
    ("ctrim", TF_CONCRETE),
    ("curb", TF_CONCRETE),
    ("curtain", TF_CLOTH),
    ("curtains", TF_CLOTH),
    ("cwood", TF_WOOD),
    ("damp", TF_WET),
    ("debri", TF_DIRT_SAND),
    ("debris", TF_DIRT_SAND),
    ("desk", TF_WOOD),
    ("dirt", TF_DIRT_SAND),
    ("door", TF_WOOD),
    ("doors", TF_WOOD),
    ("duct", TF_BARE_METAL),
    ("ducts", TF_BARE_METAL),
    ("dust", TF_DIRT_SAND),
    ("dusty", TF_DIRT_SAND),
    ("earth", TF_DIRT_SAND),
    ("fabric", TF_CLOTH),
    ("fern", TF_GRASS),
    ("ferns", TF_GRASS),
    ("fire", TF_EMISSIVE),
    ("flag", TF_CLOTH),
    ("flags", TF_CLOTH),
    ("flagstone", TF_ROUGH_STONE),
    ("flame", TF_EMISSIVE),
    ("flames", TF_EMISSIVE),
    ("floor", TF_CONCRETE),
    ("floorboard", TF_WOOD),
    ("foliage", TF_GRASS),
    ("frost", TF_ICE),
    ("generator", TF_BARE_METAL),
    ("girder", TF_BARE_METAL),
    ("girders", TF_BARE_METAL),
    ("glacier", TF_ICE),
    ("glass", TF_GLASS),
    ("glow", TF_EMISSIVE),
    ("gold", TF_CHROME),
    ("granite", TF_ROUGH_STONE),
    ("grass", TF_GRASS),
    ("grassfoliage", TF_GRASS),
    ("grate", TF_BARE_METAL),
    ("grates", TF_BARE_METAL),
    ("grave", TF_ROUGH_STONE),
    ("gravel", TF_DIRT_SAND),
    ("graveyard", TF_ROUGH_STONE),
    ("grill", TF_BARE_METAL),
    ("grille", TF_BARE_METAL),
    ("ground", TF_GENERIC_TERRAIN),
    ("guardh", TF_CONCRETE),
    ("guardrail", TF_BARE_METAL),
    ("guardrails", TF_BARE_METAL),
    ("halftrack", TF_PAINTED_ARMOR),
    ("handrail", TF_BARE_METAL),
    ("handrails", TF_BARE_METAL),
    ("hedge", TF_GRASS),
    ("hedges", TF_GRASS),
    ("ice", TF_ICE_NON_WATER | TF_ICE),
    ("icelake", TF_ICE_NON_WATER | TF_ICE),
    ("icicle", TF_ICE_NON_WATER | TF_ICE),
    ("iron", TF_BARE_METAL),
    ("ivy", TF_GRASS),
    ("jagdpanther", TF_PAINTED_ARMOR),
    ("lake", TF_WATER),
    ("lamp", TF_EMISSIVE),
    ("lamps", TF_EMISSIVE),
    ("lava", TF_LAVA),
    ("leaf", TF_GRASS),
    ("leaves", TF_GRASS),
    ("linen", TF_CLOTH),
    ("lmterrain", TF_GENERIC_TERRAIN),
    ("log", TF_WOOD),
    ("logs", TF_WOOD),
    ("machine", TF_BARE_METAL),
    ("magma", TF_LAVA),
    ("marble", TF_CONCRETE),
    ("marblefloor", TF_CONCRETE),
    ("masonry", TF_ROUGH_STONE),
    ("mdoor", TF_BARE_METAL),
    ("menhir", TF_ROUGH_STONE),
    ("metal", TF_BARE_METAL),
    ("metaltrim", TF_BARE_METAL),
    ("minemetal", TF_BARE_METAL),
    ("mirror", TF_CHROME),
    ("mortar", TF_CONCRETE),
    ("moss", TF_GRASS),
    ("mud", TF_DIRT_SAND),
    ("muddy", TF_DIRT_SAND),
    ("mxdebri", TF_DIRT_SAND),
    ("mxrock", TF_ROUGH_STONE),
    ("mxsnow", TF_SNOW),
    ("neon", TF_EMISSIVE),
    ("ocean", TF_WATER),
    ("pallet", TF_WOOD),
    ("panel", TF_CONCRETE),
    ("panzer", TF_PAINTED_ARMOR),
    ("path", TF_DIRT_SAND),
    ("pavement", TF_ROUGH_STONE),
    ("pillar", TF_ROUGH_STONE),
    ("pillow", TF_CLOTH),
    ("pine", TF_GRASS),
    ("pipe", TF_BARE_METAL),
    ("pipes", TF_BARE_METAL),
    ("plank", TF_WOOD),
    ("planks", TF_WOOD),
    ("plant", TF_GRASS),
    ("plants", TF_GRASS),
    ("plaster", TF_CONCRETE),
    ("polish", TF_CHROME),
    ("polished", TF_CHROME),
    ("pond", TF_WATER),
    ("puddle", TF_PUDDLE | TF_DIRT_SAND),
    ("quarry", TF_ROUGH_STONE),
    ("rafter", TF_WOOD),
    ("rail", TF_BARE_METAL),
    ("railing", TF_BARE_METAL),
    ("railings", TF_BARE_METAL),
    ("rails", TF_BARE_METAL),
    ("river", TF_WATER),
    ("riverbed", TF_ICE_NON_WATER | TF_DIRT_SAND),
    ("rivet", TF_BARE_METAL),
    ("rivets", TF_BARE_METAL),
    ("road", TF_DIRT_SAND),
    ("rock", TF_ROUGH_STONE),
    ("roof", TF_CONCRETE),
    ("roughbrick", TF_ROUGH_STONE),
    ("rubble", TF_DIRT_SAND),
    ("rug", TF_CLOTH),
    ("rugs", TF_CLOTH),
    ("ruin", TF_ROUGH_STONE),
    ("ruins", TF_ROUGH_STONE),
    ("sand", TF_DIRT_SAND),
    ("sandbag", TF_CLOTH),
    ("sandbags", TF_CLOTH),
    ("sandstone", TF_ROUGH_STONE),
    ("sandy", TF_DIRT_SAND),
    ("sandygrass", TF_DIRT_SAND),
    ("sdkfz", TF_PAINTED_ARMOR),
    ("sea", TF_WATER),
    ("seawall", TF_CONCRETE),
    ("sherman", TF_PAINTED_ARMOR),
    ("shine", TF_CHROME),
    ("shiny", TF_CHROME),
    ("shrub", TF_GRASS),
    ("shrubs", TF_GRASS),
    ("shudder", TF_WOOD),
    ("shutter", TF_WOOD),
    ("silver", TF_CHROME),
    ("slate", TF_ROUGH_STONE),
    ("slick", TF_WET),
    ("slime", TF_SLIME),
    ("snow", TF_SNOW),
    ("snowdetail", TF_SNOW),
    ("snowdrift", TF_SNOW),
    ("snowfade", TF_SNOW),
    ("snowy", TF_SNOW),
    ("soil", TF_DIRT_SAND),
    ("stairs", TF_CONCRETE),
    ("steel", TF_BARE_METAL),
    ("steelplate", TF_BARE_METAL),
    ("step", TF_CONCRETE),
    ("steps", TF_CONCRETE),
    ("stone", TF_ROUGH_STONE),
    ("stucco", TF_CONCRETE),
    ("table", TF_WOOD),
    ("tankhull", TF_PAINTED_ARMOR),
    ("tapestry", TF_CLOTH),
    ("tarmac", TF_CONCRETE),
    ("tarp", TF_CLOTH),
    ("tarpaulin", TF_CLOTH),
    ("tent", TF_CLOTH),
    ("tents", TF_CLOTH),
    ("terrain", TF_GENERIC_TERRAIN),
    ("tile", TF_CONCRETE),
    ("tiles", TF_CONCRETE),
    ("timber", TF_WOOD),
    ("tinfx", TF_CHROME),
    ("tobruk", TF_CONCRETE),
    ("trail", TF_DIRT_SAND),
    ("tree", TF_GRASS),
    ("trees", TF_GRASS),
    ("trim", TF_CONCRETE),
    ("trunck", TF_WOOD),
    ("trunk", TF_WOOD),
    ("truss", TF_BARE_METAL),
    ("turret", TF_PAINTED_ARMOR),
    ("uniform", TF_CLOTH),
    ("vent", TF_BARE_METAL),
    ("vents", TF_BARE_METAL),
    ("vine", TF_GRASS),
    ("vines", TF_GRASS),
    ("wall", TF_CONCRETE),
    ("walltest", TF_CONCRETE),
    ("water", TF_WATER),
    ("weapon", TF_PAINTED_ARMOR),
    ("weapons", TF_PAINTED_ARMOR),
    ("weed", TF_GRASS),
    ("weeds", TF_GRASS),
    ("wet", TF_WET),
    ("wetcobble", TF_WET),
    ("wetroad", TF_WET),
    ("wetstone", TF_WET),
    ("window", TF_GLASS),
    ("windows", TF_GLASS),
    ("windshield", TF_GLASS),
    ("wire", TF_BARE_METAL),
    ("wood", TF_WOOD),
    ("wooden", TF_WOOD),
    ("xconcrete", TF_CONCRETE),
    ("xfloor", TF_CONCRETE),
    ("xmetal", TF_BARE_METAL),
    ("xpanel", TF_CONCRETE),
    ("xtrim", TF_CONCRETE),
];

/// Bitmask of keyword groups matched across a shader's filename stem and primary diffuse stem,
/// scanned once per shader using a small stack buffer.
#[derive(Clone, Copy, Default)]
struct StemTokens(u32);

impl StemTokens {
    fn from_stems(shader_stem: &str, diffuse_stem: Option<&str>) -> Self {
        let mut flags = 0u32;
        Self::scan(shader_stem, &mut flags);
        if let Some(stem) = diffuse_stem.filter(|&s| s != shader_stem) {
            Self::scan(stem, &mut flags);
        }
        Self(flags)
    }

    #[inline]
    const fn has(self, flag: u32) -> bool {
        (self.0 & flag) != 0
    }

    /// Splits `stem` into maximal ASCII alphabetic runs, lowercases each candidate on the stack,
    /// and ORs its matched keyword flags into `flags`.
    fn scan(stem: &str, flags: &mut u32) {
        let bytes = stem.as_bytes();
        let mut i = 0;
        let mut buf = [0u8; MAX_KEYWORD_LEN];
        while i < bytes.len() {
            while i < bytes.len() && !bytes[i].is_ascii_alphabetic() {
                i += 1;
            }
            let start = i;
            while i < bytes.len() && bytes[i].is_ascii_alphabetic() {
                i += 1;
            }
            let len = i - start;
            if len == 0 || len > MAX_KEYWORD_LEN {
                continue;
            }
            for (dst, &src) in buf[..len].iter_mut().zip(&bytes[start..i]) {
                *dst = src.to_ascii_lowercase();
            }
            if let Ok(tok) = std::str::from_utf8(&buf[..len])
                && let Ok(idx) = KEYWORD_FLAGS.binary_search_by_key(&tok, |&(kw, _)| kw)
            {
                *flags |= KEYWORD_FLAGS[idx].1;
            }
        }
    }
}

fn classify_from_stem_tokens(
    tokens: StemTokens,
    has_env_map: bool,
    envmap_under_diffuse_coat: bool,
) -> Option<MaterialClass> {
    if tokens.has(TF_PAINTED_ARMOR) {
        return Some(MaterialClass::PaintedArmor);
    }
    if tokens.has(TF_CHROME) {
        return Some(MaterialClass::Chrome);
    }
    if tokens.has(TF_BARE_METAL) {
        return Some(if has_env_map && !envmap_under_diffuse_coat {
            MaterialClass::Chrome
        } else {
            MaterialClass::BareMetal
        });
    }
    if tokens.has(TF_ICE) {
        return Some(MaterialClass::Ice);
    }
    if tokens.has(TF_SNOW) {
        return Some(MaterialClass::Snow);
    }
    if tokens.has(TF_WET) {
        return Some(MaterialClass::WetStone);
    }
    if tokens.has(TF_WOOD) {
        return Some(MaterialClass::DryWood);
    }
    if tokens.has(TF_GRASS) {
        return Some(MaterialClass::GrassFoliage);
    }
    if tokens.has(TF_CLOTH) {
        return Some(MaterialClass::Cloth);
    }
    if tokens.has(TF_DIRT_SAND) {
        return Some(MaterialClass::DirtSand);
    }
    if tokens.has(TF_ROUGH_STONE) {
        return Some(MaterialClass::RoughStone);
    }
    if tokens.has(TF_CONCRETE) {
        return Some(MaterialClass::WeatheredConcrete);
    }
    if tokens.has(TF_GENERIC_TERRAIN) {
        return Some(MaterialClass::DirtSand);
    }
    None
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

/// Case-insensitive forward-slash prefix match against [`STOCK_PRIORITY_PREFIXES`], checking the
/// shader name first and then the primary diffuse texture path.
fn lookup_priority_prefix(shader_name: &str, diffuse_path: Option<&str>) -> Option<MaterialClass> {
    let find = |path: &str| {
        let trimmed = path.trim_start_matches(['/', '\\']);
        if !starts_with_path_ci(trimmed, "models/") {
            return None;
        }
        STOCK_PRIORITY_PREFIXES
            .iter()
            .find_map(|&(prefix, class)| starts_with_path_ci(trimmed, prefix).then_some(class))
    };
    find(shader_name).or_else(|| diffuse_path.filter(|&p| p != shader_name).and_then(find))
}

/// Case-insensitive forward-slash two-segment directory lookup against sorted
/// [`STOCK_DIR_FAMILIES`], checking the shader name first and then the primary diffuse texture
/// path.
fn lookup_dir_family(shader_name: &str, diffuse_path: Option<&str>) -> Option<MaterialClass> {
    let find = |path: &str| {
        let mut buf = [0u8; MAX_DIR_FAMILY_PREFIX_LEN];
        let prefix = two_segment_prefix(path, &mut buf)?;
        STOCK_DIR_FAMILIES
            .binary_search_by_key(&prefix, |&(p, _)| p)
            .ok()
            .map(|idx| STOCK_DIR_FAMILIES[idx].1)
    };
    find(shader_name).or_else(|| diffuse_path.filter(|&p| p != shader_name).and_then(find))
}

/// Normalizes the leading two path segments (including the trailing `/`, e.g.
/// `"textures/bunker_sd/"`) into `buf` in ASCII lowercase with forward slashes.
fn two_segment_prefix<'a>(
    path: &str,
    buf: &'a mut [u8; MAX_DIR_FAMILY_PREFIX_LEN],
) -> Option<&'a str> {
    let trimmed = path.trim_start_matches(['/', '\\']).as_bytes();
    let mut slashes = 0u8;
    let mut len = 0usize;
    for &b in trimmed {
        if len >= buf.len() || !b.is_ascii() {
            return None;
        }
        let norm = if b == b'\\' {
            b'/'
        } else {
            b.to_ascii_lowercase()
        };
        buf[len] = norm;
        len += 1;
        if norm == b'/' {
            slashes += 1;
            if slashes == 2 {
                return std::str::from_utf8(&buf[..len]).ok();
            }
        }
    }
    None
}

fn starts_with_path_ci(path: &str, prefix: &str) -> bool {
    let p = path.as_bytes();
    let pre = prefix.as_bytes();
    if p.len() < pre.len() {
        return false;
    }
    p[..pre.len()].iter().zip(pre.iter()).all(|(&a, &b)| {
        let norm_a = if a == b'\\' { b'/' } else { a };
        norm_a.eq_ignore_ascii_case(&b)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn binary_search_tables_are_strictly_sorted_and_bounded() {
        for pair in KEYWORD_FLAGS.windows(2) {
            assert!(
                pair[0].0 < pair[1].0,
                "KEYWORD_FLAGS out of order: {:?} >= {:?}",
                pair[0].0,
                pair[1].0
            );
        }
        for &(kw, flags) in KEYWORD_FLAGS {
            assert!(
                kw.len() <= MAX_KEYWORD_LEN,
                "keyword {kw:?} exceeds MAX_KEYWORD_LEN"
            );
            assert!(
                kw.bytes().all(|b| b.is_ascii_lowercase()),
                "keyword {kw:?} must be ASCII lowercase"
            );
            assert_ne!(flags, 0, "keyword {kw:?} must set at least one flag");
        }

        for pair in STOCK_DIR_FAMILIES.windows(2) {
            assert!(
                pair[0].0 < pair[1].0,
                "STOCK_DIR_FAMILIES out of order: {:?} >= {:?}",
                pair[0].0,
                pair[1].0
            );
        }
        for &(prefix, _) in STOCK_DIR_FAMILIES {
            assert!(
                prefix.len() <= MAX_DIR_FAMILY_PREFIX_LEN,
                "prefix {prefix:?} exceeds MAX_DIR_FAMILY_PREFIX_LEN"
            );
            assert_eq!(
                prefix.bytes().filter(|&b| b == b'/').count(),
                2,
                "prefix {prefix:?} must have exactly two segments"
            );
            assert!(prefix.ends_with('/'));
            assert!(prefix.is_ascii());
        }
    }
}
