//! Parsing and pre-staging resolution for `maps/<map>.script` `remapshader` commands.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::Mutex;

use bevy::prelude::Handle;
use etgold_bsp::BspMap;
use etgold_shader::{ShaderLibrary, normalize_shader_name};
use etgold_vfs::Vfs;

use crate::render::material::{Q3EnhancedMaterial, shader_uses_lightmap};

/// Maximum `.script` size scanned for `remapshader` commands (4 MiB, matches `map_script`).
const MAX_SCRIPT_BYTES: usize = 4 * 1024 * 1024;

/// Maximum number of concurrent background-prepared map remap lists kept before commit.
const MAX_STASHED_PREPARED_MAPS: usize = 4;

/// One parsed `remapshader <from> <to>` command from a `maps/<map>.script` file.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ScriptShaderRemap {
    /// Normalized source shader name (`<from>`).
    pub from: String,
    /// Normalized target shader name (`<to>`).
    pub to: String,
}

/// Pre-staged remap target template specification discovered from `maps/<map>.script`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct PrewarmRemapTarget {
    /// Normalized target shader name (`<to>`).
    pub shader: String,
    /// Whether the target will be applied to a lightmapped BSP surface.
    pub has_lightmap: bool,
    /// Whether the target will be applied to a dynamic `.md3`/`.mdc` model surface.
    pub is_model: bool,
}

/// `.script` `remapshader` targets resolved during background `prepare_map`.
#[derive(Debug, Clone, Default)]
pub(crate) struct PreparedMapRemaps {
    /// Deduplicated target templates to pre-stage textures and materials for.
    pub targets: Vec<PrewarmRemapTarget>,
    /// Deduplicated `<from> -> <to>` pairs from `maps/<map>.script`.
    pub pairs: Vec<ScriptShaderRemap>,
}

/// Pre-built remap target material metadata consumed by
/// `pipeline_warmup::spawn_map_pipeline_warmup_system`.
#[derive(Debug, Clone)]
pub(crate) struct PrewarmedRemapWarmupEntry {
    /// Normalized source shader names (`<from>`) in `maps/<map>.script` that target this shader.
    pub source_shaders: Vec<String>,
    /// Pre-built template material handle.
    pub material: Handle<Q3EnhancedMaterial>,
    /// Whether this template was built for lightmapped BSP surfaces.
    pub has_lightmap: bool,
    /// Whether the target shader casts shadows (`!should_skip_shadow_caster`).
    pub casts_shadows: bool,
}

static PREPARED_MAP_REMAPS: Mutex<Vec<(usize, PreparedMapRemaps)>> = Mutex::new(Vec::new());

/// Hands off `.script` remap targets resolved during background `prepare_map` to the commit pass
/// keyed by `Arc::as_ptr(&bsp) as usize`.
pub(crate) fn stash_prepared_map_remaps(bsp_ptr: usize, remaps: PreparedMapRemaps) {
    let mut guard = PREPARED_MAP_REMAPS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    guard.retain(|(ptr, _)| *ptr != bsp_ptr);
    if guard.len() >= MAX_STASHED_PREPARED_MAPS {
        guard.remove(0);
    }
    guard.push((bsp_ptr, remaps));
}

pub(super) fn take_prepared_map_remaps(bsp_ptr: usize) -> Option<PreparedMapRemaps> {
    let mut guard = PREPARED_MAP_REMAPS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let idx = guard.iter().position(|(ptr, _)| *ptr == bsp_ptr)?;
    Some(guard.swap_remove(idx).1)
}

/// Normalized map stem (e.g. `"maps/goldrush.bsp"` -> `"goldrush"`).
fn normalize_map_stem(map_name: &str) -> &str {
    let trimmed = map_name.trim().trim_matches(['/', '\\']);
    let without_dir = trimmed.rsplit(['/', '\\']).next().unwrap_or(trimmed);
    without_dir
        .strip_suffix(".bsp")
        .or_else(|| without_dir.strip_suffix(".BSP"))
        .or_else(|| without_dir.strip_suffix(".egw"))
        .or_else(|| without_dir.strip_suffix(".EGW"))
        .unwrap_or(without_dir)
}

