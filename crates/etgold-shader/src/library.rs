//! Indexed shader registry (`ShaderLibrary`) with `etgold-vfs` loading and default fallbacks.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};

use etgold_vfs::Vfs;

use crate::ir::{
    BlendFunc, CullMode, MapSource, RgbGen, ShaderDef, ShaderStage, SortKey, SurfaceParms, TcGen,
};
use crate::parser::parse_shader_script_for_library;
use crate::pbr::{PbrSurfaceHint, derive_pbr_hint};

#[inline]
fn strip_image_ext(s: &str) -> &str {
    let bytes = s.as_bytes();
    for ext in [".tga", ".jpg", ".jpeg", ".png", ".webp", ".dds"] {
        if bytes.len() >= ext.len()
            && bytes[bytes.len() - ext.len()..].eq_ignore_ascii_case(ext.as_bytes())
        {
            return &s[..bytes.len() - ext.len()];
        }
    }
    s
}

fn normalize_shader_name_core(core: &str) -> String {
    let mut out = String::with_capacity(core.len());
    for (idx, part) in core.split('\\').enumerate() {
        if idx > 0 {
            out.push('/');
        }
        out.push_str(part);
    }
    out.make_ascii_lowercase();
    out
}

fn normalize_shader_name_stack_core<'a>(core: &str, buf: &'a mut [u8; 256]) -> Option<&'a str> {
    let src = core.as_bytes();
    if src.len() > buf.len() {
        return None;
    }
    for (dst, &b) in buf.iter_mut().zip(src.iter()) {
        *dst = if b == b'\\' {
            b'/'
        } else {
            b.to_ascii_lowercase()
        };
    }
    std::str::from_utf8(&buf[..src.len()]).ok()
}

/// Normalized lookup key for a shader or texture name:
/// - Trims whitespace and leading `/`
/// - Converts backslashes `\` to forward slashes `/`
/// - Lowercases ASCII characters
/// - Strips standard image extensions (`.tga`, `.jpg`, `.jpeg`, `.png`, `.dds`)
#[must_use]
pub fn normalize_shader_name(name: &str) -> String {
    let core = strip_image_ext(name.trim().trim_start_matches(['/', '\\']));
    normalize_shader_name_core(core)
}

/// Collection of parsed Quake 3 / Wolfenstein: Enemy Territory shaders indexed by normalized name.
#[derive(Debug, Clone, Default)]
pub struct ShaderLibrary {
    shaders: HashMap<String, ShaderDef>,
    /// Conservative flag set whenever any shader with `q3map_baseshader` is inserted, allowing
    /// incremental [`Self::add_script`] calls to skip base-shader scanning when none exist.
    has_base_shaders: bool,
}

impl ShaderLibrary {
    /// Creates an empty [`ShaderLibrary`].
    #[must_use]
    pub fn new() -> Self {
        Self {
            shaders: HashMap::new(),
            has_base_shaders: false,
        }
    }

    /// Creates an empty [`ShaderLibrary`] with pre-allocated capacity for at least `capacity`
    /// shader definitions.
    #[must_use]
    pub fn with_capacity(capacity: usize) -> Self {
        Self {
            shaders: HashMap::with_capacity(capacity),
            has_base_shaders: false,
        }
    }

    /// Loads and parses all `scripts/*.shader` files from a mounted [`Vfs`].
    ///
    /// Shader name collisions resolve like ET:Legacy (see [`Self::from_scripts_in_search_order`]).
    /// Unreadable scripts are logged and skipped rather than failing the entire load; unknown
    /// directives are deduplicated across all loaded scripts with a single `tracing::warn!`.
    #[must_use]
    pub fn load_from_vfs(vfs: &Vfs) -> Self {
        // Stock `pak0.pk3` ships ~105 `scripts/*.shader` files (~20 shaders each on average);
        // pre-sizing avoids repeated `HashMap` rehashes while capping against adversarial VFSes.
        const ESTIMATED_SHADERS_PER_SCRIPT: usize = 24;
        const MAX_PREALLOC_SHADERS: usize = 16_384;

        let script_paths = match vfs.list_files_in_search_order("scripts", Some("shader")) {
            Ok(paths) => paths,
            Err(err) => {
                tracing::warn!(error = %err, "failed to enumerate scripts/*.shader from VFS");
                return Self::new();
            }
        };

        let estimated = script_paths
            .len()
            .saturating_mul(ESTIMATED_SHADERS_PER_SCRIPT)
            .min(MAX_PREALLOC_SHADERS);
        let mut library = Self::with_capacity(estimated);
        let mut warned = HashSet::new();
        // Process scripts in reverse search order (matching `from_scripts_in_search_order`),
        // reading and parsing one file at a time so each source buffer is dropped immediately.
        for path in script_paths.iter().rev() {
            let bytes = match vfs.read_bytes(path) {
                Ok(bytes) => bytes,
                Err(err) => {
                    tracing::warn!(path = %path, error = %err, "skipping unreadable shader script");
                    continue;
                }
            };
            let source = String::from_utf8_lossy(&bytes);
            for shader in parse_shader_script_for_library(&source, &mut warned) {
                library.insert_if_absent(shader);
            }
        }
        library.resolve_base_shaders();
        library
    }

