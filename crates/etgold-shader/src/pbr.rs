//! Automatic PBR surface material hint derivation for ETGold's `Q3EnhancedMaterial`.

use crate::ir::{BlendFunc, MapSource, ShaderDef, SurfaceParms, TcGen};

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
    /// True if this shader emits light (surfacelight, lava, or additive glow stage).
    pub is_emissive: bool,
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
    let is_sky = parms.contains(SurfaceParms::SKY) || shader.sky_parms.is_some();

    let is_lava = parms.contains(SurfaceParms::LAVA) || contains_any(name, &["lava", "magma"]);
    let is_slime = parms.contains(SurfaceParms::SLIME) || contains_any(name, &["slime", "acid"]);

    let is_ice_or_non_water = parms.contains(SurfaceParms::SLICK)
        || parms.contains(SurfaceParms::GLASS)
        || shader.polygon_offset
        || contains_any(name, &["ice", "riverbed", "puddle"]);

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
            && contains_any(
                name,
                &["water", "liquids/", "ocean", "river", "lake", "pond"],
            ));

    let is_glass = parms.contains(SurfaceParms::GLASS)
        || (see_through && contains_any(name, &["glass", "windshield", "window"]));

    let has_env_map = shader
        .stages
        .iter()
        .any(|s| matches!(s.tc_gen, TcGen::Environment));

    let has_additive_glow_stage = shader.stages.iter().any(|s| {
        s.blend_func.is_some_and(BlendFunc::is_additive)
            && !matches!(s.map, Some(MapSource::Lightmap))
    });

    let is_emissive = !is_sky
        && (is_lava
            || shader.surface_light.is_some_and(|v| v > 0.0)
            || (!is_water && !is_glass && has_additive_glow_stage)
            || contains_any(
                name,
                &["lights/", "flame", "fire", "glow", "neon", "lamp", "bulb"],
            ));

    // Painted military armor (`tanks_sd/*`, fuel tanks) is matte painted steel, not polished
    // bare metal — keep `"tank"` out of bare-metal heuristics so vehicle hulls retain their
    // diffuse camouflage paint instead of reflecting white sun/sky specular.
    let is_metal = parms.contains(SurfaceParms::METALSTEPS)
        || contains_any(
            name,
            &[
                "metal", "steel", "iron", "chrome", "copper", "brass", "alu", "pipe", "grate",
                "girder", "rail", "barrel", "weapon",
            ],
        );

    // Multi-stage shaders whose opaque Stage 0 is an envmap with an alpha-masked diffuse coat
    // layered on top (`churchill_flat`, `mg42turret`, `blitz_sd_windows`) already composite their
    // own selective specular reflection in the shader; keep the overall surface satin-matte.
    let envmap_under_diffuse_coat = has_env_map
        && primary_stage.is_some_and(|s| matches!(s.tc_gen, TcGen::Environment))
        && shader.stages.iter().skip(1).any(|s| {
            !matches!(s.map, Some(MapSource::Lightmap))
                && s.blend_func
                    .is_some_and(|b| b.is_translucent() && !b.is_additive() && !b.is_filter())
        });

    let (roughness, metallic, reflectance): (f32, f32, f32) = if is_water {
        (0.08, 0.0, 0.55)
    } else if is_glass {
        (0.06, 0.05, 0.75)
    } else if is_slime {
        (0.25, 0.0, 0.45)
    } else if is_lava {
        (0.45, 0.0, 0.35)
    } else if is_metal {
        if has_env_map || contains_any(name, &["chrome", "mirror", "polish", "shine"]) {
            (0.22, 0.90, 0.70)
        } else {
            (0.38, 0.80, 0.60)
        }
    } else if parms.contains(SurfaceParms::SLICK) || contains_any(name, &["ice"]) {
        (0.14, 0.0, 0.60)
    } else if parms.contains(SurfaceParms::SNOWSTEPS) || contains_any(name, &["snow"]) {
        (0.82, 0.0, 0.35)
    } else if parms.contains(SurfaceParms::WOODSTEPS)
        || contains_any(name, &["wood", "plank", "crate", "timber", "door"])
    {
        (0.74, 0.0, 0.35)
    } else if parms.contains(SurfaceParms::GRASSSTEPS)
        || contains_any(
            name,
            &["grass", "foliage", "leaf", "leaves", "tree", "bush"],
        )
    {
        (0.88, 0.0, 0.25)
    } else if parms.intersects(SurfaceParms::GRAVELSTEPS | SurfaceParms::RUBBLESTEPS)
        || contains_any(
            name,
            &[
                "gravel", "rubble", "dirt", "sand", "mud", "terrain", "ground", "earth",
            ],
        )
    {
        (0.90, 0.0, 0.25)
    } else if contains_any(name, &["puddle", "road"]) {
        // Multi-stage road/puddle shaders (e.g. `radar/road_puddle1`) composite their own
        // envmap reflection inside the puddle alpha mask while keeping matte road dirt outside.
        (0.80, 0.0, 0.35)
    } else if parms.contains(SurfaceParms::CARPETSTEPS)
        || contains_any(
            name,
            &[
                "carpet",
                "cloth",
                "fabric",
                "flag",
                "banner",
                "rug",
                "players/",
                "characters/",
                "uniform",
                "boots",
                "helmet",
            ],
        )
    {
        (0.92, 0.0, 0.20)
    } else if contains_any(
        name,
        &[
            "tanks_sd",
            "blitz_sd",
            "vehicles/",
            "churchill",
            "jagdpanther",
        ],
    ) {
        // Matte military vehicle paint: keep low dielectric reflectance so camouflage colors stay
        // rich and saturated instead of picking up milky specular glare.
        (0.76, 0.0, 0.28)
    } else if parms.intersects(SurfaceParms::ROOFSTEPS | SurfaceParms::STONESTEPS)
        || contains_any(
            name,
            &[
                "roof", "tile", "stone", "brick", "concrete", "rock", "bunker", "castle", "wall",
            ],
        )
    {
        (0.78, 0.0, 0.35)
    } else if envmap_under_diffuse_coat {
        (0.62, 0.0, 0.38)
    } else if has_env_map {
        (0.28, 0.25, 0.60)
    } else {
        (0.80, 0.0, 0.35)
    };

    PbrSurfaceHint {
        roughness: roughness.clamp(0.0, 1.0),
        metallic: metallic.clamp(0.0, 1.0),
        reflectance: reflectance.clamp(0.0, 1.0),
        is_water,
        is_glass,
        is_emissive,
    }
}

#[inline]
fn contains_ascii_ci(haystack: &str, needle: &str) -> bool {
    let h = haystack.as_bytes();
    let n = needle.as_bytes();
    if n.is_empty() {
        return true;
    }
    if n.len() > h.len() {
        return false;
    }
    h.windows(n.len()).any(|w| w.eq_ignore_ascii_case(n))
}

fn contains_any(haystack: &str, needles: &[&str]) -> bool {
    needles
        .iter()
        .any(|needle| contains_ascii_ci(haystack, needle))
}
