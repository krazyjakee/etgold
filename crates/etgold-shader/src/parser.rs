//! Resilient `winnow`-based parser for Quake 3 / Wolfenstein: Enemy Territory `.shader` scripts.

use std::borrow::Cow;
use std::collections::HashSet;

use glam::Vec3;
use winnow::ModalResult;
use winnow::ascii::{dec_uint, float};
use winnow::combinator::{delimited, opt};
use winnow::prelude::*;
use winnow::token::{any, take_while};

use crate::ir::{
    AlphaFunc, AlphaGen, BlendFactor, BlendFunc, CullMode, DeformVertexes, DepthFunc, DistanceCull,
    FogParms, FogVars, MapSource, RgbGen, ShaderDef, ShaderStage, SkyFogParms, SkyParms, SortKey,
    SunLightDef, SurfaceParms, TcGen, TcMod, WaveForm, WaveFunc,
};
use crate::pbr::{PbrSurfaceHint, derive_pbr_hint};

mod directives;

use directives::{
    apply_stage_directive, apply_surface_directive, normalize_texture_path, warn_once,
};

/// Lowercases an ASCII keyword onto a stack buffer (no heap allocation for `<= 32` bytes).
#[inline]
fn lower_keyword<'a>(s: &'a str, buf: &'a mut [u8; 32]) -> Cow<'a, str> {
    if !s.bytes().any(|b| b.is_ascii_uppercase()) {
        return Cow::Borrowed(s);
    }
    let bytes = s.as_bytes();
    if bytes.len() <= buf.len() {
        for (dst, &b) in buf.iter_mut().zip(bytes.iter()) {
            *dst = b.to_ascii_lowercase();
        }
        if let Ok(lowered) = std::str::from_utf8(&buf[..bytes.len()]) {
            return Cow::Borrowed(lowered);
        }
    }
    Cow::Owned(s.to_ascii_lowercase())
}

/// Parse all shader definitions from a `.shader` script source string.
///
/// This parser is designed to be resilient against messy community scripts:
/// - Handles `//` line comments and `/* ... */` block comments (including unterminated comments).
/// - Case-insensitive keywords and texture flags.
/// - Gracefully skips unknown directives with a single deduplicated `tracing::warn!` per unknown
///   directive name.
/// - Never panics on malformed, truncated, or unbalanced shader files.
#[must_use]
pub fn parse_shader_script(source: &str) -> Vec<ShaderDef> {
    let mut warned = HashSet::new();
    parse_shader_script_with_warnings(source, &mut warned)
}

/// Internal entry point allowing a shared warning-deduplication set across multiple script files.
pub(crate) fn parse_shader_script_with_warnings(
    source: &str,
    warned: &mut HashSet<String>,
) -> Vec<ShaderDef> {
    parse_shader_script_inner(source, warned, true)
}

/// Internal entry point used by [`crate::ShaderLibrary`] when `resolve_base_shaders` will run
/// immediately afterwards, skipping redundant initial PBR hint derivation on derived shaders.
pub(crate) fn parse_shader_script_for_library(
    source: &str,
    warned: &mut HashSet<String>,
) -> Vec<ShaderDef> {
    parse_shader_script_inner(source, warned, false)
}

/// Maximum shader definitions parsed from a single `.shader` script.
const MAX_SHADERS_PER_SCRIPT: usize = 8_192;

/// Maximum render stages accepted per shader definition.
pub(crate) const MAX_STAGES_PER_SHADER: usize = 64;

fn parse_shader_script_inner(
    source: &str,
    warned: &mut HashSet<String>,
    derive_pbr_for_derived: bool,
) -> Vec<ShaderDef> {
    let mut input = source;
    let mut shaders = Vec::new();
    let mut tokens: Vec<&str> = Vec::with_capacity(16);

    loop {
        if shaders.len() >= MAX_SHADERS_PER_SCRIPT {
            break;
        }
        skip_ws_and_comments(&mut input);
        if input.is_empty() {
            break;
        }

        if input.starts_with('}') {
            consume_any(&mut input);
            continue;
        }

        if input.starts_with('{') {
            skip_balanced_block(&mut input);
            continue;
        }

        let Some(raw_name) = parse_shader_name_token(&mut input) else {
            consume_any(&mut input);
            continue;
        };

        skip_ws_and_comments(&mut input);
        if !input.starts_with('{') {
            warn_once(
                warned,
                &format!("malformed_header:{}", raw_name.to_ascii_lowercase()),
                "skipping shader header token not followed by '{'",
            );
            continue;
        }

        // Consume opening '{' of shader block.
        consume_any(&mut input);
        let shader = parse_shader_body(
            normalize_texture_path(raw_name),
            &mut input,
            warned,
            &mut tokens,
            derive_pbr_for_derived,
        );
        shaders.push(shader);
    }

    shaders
}