    /// Builds a library from shader script sources listed in VFS search order (highest priority
    /// first, one entry per unique script path, as `FS_ListFiles("scripts", ".shader")` returns
    /// them; each source is the highest-priority copy of that path).
    ///
    /// Mirrors ET:Legacy `ScanAndLoadShaderFiles` + `FindShaderInShaderText`: the scripts
    /// are concatenated in *reverse* list order and a lookup returns the *first* definition of a
    /// name in that text. So among different script files the one listed last wins, and inside
    /// one script the first block wins. Overriding a stock shader therefore works by shipping a
    /// script with the same file name (it replaces the stock script wholesale), or from a pak
    /// that sorts *below* the stock pak (e.g. a custom map pk3 named before `pak0.pk3`).
    #[must_use]
    pub fn from_scripts_in_search_order<I, S>(scripts: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        const MAX_PREALLOC_SHADERS: usize = 16_384;

        let scripts: Vec<S> = scripts.into_iter().collect();
        let total_bytes: usize = scripts.iter().map(|s| s.as_ref().len()).sum();
        let estimated = (total_bytes / 256).min(MAX_PREALLOC_SHADERS);
        let mut library = Self::with_capacity(estimated);
        let mut warned = HashSet::new();
        for source in scripts.iter().rev() {
            for shader in parse_shader_script_for_library(source.as_ref(), &mut warned) {
                library.insert_if_absent(shader);
            }
        }
        library.resolve_base_shaders();
        library
    }

    /// Parses a shader script string and inserts all resulting shaders into this library.
    ///
    /// Definitions from `source` replace same-named shaders already in the library (dynamic
    /// override); duplicates inside `source` keep the first block, like `FindShaderInShaderText`.
    /// Returns the number of shader definitions parsed from `source`.
    pub fn add_script(&mut self, source: &str) -> usize {
        const MAX_LIBRARY_SHADERS: usize = 32_768;
        let mut warned = HashSet::new();
        let defs = parse_shader_script_for_library(source, &mut warned);
        let count = defs.len();
        if count == 0 {
            return 0;
        }
        let mut seen = HashSet::with_capacity(count);
        for def in defs {
            let key = normalize_shader_name(&def.name);
            if seen.insert(key.clone())
                && (self.shaders.len() < MAX_LIBRARY_SHADERS || self.shaders.contains_key(&key))
            {
                if def.base_shader.is_some() {
                    self.has_base_shaders = true;
                }
                self.shaders.insert(key, def);
            }
        }
        if self.has_base_shaders {
            self.resolve_base_shaders_affected(&seen);
        }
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
        if !self.has_base_shaders {
            return;
        }
        let derived: Vec<String> = self
            .shaders
            .iter()
            .filter(|(_, def)| def.base_shader.is_some())
            .map(|(key, _)| key.clone())
            .collect();
        self.resolve_base_shaders_for(derived);
    }

    /// Scoped `q3map_baseshader` resolution for incremental [`Self::add_script`]: only resolves
    /// newly inserted/updated derived shaders and existing shaders whose base chain references an
    /// updated shader key.
    fn resolve_base_shaders_affected(&mut self, updated: &HashSet<String>) {
        const MAX_CHAIN_DEPTH: usize = 8;

        let mut targets = Vec::new();
        for (key, def) in &self.shaders {
            let Some(first_base) = def.base_shader.as_deref() else {
                continue;
            };
            if updated.contains(key) {
                targets.push(key.clone());
                continue;
            }
            let mut next = Some(first_base);
            let mut depth = 0usize;
            let mut hit = false;
            while let Some(base_name) = next {
                if depth >= MAX_CHAIN_DEPTH {
                    break;
                }
                depth += 1;
                let core = strip_image_ext(base_name.trim().trim_start_matches(['/', '\\']));
                let mut buf = [0u8; 256];
                let base_key: Cow<'_, str> =
                    if !core.bytes().any(|b| b == b'\\' || b.is_ascii_uppercase()) {
                        Cow::Borrowed(core)
                    } else if let Some(s) = normalize_shader_name_stack_core(core, &mut buf) {
                        Cow::Borrowed(s)
                    } else {
                        Cow::Owned(normalize_shader_name_core(core))
                    };
                if updated.contains(base_key.as_ref()) {
                    hit = true;
                    break;
                }
                next = self
                    .shaders
                    .get(base_key.as_ref())
                    .and_then(|b| b.base_shader.as_deref());
            }
            if hit {
                targets.push(key.clone());
            }
        }
        if !targets.is_empty() {
            self.resolve_base_shaders_for(targets);
        }
    }

