//! Automatic PBR surface material hint derivation for ETGold's `Q3EnhancedMaterial`.

use crate::ir::{BlendFunc, MapSource, ShaderDef, SurfaceParms, TcGen};

/// Coarse physical material family derived for a Quake 3 / W:ET shader.
///
/// Drives base PBR scalars ([`PbrSurfaceHint`]) as well as per-class procedural normal strength,
/// roughness bounds, and cavity AO modulation when no hand-authored PBR sidecar textures exist.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum MaterialClass {
    /// Unpainted structural steel, iron, girders, grates, railings, pipes, and weapon metal.
    BareMetal,
    /// Polished metal, chrome, brass, gold, or environment-mapped bare metal.
    Chrome,
    /// Painted military armor and vehicle hulls (dielectric satin-matte finish).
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
/// (e.g. camouflaged military vehicles whose diffuse coat is matte painted steel, never bare
/// metal or chrome).
const STOCK_PRIORITY_PREFIXES: &[(&str, MaterialClass)] = &[
    ("models/mapobjects/tanks_sd/", MaterialClass::PaintedArmor),
    ("models/mapobjects/blitz_sd/", MaterialClass::PaintedArmor),
    ("models/mapobjects/vehicles/", MaterialClass::PaintedArmor),
    ("models/multiplayer/gold/", MaterialClass::Chrome),
];

/// Curated stock `pak0.pk3` texture/model directory families used as a fallback when neither
/// explicit `SurfaceParms` nor filename tokens identify a more specific material.
const STOCK_DIR_FAMILIES: &[(&str, MaterialClass)] = &[
    // Bare metal families
    ("textures/metals_sd/", MaterialClass::BareMetal),
    ("textures/metal_misc/", MaterialClass::BareMetal),
    ("models/weapons2/", MaterialClass::BareMetal),
    // Weathered concrete / bunkers / town & lab interiors
    ("textures/battery_wall/", MaterialClass::WeatheredConcrete),
    ("textures/bunker_sd/", MaterialClass::WeatheredConcrete),
    ("textures/miltary_wall/", MaterialClass::WeatheredConcrete),
    ("textures/seawall_wall/", MaterialClass::WeatheredConcrete),
    ("textures/tobruk_wall_sd/", MaterialClass::WeatheredConcrete),
    ("textures/tobruk_roof_sd/", MaterialClass::WeatheredConcrete),
    ("textures/town_wall/", MaterialClass::WeatheredConcrete),
    ("textures/town_floor/", MaterialClass::WeatheredConcrete),
    ("textures/town_roof/", MaterialClass::WeatheredConcrete),
    ("textures/village/", MaterialClass::WeatheredConcrete),
    (
        "textures/village_interior/",
        MaterialClass::WeatheredConcrete,
    ),
    ("textures/xlab_wall/", MaterialClass::WeatheredConcrete),
    ("textures/xlab_floor/", MaterialClass::WeatheredConcrete),
    ("textures/factory_sd/", MaterialClass::WeatheredConcrete),
    ("textures/assault/", MaterialClass::WeatheredConcrete),
    ("textures/sleepy/", MaterialClass::WeatheredConcrete),
    // Rough stone / sandstone / castle / quarry rock
    ("textures/stone/", MaterialClass::RoughStone),
    ("textures/assault_rock/", MaterialClass::RoughStone),
    ("textures/castle_wall/", MaterialClass::RoughStone),
    ("textures/broken_castle/", MaterialClass::RoughStone),
    ("textures/cathedrale_wall/", MaterialClass::RoughStone),
    ("textures/chateau/", MaterialClass::RoughStone),
    ("textures/egypt_walls_sd/", MaterialClass::RoughStone),
    ("textures/egypt_walls_xp/", MaterialClass::RoughStone),
    ("textures/egypt_trim_sd/", MaterialClass::RoughStone),
    ("textures/egypt_floor_sd/", MaterialClass::RoughStone),
    ("textures/graveyard/", MaterialClass::RoughStone),
    ("textures/occult/", MaterialClass::RoughStone),
    // Dry wood families
    ("textures/wood/", MaterialClass::DryWood),
    ("textures/castle_wood/", MaterialClass::DryWood),
    ("textures/chat_wood/", MaterialClass::DryWood),
    ("textures/egypt_wood_sd/", MaterialClass::DryWood),
    ("textures/town_wood/", MaterialClass::DryWood),
    ("textures/castle_door/", MaterialClass::DryWood),
    ("textures/egypt_door_sd/", MaterialClass::DryWood),
    ("textures/doors/", MaterialClass::DryWood),
    ("models/furniture/", MaterialClass::DryWood),
    // Snow families
    ("textures/snow/", MaterialClass::Snow),
    ("textures/snow_sd/", MaterialClass::Snow),
    // Dirt / sand / rubble terrain families
    ("textures/desert_sd/", MaterialClass::DirtSand),
    ("textures/terrain/", MaterialClass::DirtSand),
    ("textures/rubble/", MaterialClass::DirtSand),
    ("textures/temperate_sd/", MaterialClass::DirtSand),
    ("textures/forest_sd/", MaterialClass::DirtSand),
    // Foliage families
    ("textures/tree/", MaterialClass::GrassFoliage),
    ("models/foliage/", MaterialClass::GrassFoliage),
    // Cloth / characters
    ("models/players/", MaterialClass::Cloth),
    ("models/characters/", MaterialClass::Cloth),
];