fn consume_any(input: &mut &str) {
    let _: ModalResult<char> = any.parse_next(input);
}

fn consume_line_breaks(input: &mut &str) {
    let _: ModalResult<&str> = take_while(1.., ('\r', '\n')).parse_next(input);
}

/// Skip all whitespace (including newlines and UTF-8 BOM), `//` comments, and `/* ... */` comments.
fn skip_ws_and_comments(input: &mut &str) {
    let bytes = input.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    while i < len {
        match bytes[i] {
            b' ' | b'\t' | b'\r' | b'\n' => {
                i += 1;
            }
            0xEF if bytes.get(i + 1) == Some(&0xBB) && bytes.get(i + 2) == Some(&0xBF) => {
                // UTF-8 BOM (`\u{feff}`).
                i += 3;
            }
            b'/' if bytes.get(i + 1) == Some(&b'/') => {
                i += 2;
                while i < len && bytes[i] != b'\n' && bytes[i] != b'\r' {
                    i += 1;
                }
            }
            b'/' if bytes.get(i + 1) == Some(&b'*') => {
                i += 2;
                while i < len {
                    if bytes[i] == b'*' && bytes.get(i + 1) == Some(&b'/') {
                        i += 2;
                        break;
                    }
                    i += 1;
                }
            }
            _ => break,
        }
    }
    *input = &input[i..];
}

/// Skip horizontal whitespace and inline comments on the current line.
///
/// Returns `true` if a line break or line-ending comment was reached (ending the current directive).
fn skip_hspace_and_inline_comments(input: &mut &str) -> bool {
    let bytes = input.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    while i < len {
        match bytes[i] {
            b' ' | b'\t' => {
                i += 1;
            }
            0xEF if bytes.get(i + 1) == Some(&0xBB) && bytes.get(i + 2) == Some(&0xBF) => {
                i += 3;
            }
            b'/' if bytes.get(i + 1) == Some(&b'/') => {
                i += 2;
                while i < len && bytes[i] != b'\n' && bytes[i] != b'\r' {
                    i += 1;
                }
                *input = &input[i..];
                return true;
            }
            b'/' if bytes.get(i + 1) == Some(&b'*') => {
                i += 2;
                let mut saw_newline = false;
                while i < len {
                    let b = bytes[i];
                    if b == b'*' && bytes.get(i + 1) == Some(&b'/') {
                        i += 2;
                        break;
                    }
                    if b == b'\n' || b == b'\r' {
                        saw_newline = true;
                    }
                    i += 1;
                }
                if saw_newline {
                    *input = &input[i..];
                    return true;
                }
            }
            _ => break,
        }
    }
    *input = &input[i..];
    false
}

/// Parse a top-level shader name token (quoted or unquoted, stopping at whitespace, braces, or comments).
fn parse_shader_name_token<'i>(input: &mut &'i str) -> Option<&'i str> {
    if input.starts_with('"') {
        return parse_quoted_token(input).ok();
    }
    let slice = scan_unquoted(input, false);
    if slice.is_empty() { None } else { Some(slice) }
}

/// Parse a single directive token on a line (quoted, `(`, `)`, or unquoted word).
fn parse_directive_token<'i>(input: &mut &'i str) -> Option<&'i str> {
    if input.starts_with('"') {
        return parse_quoted_token(input).ok();
    }
    if input.starts_with('(') {
        let tok = &input[..1];
        *input = &input[1..];
        return Some(tok);
    }
    if input.starts_with(')') {
        let tok = &input[..1];
        *input = &input[1..];
        return Some(tok);
    }
    let slice = scan_unquoted(input, true);
    if slice.is_empty() { None } else { Some(slice) }
}

fn parse_quoted_token<'i>(input: &mut &'i str) -> ModalResult<&'i str> {
    delimited(
        '"',
        take_while(0.., |c: char| c != '"' && c != '\n' && c != '\r'),
        opt('"'),
    )
    .parse_next(input)
}