    fn resolve_base_shaders_for(&mut self, derived: Vec<String>) {
        const MAX_CHAIN_DEPTH: usize = 8;
        const MAX_INHERITED_STAGES_TOTAL: usize = 131_072;

        let mut chain_keys: Vec<String> = Vec::with_capacity(MAX_CHAIN_DEPTH);
        let mut inherited_stages_total = 0usize;
        for key in derived {
            // Collect ancestor keys (nearest base first) without cloning ancestor `ShaderDef`s.
            chain_keys.clear();
            let mut next = self
                .shaders
                .get(&key)
                .and_then(|d| d.base_shader.as_deref());
            while let Some(base_name) = next {
                let base_key = normalize_shader_name(base_name);
                if chain_keys.len() >= MAX_CHAIN_DEPTH
                    || base_key == key
                    || chain_keys.iter().any(|k| k == &base_key)
                {
                    break;
                }
                let Some(base) = self.shaders.get(&base_key) else {
                    break;
                };
                next = base.base_shader.as_deref();
                chain_keys.push(base_key);
            }

            if chain_keys.is_empty() {
                if let Some(def) = self.shaders.get_mut(&key) {
                    def.pbr_hint = derive_pbr_hint(def);
                }
                continue;
            }

            if let Some(mut def) = self.shaders.remove(&key) {
                for base_key in &chain_keys {
                    if let Some(base) = self.shaders.get(base_key) {
                        let clone_stages = inherited_stages_total < MAX_INHERITED_STAGES_TOTAL;
                        let before = def.stages.len();
                        inherit_from_base(&mut def, base, clone_stages);
                        inherited_stages_total = inherited_stages_total
                            .saturating_add(def.stages.len().saturating_sub(before));
                    }
                }
                def.pbr_hint = derive_pbr_hint(&def);
                self.shaders.insert(key, def);
            }
        }
    }

    /// Inserts (or replaces) a single [`ShaderDef`] keyed by its normalized name.
    pub fn insert(&mut self, shader: ShaderDef) {
        const MAX_LIBRARY_SHADERS: usize = 32_768;
        let key = normalize_shader_name(&shader.name);
        if self.shaders.len() >= MAX_LIBRARY_SHADERS && !self.shaders.contains_key(&key) {
            return;
        }
        if shader.base_shader.is_some() {
            self.has_base_shaders = true;
        }
        self.shaders.insert(key, shader);
    }

    /// Inserts `shader` unless a shader with the same normalized name is already present
    /// (first definition wins). Returns `true` if it was inserted.
    pub fn insert_if_absent(&mut self, shader: ShaderDef) -> bool {
        const MAX_LIBRARY_SHADERS: usize = 32_768;
        if self.shaders.len() >= MAX_LIBRARY_SHADERS {
            return false;
        }
        let core = strip_image_ext(shader.name.trim().trim_start_matches(['/', '\\']));
        if !core.bytes().any(|b| b == b'\\' || b.is_ascii_uppercase()) {
            if self.shaders.contains_key(core) {
                return false;
            }
            if shader.base_shader.is_some() {
                self.has_base_shaders = true;
            }
            self.shaders.insert(core.to_owned(), shader);
            return true;
        }
        let mut buf = [0u8; 256];
        if let Some(key) = normalize_shader_name_stack_core(core, &mut buf) {
            if self.shaders.contains_key(key) {
                return false;
            }
            if shader.base_shader.is_some() {
                self.has_base_shaders = true;
            }
            self.shaders.insert(key.to_owned(), shader);
            return true;
        }
        let key = normalize_shader_name_core(core);
        match self.shaders.entry(key) {
            std::collections::hash_map::Entry::Occupied(_) => false,
            std::collections::hash_map::Entry::Vacant(slot) => {
                if shader.base_shader.is_some() {
                    self.has_base_shaders = true;
                }
                slot.insert(shader);
                true
            }
        }
    }

    /// Looks up a shader by name (case-insensitive, stripping `.tga`/`.jpg`/etc. extensions).
    #[must_use]
    pub fn get(&self, name: &str) -> Option<&ShaderDef> {
        let core = strip_image_ext(name.trim().trim_start_matches(['/', '\\']));
        if !core.bytes().any(|b| b == b'\\' || b.is_ascii_uppercase()) {
            return self.shaders.get(core);
        }
        let mut buf = [0u8; 256];
        if let Some(key) = normalize_shader_name_stack_core(core, &mut buf) {
            self.shaders.get(key)
        } else {
            let key = normalize_shader_name_core(core);
            self.shaders.get(&key)
        }
    }

    /// Looks up a shader by name, borrowing it directly when present or synthesizing
    /// [`Self::default_for_texture`] when absent.
    #[must_use]
    pub fn get_or_default_cow(&self, name: &str) -> Cow<'_, ShaderDef> {
        match self.get(name) {
            Some(shader) => Cow::Borrowed(shader),
            None => Cow::Owned(Self::default_for_texture(name)),
        }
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
            sun_shader: None,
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
fn inherit_from_base(derived: &mut ShaderDef, base: &ShaderDef, allow_stage_clone: bool) {
    derived.surface_parms |= base.surface_parms;

    if allow_stage_clone && derived.stages.is_empty() && !base.stages.is_empty() {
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
    if derived.sun_shader.is_none() {
        derived.sun_shader.clone_from(&base.sun_shader);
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
