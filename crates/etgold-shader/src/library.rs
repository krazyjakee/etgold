//! Indexed shader registry (`ShaderLibrary`) with `etgold-vfs` loading and default fallbacks.

use std::collections::{HashMap, HashSet};

use etgold_vfs::Vfs;

use crate::ir::{
    BlendFunc, CullMode, MapSource, RgbGen, ShaderDef, ShaderStage, SortKey, SurfaceParms, TcGen,
};
use crate::parser::parse_shader_script_with_warnings;
use crate::pbr::{PbrSurfaceHint, derive_pbr_hint};

/// Normalized lookup key for a shader or texture name:
/// - Trims whitespace and leading `/`
/// - Converts backslashes `\` to forward slashes `/`
/// - Lowercases ASCII characters
/// - Strips standard image extensions (`.tga`, `.jpg`, `.jpeg`, `.png`, `.dds`)
#[must_use]
pub fn normalize_shader_name(name: &str) -> String {
    let mut normalized = name
        .trim()
        .replace('\\', "/")
        .trim_start_matches('/')
        .to_ascii_lowercase();

    for ext in [".tga", ".jpg", ".jpeg", ".png", ".dds"] {
        if let Some(stripped) = normalized.strip_suffix(ext) {
            normalized = stripped.to_owned();
            break;
        }
    }

    normalized
}

/// Collection of parsed Quake 3 / Wolfenstein: Enemy Territory shaders indexed by normalized name.
#[derive(Debug, Clone, Default)]
pub struct ShaderLibrary {
    shaders: HashMap<String, ShaderDef>,
}

impl ShaderLibrary {
    /// Creates an empty [`ShaderLibrary`].
    #[must_use]
    pub fn new() -> Self {
        Self {
            shaders: HashMap::new(),
        }
    }

    /// Loads and parses all `scripts/*.shader` files from a mounted [`Vfs`].
    ///
    /// Unreadable scripts are logged and skipped rather than failing the entire load; unknown
    /// directives are deduplicated across all loaded scripts with a single `tracing::warn!`.
    #[must_use]
    pub fn load_from_vfs(vfs: &Vfs) -> Self {
        let mut library = Self::new();
        let mut warned = HashSet::new();

        let script_paths = match vfs.list_files("scripts", Some("shader")) {
            Ok(paths) => paths,
            Err(err) => {
                tracing::warn!(error = %err, "failed to enumerate scripts/*.shader from VFS");
                return library;
            }
        };

        for path in script_paths {
            let bytes = match vfs.read_bytes(&path) {
                Ok(b) => b,
                Err(err) => {
                    tracing::warn!(path = %path, error = %err, "skipping unreadable shader script");
                    continue;
                }
            };
            let source = String::from_utf8_lossy(&bytes);
            for shader in parse_shader_script_with_warnings(&source, &mut warned) {
                library.insert(shader);
            }
        }

        library.resolve_base_shaders();
        library
    }

    /// Parses a shader script string and inserts all resulting shaders into this library.
    ///
    /// Returns the number of shader definitions parsed from `source`.
    pub fn add_script(&mut self, source: &str) -> usize {
        let mut warned = HashSet::new();
        let defs = parse_shader_script_with_warnings(source, &mut warned);
        let count = defs.len();
        for def in defs {
            self.insert(def);
        }
        self.resolve_base_shaders();
        count
    }

    /// Resolves `q3map_baseshader` inheritance for every shader in the library.
    ///
    /// q3map2 terrain shaders (e.g. `textures/mp_siwa/lmterrain_0to1`) name a base shader
    /// (`textures/mp_siwa/lmterrain_base`) carrying shared properties. Each derived shader keeps
    /// everything it declares itself and only fills in what it lacks from its base chain:
    /// - surfaceparm flags are unioned;
    /// - render stages, deforms, sort and cull are taken from the base only when the derived
    ///   shader declares no stages of its own;
    /// - optional single-valued properties (`skyParms`, `q3map_sun`, `fogParms`, `skyfogvars`,
    ///   editor image, surface light) are inherited when unset;
    /// - boolean flags (`polygonOffset`, `nomipmaps`, `nopicmip`, `nofog`) are OR-ed.
    ///
    /// Missing bases and cyclic chains are ignored (graceful degradation). Resolution only fills
    /// unset values, so calling it repeatedly is idempotent.
    pub fn resolve_base_shaders(&mut self) {
        const MAX_CHAIN_DEPTH: usize = 8;

        let derived: Vec<String> = self
            .shaders
            .iter()
            .filter(|(_, def)| def.base_shader.is_some())
            .map(|(key, _)| key.clone())
            .collect();

        for key in derived {
            // Collect the base chain (nearest base first), guarding against cycles.
            let mut chain: Vec<ShaderDef> = Vec::new();
            let mut visited: HashSet<String> = HashSet::from([key.clone()]);
            let mut next = self.shaders.get(&key).and_then(|d| d.base_shader.clone());
            while let Some(base_name) = next.take() {
                let base_key = normalize_shader_name(&base_name);
                if chain.len() >= MAX_CHAIN_DEPTH || !visited.insert(base_key.clone()) {
                    break;
                }
                let Some(base) = self.shaders.get(&base_key) else {
                    break;
                };
                next = base.base_shader.clone();
                chain.push(base.clone());
            }

            if chain.is_empty() {
                continue;
            }
            if let Some(def) = self.shaders.get_mut(&key) {
                for base in &chain {
                    inherit_from_base(def, base);
                }
                def.pbr_hint = derive_pbr_hint(def);
            }
        }
    }