fn scan_unquoted<'i>(input: &mut &'i str, split_parens: bool) -> &'i str {
    let s = *input;
    let bytes = s.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    while i < len {
        let b = bytes[i];
        if b < 0x80 {
            if matches!(
                b,
                b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c | b'{' | b'}' | b'"'
            ) {
                break;
            }
            if split_parens && matches!(b, b'(' | b')') {
                break;
            }
            if b == b'/' && matches!(bytes.get(i + 1), Some(b'/' | b'*')) {
                break;
            }
            i += 1;
        } else {
            let tail = &s[i..];
            for (rel, ch) in tail.char_indices() {
                if ch.is_whitespace() || matches!(ch, '{' | '}' | '"') {
                    let end = i + rel;
                    let tok = &s[..end];
                    *input = &s[end..];
                    return tok;
                }
                if split_parens && matches!(ch, '(' | ')') {
                    let end = i + rel;
                    let tok = &s[..end];
                    *input = &s[end..];
                    return tok;
                }
                if ch == '/' {
                    let rest = &tail[rel..];
                    if rest.starts_with("//") || rest.starts_with("/*") {
                        let end = i + rel;
                        let tok = &s[..end];
                        *input = &s[end..];
                        return tok;
                    }
                }
            }
            *input = "";
            return s;
        }
    }
    let tok = &s[..i];
    *input = &s[i..];
    tok
}

/// Collect all tokens belonging to one directive line into `tokens`, stopping at newline,
/// `{`, `}`, or EOF.
fn parse_directive_line<'i>(input: &mut &'i str, tokens: &mut Vec<&'i str>) {
    tokens.clear();
    loop {
        let hit_eol = skip_hspace_and_inline_comments(input);
        if hit_eol || input.is_empty() {
            break;
        }
        if input.starts_with('\n') || input.starts_with('\r') {
            consume_line_breaks(input);
            break;
        }
        if input.starts_with('{') || input.starts_with('}') {
            break;
        }
        match parse_directive_token(input) {
            Some(tok) => tokens.push(tok),
            None => break,
        }
    }
}

/// Skip a balanced `{ ... }` block starting at `{` (respecting comments and quoted strings).
fn skip_balanced_block(input: &mut &str) {
    if !input.starts_with('{') {
        return;
    }
    consume_any(input);
    let mut depth = 1usize;
    while depth > 0 && !input.is_empty() {
        skip_ws_and_comments(input);
        if input.is_empty() {
            break;
        }
        if input.starts_with('{') {
            consume_any(input);
            depth += 1;
        } else if input.starts_with('}') {
            consume_any(input);
            depth -= 1;
        } else if input.starts_with('"') {
            let _ = parse_quoted_token(input);
        } else {
            consume_any(input);
        }
    }
}

struct ShaderBuilder {
    name: String,
    surface_parms: SurfaceParms,
    cull: CullMode,
    explicit_sort: Option<SortKey>,
    sky_parms: Option<SkyParms>,
    sun_light: Option<SunLightDef>,
    sun_shader: Option<String>,
    fog_parms: Option<FogParms>,
    sky_fog: Option<SkyFogParms>,
    fog_vars: Option<FogVars>,
    water_fog_vars: Option<FogVars>,
    distance_cull: Option<DistanceCull>,
    base_shader: Option<String>,
    deform_vertexes: Vec<DeformVertexes>,
    polygon_offset: bool,
    no_mipmaps: bool,
    no_picmip: bool,
    no_fog: bool,
    editor_image: Option<String>,
    surface_light: Option<f32>,
    stages: Vec<ShaderStage>,
}

impl ShaderBuilder {
    fn new(name: String) -> Self {
        Self {
            name,
            surface_parms: SurfaceParms::empty(),
            cull: CullMode::Front,
            explicit_sort: None,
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
            stages: Vec::new(),
        }
    }

    fn finish(self, derive_pbr_for_derived: bool) -> ShaderDef {
        let sort = self.explicit_sort.unwrap_or_else(|| self.infer_sort());
        let mut shader = ShaderDef {
            name: self.name,
            surface_parms: self.surface_parms,
            cull: self.cull,
            sort,
            sky_parms: self.sky_parms,
            sun_light: self.sun_light,
            sun_shader: self.sun_shader,
            fog_parms: self.fog_parms,
            sky_fog: self.sky_fog,
            fog_vars: self.fog_vars,
            water_fog_vars: self.water_fog_vars,
            distance_cull: self.distance_cull,
            base_shader: self.base_shader,
            deform_vertexes: self.deform_vertexes,
            polygon_offset: self.polygon_offset,
            no_mipmaps: self.no_mipmaps,
            no_picmip: self.no_picmip,
            no_fog: self.no_fog,
            editor_image: self.editor_image,
            surface_light: self.surface_light,
            stages: self.stages,
            pbr_hint: PbrSurfaceHint::default(),
        };
        if derive_pbr_for_derived || shader.base_shader.is_none() {
            shader.pbr_hint = derive_pbr_hint(&shader);
        }
        shader
    }