/// Automatically derive [`PbrSurfaceHint`] from a shader's [`SurfaceParms`], name, and stages.
#[must_use]
pub fn derive_pbr_hint(shader: &ShaderDef) -> PbrSurfaceHint {
    let parms = shader.surface_parms;
    let name = shader.name.as_str();
    let diffuse_path = primary_material_texture(shader);
    let shader_stem = filename_stem(name);
    let diffuse_stem = diffuse_path.map(filename_stem);
    let is_sky = parms.contains(SurfaceParms::SKY) || shader.sky_parms.is_some();

    let is_lava = parms.contains(SurfaceParms::LAVA)
        || matches_any_stem_token(shader_stem, diffuse_stem, &["lava", "magma"]);
    let is_slime = parms.contains(SurfaceParms::SLIME)
        || matches_any_stem_token(shader_stem, diffuse_stem, &["slime", "acid"]);

    let is_puddle = matches_any_stem_token(shader_stem, diffuse_stem, &["puddle", "bigpuddle"]);
    let is_ice_or_non_water = parms.contains(SurfaceParms::SLICK)
        || parms.contains(SurfaceParms::GLASS)
        || shader.polygon_offset
        || is_puddle
        || matches_any_stem_token(
            shader_stem,
            diffuse_stem,
            &["ice", "icelake", "icicle", "riverbed"],
        );

    // Name heuristics only classify surfaces whose base stage is actually see-through (#278):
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
            && (has_dir_segment(name, &["liquids", "liquids_sd"])
                || diffuse_path.is_some_and(|p| has_dir_segment(p, &["liquids", "liquids_sd"]))
                || matches_any_stem_token(
                    shader_stem,
                    diffuse_stem,
                    &["water", "ocean", "river", "lake", "pond", "sea"],
                )));

    let is_glass = parms.contains(SurfaceParms::GLASS)
        || (see_through
            && matches_any_stem_token(
                shader_stem,
                diffuse_stem,
                &["glass", "windshield", "window", "windows"],
            ));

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
    let has_emissive_name = has_dir_segment(name, &["lights"])
        || matches_any_stem_token(
            shader_stem,
            diffuse_stem,
            &[
                "flame", "flames", "fire", "glow", "neon", "lamp", "lamps", "bulb", "bulbs",
            ],
        );

    let is_emissive = !is_sky
        && (is_lava
            || shader.surface_light.is_some_and(|v| v > 0.0)
            || (!is_water && !is_glass && has_additive_glow)
            || has_emissive_name);

    let (material_class, roughness, metallic, reflectance) = classify_material(
        parms,
        name,
        diffuse_path,
        shader_stem,
        diffuse_stem,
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
    shader_stem: &str,
    diffuse_stem: Option<&str>,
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
    if let Some(class) = classify_from_surface_parms(
        parms,
        shader_stem,
        diffuse_stem,
        has_env_map,
        envmap_under_diffuse_coat,
    ) {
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
    if let Some(class) = lookup_prefix_table(name, diffuse_path, STOCK_PRIORITY_PREFIXES) {
        let (r, m, f) = class.base_pbr();
        return (class, r, m, f);
    }

    // 5. Filename-token classification on the shader's final path segment and primary diffuse
    // texture stem (never arbitrary substrings of parent map folder names like `mp_railgun`).
    if let Some(class) = classify_from_stem_tokens(
        shader_stem,
        diffuse_stem,
        has_env_map,
        envmap_under_diffuse_coat,
    ) {
        let (r, m, f) = class.base_pbr();
        return (class, r, m, f);
    }

    // 6. Curated stock `pak0.pk3` directory-family fallbacks (checked on both shader path and
    // primary diffuse texture path).
    if let Some(class) = lookup_prefix_table(name, diffuse_path, STOCK_DIR_FAMILIES) {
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
    shader_stem: &str,
    diffuse_stem: Option<&str>,
    has_env_map: bool,
    envmap_under_diffuse_coat: bool,
) -> Option<MaterialClass> {
    if parms.contains(SurfaceParms::SLICK) {
        return Some(MaterialClass::Ice);
    }
    if parms.contains(SurfaceParms::METALSTEPS) {
        let is_chrome = (has_env_map && !envmap_under_diffuse_coat)
            || matches_any_stem_token(shader_stem, diffuse_stem, CHROME_TOKENS);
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

const CHROME_TOKENS: &[&str] = &[
    "chrome", "mirror", "polish", "polished", "shine", "shiny", "brass", "gold", "copper",
    "bronze", "silver", "tinfx",
];

const PAINTED_ARMOR_TOKENS: &[&str] = &[
    "churchill",
    "jagdpanther",
    "panzer",
    "sherman",
    "blitz",
    "halftrack",
    "sdkfz",
    "armor",
    "armour",
    "tankhull",
    "turret",
];

const BARE_METAL_TOKENS: &[&str] = &[
    "metal",
    "ametal",
    "xmetal",
    "minemetal",
    "metaltrim",
    "steel",
    "steelplate",
    "iron",
    "alu",
    "aluminum",
    "aluminium",
    "pipe",
    "pipes",
    "grate",
    "grates",
    "girder",
    "girders",
    "rail",
    "rails",
    "railing",
    "railings",
    "guardrail",
    "guardrails",
    "handrail",
    "handrails",
    "barrel",
    "barrels",
    "weapon",
    "weapons",
    "truss",
    "atruss",
    "duct",
    "ducts",
    "vent",
    "vents",
    "bars",
    "barb",
    "wire",
    "chain",
    "chains",
    "cable",
    "cables",
    "grille",
    "grill",
    "rivet",
    "rivets",
    "mdoor",
    "machine",
    "generator",
];

const ICE_TOKENS: &[&str] = &["ice", "icelake", "icicle", "glacier", "frost"];

const SNOW_TOKENS: &[&str] = &[
    "snow",
    "mxsnow",
    "snowy",
    "snowdetail",
    "snowdrift",
    "snowfade",
];

const WOOD_TOKENS: &[&str] = &[
    "wood",
    "cwood",
    "chwood",
    "wooden",
    "plank",
    "planks",
    "crate",
    "crates",
    "timber",
    "board",
    "boards",
    "log",
    "logs",
    "bark",
    "trunk",
    "trunck",
    "shutter",
    "shudder",
    "desk",
    "table",
    "chair",
    "bench",
    "door",
    "doors",
    "beam",
    "beams",
    "rafter",
    "pallet",
    "floorboard",
];

const GRASS_TOKENS: &[&str] = &[
    "grass",
    "grassfoliage",
    "foliage",
    "leaf",
    "leaves",
    "tree",
    "trees",
    "bush",
    "bushes",
    "hedge",
    "hedges",
    "fern",
    "ferns",
    "vine",
    "vines",
    "moss",
    "ivy",
    "pine",
    "shrub",
    "shrubs",
    "weed",
    "weeds",
    "plant",
    "plants",
    "branch",
    "branches",
];

const CLOTH_TOKENS: &[&str] = &[
    "carpet",
    "cloth",
    "fabric",
    "flag",
    "flags",
    "banner",
    "banners",
    "rug",
    "rugs",
    "canvas",
    "tent",
    "tents",
    "linen",
    "bedlinen",
    "bedlinenpillow",
    "pillow",
    "curtain",
    "curtains",
    "tarp",
    "tarpaulin",
    "sandbag",
    "sandbags",
    "bags",
    "uniform",
    "boots",
    "tapestry",
];

const WET_TOKENS: &[&str] = &["wet", "wetstone", "wetcobble", "wetroad", "damp", "slick"];

const ROUGH_STONE_TOKENS: &[&str] = &[
    "rock",
    "bigrock",
    "mxrock",
    "stone",
    "cobble",
    "cobblestone",
    "brick",
    "bricks",
    "roughbrick",
    "bricktrim",
    "boulder",
    "cliff",
    "granite",
    "slate",
    "sandstone",
    "quarry",
    "masonry",
    "castle",
    "cathedrale",
    "cathedral",
    "grave",
    "graveyard",
    "menhir",
    "ruin",
    "ruins",
    "column",
    "pillar",
    "pavement",
    "flagstone",
    "block",
    "bigblock",
];

const CONCRETE_TOKENS: &[&str] = &[
    "concrete",
    "xconcrete",
    "bunker",
    "bunkerwall",
    "bunkertrim",
    "cement",
    "plaster",
    "stucco",
    "mortar",
    "asphalt",
    "tarmac",
    "tile",
    "tiles",
    "marble",
    "marblefloor",
    "roof",
    "wall",
    "awall",
    "walltest",
    "floor",
    "afloor",
    "xfloor",
    "trim",
    "ctrim",
    "xtrim",
    "ceiling",
    "step",
    "steps",
    "stairs",
    "curb",
    "seawall",
    "tobruk",
    "guardh",
    "panel",
    "xpanel",
];

const DIRT_SAND_TOKENS: &[&str] = &[
    "gravel",
    "rubble",
    "dirt",
    "sand",
    "sandy",
    "sandygrass",
    "mud",
    "muddy",
    "earth",
    "soil",
    "debri",
    "debris",
    "mxdebri",
    "dust",
    "dusty",
    "path",
    "trail",
    "road",
    "borderroad",
    "puddle",
    "bigpuddle",
    "coal",
    "ash",
    "cinder",
    "riverbed",
];

const GENERIC_TERRAIN_TOKENS: &[&str] = &["terrain", "lmterrain", "ground"];

fn classify_from_stem_tokens(
    shader_stem: &str,
    diffuse_stem: Option<&str>,
    has_env_map: bool,
    envmap_under_diffuse_coat: bool,
) -> Option<MaterialClass> {
    if matches_any_stem_token(shader_stem, diffuse_stem, PAINTED_ARMOR_TOKENS) {
        return Some(MaterialClass::PaintedArmor);
    }
    if matches_any_stem_token(shader_stem, diffuse_stem, CHROME_TOKENS) {
        return Some(MaterialClass::Chrome);
    }
    if matches_any_stem_token(shader_stem, diffuse_stem, BARE_METAL_TOKENS) {
        return Some(if has_env_map && !envmap_under_diffuse_coat {
            MaterialClass::Chrome
        } else {
            MaterialClass::BareMetal
        });
    }
    if matches_any_stem_token(shader_stem, diffuse_stem, ICE_TOKENS) {
        return Some(MaterialClass::Ice);
    }
    if matches_any_stem_token(shader_stem, diffuse_stem, SNOW_TOKENS) {
        return Some(MaterialClass::Snow);
    }
    if matches_any_stem_token(shader_stem, diffuse_stem, WET_TOKENS) {
        return Some(MaterialClass::WetStone);
    }
    if matches_any_stem_token(shader_stem, diffuse_stem, WOOD_TOKENS) {
        return Some(MaterialClass::DryWood);
    }
    if matches_any_stem_token(shader_stem, diffuse_stem, GRASS_TOKENS) {
        return Some(MaterialClass::GrassFoliage);
    }
    if matches_any_stem_token(shader_stem, diffuse_stem, CLOTH_TOKENS) {
        return Some(MaterialClass::Cloth);
    }
    if matches_any_stem_token(shader_stem, diffuse_stem, DIRT_SAND_TOKENS) {
        return Some(MaterialClass::DirtSand);
    }
    if matches_any_stem_token(shader_stem, diffuse_stem, ROUGH_STONE_TOKENS) {
        return Some(MaterialClass::RoughStone);
    }
    if matches_any_stem_token(shader_stem, diffuse_stem, CONCRETE_TOKENS) {
        return Some(MaterialClass::WeatheredConcrete);
    }
    if matches_any_stem_token(shader_stem, diffuse_stem, GENERIC_TERRAIN_TOKENS) {
        return Some(MaterialClass::DirtSand);
    }
    None
}

/// Returns the primary material diffuse texture path, skipping `$lightmap` and `tcGen environment`
/// reflection stages (e.g. `envmap_radar.tga`) so multi-stage shaders inspect their actual surface
/// texture (`road_puddle1.tga`, `metal_ref1.tga`, `snow_var01_big.tga`).
fn primary_material_texture(shader: &ShaderDef) -> Option<&str> {
    shader
        .stages
        .iter()
        .filter(|s| !matches!(s.tc_gen, TcGen::Environment))
        .find_map(|s| s.map.as_ref().and_then(MapSource::primary_texture))
        .or(shader.editor_image.as_deref())
        .or_else(|| shader.primary_diffuse_texture())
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

/// Returns `true` if any alphabetic token in `stem` (split on `/`, `\`, `_`, `-`, digits, and
/// punctuation) matches one of `keywords` case-insensitively.
fn stem_has_any_token(stem: &str, keywords: &[&str]) -> bool {
    stem.split(|c: char| !c.is_ascii_alphabetic())
        .filter(|tok| !tok.is_empty())
        .any(|tok| keywords.iter().any(|kw| tok.eq_ignore_ascii_case(kw)))
}

fn matches_any_stem_token(
    shader_stem: &str,
    diffuse_stem: Option<&str>,
    keywords: &[&str],
) -> bool {
    stem_has_any_token(shader_stem, keywords)
        || diffuse_stem.is_some_and(|stem| stem_has_any_token(stem, keywords))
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

/// Case-insensitive forward-slash prefix match against a curated path table, checking the shader
/// name first and then the primary diffuse texture path.
fn lookup_prefix_table(
    shader_name: &str,
    diffuse_path: Option<&str>,
    table: &[(&str, MaterialClass)],
) -> Option<MaterialClass> {
    let find = |path: &str| {
        let trimmed = path.trim_start_matches(['/', '\\']);
        table
            .iter()
            .find_map(|&(prefix, class)| starts_with_path_ci(trimmed, prefix).then_some(class))
    };
    find(shader_name).or_else(|| diffuse_path.and_then(find))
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