    /// Inserts (or replaces) a single [`ShaderDef`] keyed by its normalized name.
    pub fn insert(&mut self, shader: ShaderDef) {
        let key = normalize_shader_name(&shader.name);
        self.shaders.insert(key, shader);
    }

    /// Looks up a shader by name (case-insensitive, stripping `.tga`/`.jpg`/etc. extensions).
    #[must_use]
    pub fn get(&self, name: &str) -> Option<&ShaderDef> {
        let key = normalize_shader_name(name);
        self.shaders.get(&key)
    }

    /// Looks up a shader by name, falling back to [`Self::default_for_texture`] when absent.
    #[must_use]
    pub fn get_or_default(&self, name: &str) -> ShaderDef {
        self.get(name)
            .cloned()
            .unwrap_or_else(|| Self::default_for_texture(name))
    }

    /// Synthesizes a standard default Quake 3 opaque diffuse + lightmap shader for a bare texture
    /// that has no explicit `.shader` script entry.
    #[must_use]
    pub fn default_for_texture(name: &str) -> ShaderDef {
        let normalized = normalize_shader_name(name);

        let diffuse_stage = ShaderStage {
            map: Some(MapSource::Map(normalized.clone())),
            blend_func: None,
            alpha_func: None,
            depth_write: true,
            tc_gen: TcGen::Base,
            rgb_gen: RgbGen::Identity,
            ..ShaderStage::default()
        };

        let lightmap_stage = ShaderStage {
            map: Some(MapSource::Lightmap),
            blend_func: Some(BlendFunc::FILTER),
            alpha_func: None,
            depth_write: false,
            tc_gen: TcGen::Lightmap,
            rgb_gen: RgbGen::Identity,
            ..ShaderStage::default()
        };

        let mut shader = ShaderDef {
            name: normalized,
            surface_parms: SurfaceParms::SOLID,
            cull: CullMode::Front,
            sort: SortKey::OPAQUE,
            sky_parms: None,
            sun_light: None,
            fog_parms: None,
            sky_fog: None,
            fog_vars: None,
            water_fog_vars: None,
            distance_cull: None,
            base_shader: None,
            deform_vertexes: Vec::new(),
            polygon_offset: false,
            no_mipmaps: false,
            no_picmip: false,
            no_fog: false,
            editor_image: None,
            surface_light: None,
            stages: vec![diffuse_stage, lightmap_stage],
            pbr_hint: PbrSurfaceHint::default(),
        };
        shader.pbr_hint = derive_pbr_hint(&shader);
        shader
    }

    /// Returns the number of shader definitions indexed in this library.
    #[must_use]
    pub fn len(&self) -> usize {
        self.shaders.len()
    }

    /// Returns `true` if no shaders are loaded.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.shaders.is_empty()
    }

    /// Iterates over `(normalized_name, &ShaderDef)` entries in this library.
    pub fn iter(&self) -> impl Iterator<Item = (&str, &ShaderDef)> {
        self.shaders.iter().map(|(k, v)| (k.as_str(), v))
    }
}

/// Fills properties `derived` does not declare itself from `base` (see
/// [`ShaderLibrary::resolve_base_shaders`]).
fn inherit_from_base(derived: &mut ShaderDef, base: &ShaderDef) {
    derived.surface_parms |= base.surface_parms;

    if derived.stages.is_empty() && !base.stages.is_empty() {
        derived.stages.clone_from(&base.stages);
        derived.sort = base.sort;
        derived.cull = base.cull;
        if derived.deform_vertexes.is_empty() {
            derived.deform_vertexes.clone_from(&base.deform_vertexes);
        }
    }

    if derived.sky_parms.is_none() {
        derived.sky_parms.clone_from(&base.sky_parms);
    }
    if derived.sun_light.is_none() {
        derived.sun_light = base.sun_light;
    }
    if derived.fog_parms.is_none() {
        derived.fog_parms = base.fog_parms;
    }
    if derived.sky_fog.is_none() {
        derived.sky_fog = base.sky_fog;
    }
    if derived.fog_vars.is_none() {
        derived.fog_vars = base.fog_vars;
    }
    if derived.water_fog_vars.is_none() {
        derived.water_fog_vars = base.water_fog_vars;
    }
    if derived.distance_cull.is_none() {
        derived.distance_cull = base.distance_cull;
    }
    if derived.editor_image.is_none() {
        derived.editor_image.clone_from(&base.editor_image);
    }
    if derived.surface_light.is_none() {
        derived.surface_light = base.surface_light;
    }

    derived.polygon_offset |= base.polygon_offset;
    derived.no_mipmaps |= base.no_mipmaps;
    derived.no_picmip |= base.no_picmip;
    derived.no_fog |= base.no_fog;
}