    fn infer_sort(&self) -> SortKey {
        if self.surface_parms.contains(SurfaceParms::SKY) || self.sky_parms.is_some() {
            return SortKey::SKY;
        }
        if self.polygon_offset {
            return SortKey::DECAL;
        }
        if let Some(first_stage) = self.stages.first()
            && let Some(blend) = first_stage.blend_func
            && blend.is_translucent()
        {
            if blend.is_additive() {
                return SortKey::ADDITIVE;
            }
            return SortKey::SEETHROUGH;
        }
        if self.surface_parms.contains(SurfaceParms::TRANSLUCENT)
            && self
                .stages
                .iter()
                .all(|s| s.blend_func.is_some_and(BlendFunc::is_translucent))
            && !self.stages.is_empty()
        {
            return SortKey::SEETHROUGH;
        }
        SortKey::OPAQUE
    }
}

fn parse_shader_body<'i>(
    name: String,
    input: &mut &'i str,
    warned: &mut HashSet<String>,
    tokens: &mut Vec<&'i str>,
    derive_pbr_for_derived: bool,
) -> ShaderDef {
    let mut builder = ShaderBuilder::new(name);

    loop {
        skip_ws_and_comments(input);
        if input.is_empty() {
            break;
        }
        if input.starts_with('}') {
            consume_any(input);
            break;
        }
        if input.starts_with('{') {
            consume_any(input);
            let stage = parse_stage_body(&builder.name, input, warned, tokens);
            if builder.stages.len() < MAX_STAGES_PER_SHADER {
                builder.stages.push(stage);
            }
            continue;
        }

        parse_directive_line(input, tokens);
        if tokens.is_empty() {
            consume_any(input);
            continue;
        }

        apply_surface_directive(&mut builder, tokens, warned);
    }

    builder.finish(derive_pbr_for_derived)
}

struct StageBuilder {
    map: Option<MapSource>,
    blend_func: Option<BlendFunc>,
    alpha_func: Option<AlphaFunc>,
    explicit_depth_write: Option<bool>,
    depth_func: DepthFunc,
    rgb_gen: RgbGen,
    alpha_gen: AlphaGen,
    explicit_tc_gen: Option<TcGen>,
    tc_mods: Vec<TcMod>,
    is_detail: bool,
    fog: Option<bool>,
}

impl StageBuilder {
    fn new() -> Self {
        Self {
            map: None,
            blend_func: None,
            alpha_func: None,
            explicit_depth_write: None,
            depth_func: DepthFunc::Lequal,
            rgb_gen: RgbGen::Identity,
            alpha_gen: AlphaGen::Identity,
            explicit_tc_gen: None,
            tc_mods: Vec::new(),
            is_detail: false,
            fog: None,
        }
    }

    fn finish(self) -> ShaderStage {
        let depth_write = self
            .explicit_depth_write
            .unwrap_or_else(|| self.blend_func.is_none());
        let tc_gen = self.explicit_tc_gen.unwrap_or({
            if matches!(self.map, Some(MapSource::Lightmap)) {
                TcGen::Lightmap
            } else {
                TcGen::Base
            }
        });
        ShaderStage {
            map: self.map,
            blend_func: self.blend_func,
            alpha_func: self.alpha_func,
            depth_write,
            depth_func: self.depth_func,
            rgb_gen: self.rgb_gen,
            alpha_gen: self.alpha_gen,
            tc_gen,
            tc_mods: self.tc_mods,
            is_detail: self.is_detail,
            fog: self.fog,
        }
    }
}

fn parse_stage_body<'i>(
    shader_name: &str,
    input: &mut &'i str,
    warned: &mut HashSet<String>,
    tokens: &mut Vec<&'i str>,
) -> ShaderStage {
    let mut stage = StageBuilder::new();

    loop {
        skip_ws_and_comments(input);
        if input.is_empty() {
            break;
        }
        if input.starts_with('}') {
            consume_any(input);
            break;
        }
        if input.starts_with('{') {
            skip_balanced_block(input);
            continue;
        }

        parse_directive_line(input, tokens);
        if tokens.is_empty() {
            consume_any(input);
            continue;
        }

        apply_stage_directive(&mut stage, shader_name, tokens, warned);
    }

    stage.finish()
}