/// Strips `//` line comments and `/* ... */` block comments while preserving newlines and quoted
/// strings.
fn strip_script_comments(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    let mut in_quotes = false;
    while let Some(c) = chars.next() {
        if in_quotes {
            out.push(c);
            if c == '"' || c == '\n' {
                in_quotes = false;
            }
            continue;
        }
        if c == '"' {
            in_quotes = true;
            out.push(c);
        } else if c == '/' && chars.peek() == Some(&'/') {
            chars.next();
            for nc in chars.by_ref() {
                if nc == '\n' {
                    out.push('\n');
                    break;
                }
            }
        } else if c == '/' && chars.peek() == Some(&'*') {
            chars.next();
            while let Some(nc) = chars.next() {
                if nc == '\n' {
                    out.push('\n');
                } else if nc == '*' && chars.peek() == Some(&'/') {
                    chars.next();
                    break;
                }
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// Splits one script statement into whitespace-separated tokens, respecting `"quoted strings"`.
fn split_script_tokens(segment: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut chars = segment.chars().peekable();
    while let Some(&c) = chars.peek() {
        if c.is_whitespace() {
            chars.next();
            continue;
        }
        if c == '"' {
            chars.next();
            let mut tok = String::new();
            for nc in chars.by_ref() {
                if nc == '"' {
                    break;
                }
                tok.push(nc);
            }
            tokens.push(tok);
        } else {
            let mut tok = String::new();
            while let Some(&nc) = chars.peek() {
                if nc.is_whitespace() || nc == '"' {
                    break;
                }
                tok.push(nc);
                chars.next();
            }
            if !tok.is_empty() {
                tokens.push(tok);
            }
        }
    }
    tokens
}

/// Parses deduplicated `remapshader <from> <to>` pairs from a W:ET `.script` file.
///
/// Command matching is ASCII case-insensitive, ignores `remapshaderflush`, self-remaps, empty
/// arguments, malformed lines, `//` line comments, and `/* ... */` block comments, and respects
/// `"quoted tokens"`.
#[must_use]
pub fn parse_script_remap_pairs(script: &str) -> Vec<ScriptShaderRemap> {
    let cleaned = strip_script_comments(script);
    let mut out = Vec::new();
    let mut seen: HashSet<ScriptShaderRemap> = HashSet::new();

    for raw_line in cleaned.lines() {
        let bytes = raw_line.as_bytes();
        let mut seg_start = 0usize;
        let mut in_quotes = false;
        let mut i = 0usize;
        while i <= bytes.len() {
            let b = bytes.get(i).copied();
            if b == Some(b'"') {
                in_quotes = !in_quotes;
                i += 1;
                continue;
            }
            let is_brace = !in_quotes && matches!(b, Some(b'{') | Some(b'}'));
            if is_brace || i == bytes.len() {
                let seg = raw_line[seg_start..i].trim();
                if !seg.is_empty() {
                    let tokens = split_script_tokens(seg);
                    if tokens.len() >= 3 && tokens[0].eq_ignore_ascii_case("remapshader") {
                        let from = normalize_shader_name(&tokens[1]);
                        let to = normalize_shader_name(&tokens[2]);
                        if !from.is_empty() && !to.is_empty() && from != to {
                            let pair = ScriptShaderRemap { from, to };
                            if seen.insert(pair.clone()) {
                                out.push(pair);
                            }
                        }
                    }
                }
                seg_start = i + 1;
            }
            i += 1;
        }
    }
    out
}

/// Parses deduplicated normalized target (`<to>`) shader names from `remapshader` commands in a
/// W:ET `.script` file, preserving first-seen order.
#[must_use]
pub fn parse_script_remap_targets(script: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for pair in parse_script_remap_pairs(script) {
        if seen.insert(pair.to.clone()) {
            out.push(pair.to);
        }
    }
    out
}

/// Reads `maps/<map>.script` from `vfs` (bounded by [`MAX_SCRIPT_BYTES`]) and extracts all
/// deduplicated `remapshader <from> <to>` pairs.
#[must_use]
pub(crate) fn scan_map_script_remaps(vfs: &Vfs, map_name: &str) -> Vec<ScriptShaderRemap> {
    let stem = normalize_map_stem(map_name);
    if stem.is_empty() {
        return Vec::new();
    }
    let path = format!("maps/{stem}.script");
    match vfs.read_string(&path) {
        Ok(text) if text.len() <= MAX_SCRIPT_BYTES => parse_script_remap_pairs(&text),
        Ok(text) => {
            tracing::debug!(
                path,
                bytes = text.len(),
                "ignoring oversized map script while scanning remapshader targets"
            );
            Vec::new()
        }
        Err(_) => Vec::new(),
    }
}

/// Resolves `.script` `remapshader <from> <to>` commands against a map's BSP and prefetched model
/// shaders into deduplicated pre-staging targets.
#[must_use]
pub(crate) fn resolve_script_remap_targets(
    pairs: &[ScriptShaderRemap],
    shaders: &ShaderLibrary,
    bsp: &BspMap,
    material_keys: &BTreeSet<(usize, bool)>,
    model_shader_names: &BTreeSet<String>,
) -> PreparedMapRemaps {
    if pairs.is_empty() {
        return PreparedMapRemaps::default();
    }
    let mut bsp_usage: HashMap<String, (bool, bool)> = HashMap::new();
    for &(shader_idx, has_lightmap) in material_keys {
        if let Some(bsp_shader) = bsp.shaders.get(shader_idx) {
            let entry = bsp_usage
                .entry(normalize_shader_name(&bsp_shader.name))
                .or_default();
            if has_lightmap {
                entry.0 = true;
            } else {
                entry.1 = true;
            }
        }
    }
    let model_shaders: HashSet<String> = model_shader_names
        .iter()
        .map(|s| normalize_shader_name(s.as_str()))
        .collect();
    resolve_script_remap_targets_from_usage(pairs, shaders, &bsp_usage, &model_shaders)
}

pub(super) fn resolve_script_remap_targets_from_usage(
    pairs: &[ScriptShaderRemap],
    shaders: &ShaderLibrary,
    bsp_usage: &HashMap<String, (bool, bool)>,
    model_shaders: &HashSet<String>,
) -> PreparedMapRemaps {
    let mut targets = Vec::new();
    let mut seen: HashSet<PrewarmRemapTarget> = HashSet::new();
    let mut push_target = |shader: &str, has_lightmap: bool, is_model: bool| {
        let target = PrewarmRemapTarget {
            shader: shader.to_owned(),
            has_lightmap,
            is_model,
        };
        if seen.insert(target.clone()) {
            targets.push(target);
        }
    };

    for pair in pairs {
        let def = shaders.get_or_default_cow(&pair.to);
        if def.is_nodraw() || def.is_sky() {
            continue;
        }
        let mut matched = false;
        if let Some(&(has_lm, has_no_lm)) = bsp_usage.get(&pair.from) {
            if has_lm {
                push_target(&pair.to, true, false);
                matched = true;
            }
            if has_no_lm {
                push_target(&pair.to, false, false);
                matched = true;
            }
        }
        if model_shaders.contains(&pair.from) {
            push_target(&pair.to, false, true);
            matched = true;
        }
        if !matched {
            if pair.from.starts_with("models/") || pair.to.starts_with("models/") {
                push_target(&pair.to, false, true);
            } else {
                push_target(&pair.to, shader_uses_lightmap(&def), false);
            }
        }
    }

    PreparedMapRemaps {
        targets,
        pairs: pairs.to_vec(),
    }
}
