//! Resilient `winnow`-based parser for Quake 3 / Wolfenstein: Enemy Territory `.shader` scripts.

use std::borrow::Cow;
use std::collections::HashSet;

use glam::Vec3;
use winnow::ModalResult;
use winnow::ascii::{dec_uint, float, multispace1, till_line_ending};
use winnow::combinator::{alt, delimited, opt, terminated};
use winnow::prelude::*;
use winnow::token::{any, rest, take_until, take_while};

use crate::ir::{
    AlphaFunc, AlphaGen, BlendFactor, BlendFunc, CullMode, DeformVertexes, DepthFunc, DistanceCull,
    FogParms, FogVars, MapSource, RgbGen, ShaderDef, ShaderStage, SkyFogParms, SkyParms, SortKey,
    SunLightDef, SurfaceParms, TcGen, TcMod, WaveForm, WaveFunc,
};
use crate::pbr::{PbrSurfaceHint, derive_pbr_hint};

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

fn parse_shader_script_inner(
    source: &str,
    warned: &mut HashSet<String>,
    derive_pbr_for_derived: bool,
) -> Vec<ShaderDef> {
    let mut input = source;
    let mut shaders = Vec::new();
    let mut tokens: Vec<&str> = Vec::with_capacity(16);

    loop {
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

fn consume_bom(input: &mut &str) {
    let _: ModalResult<&str> = take_while(0.., '\u{feff}').parse_next(input);
}

fn consume_multispace1(input: &mut &str) {
    let _: ModalResult<&str> = multispace1.parse_next(input);
}

fn consume_line_comment(input: &mut &str) {
    let _: ModalResult<(&str, &str)> = ("//", till_line_ending).parse_next(input);
}

fn consume_hspace(input: &mut &str) {
    let _: ModalResult<&str> = take_while(0.., (' ', '\t', '\u{feff}')).parse_next(input);
}

fn consume_line_breaks(input: &mut &str) {
    let _: ModalResult<&str> = take_while(1.., ('\r', '\n')).parse_next(input);
}

/// Skip all whitespace (including newlines and UTF-8 BOM), `//` comments, and `/* ... */` comments.
fn skip_ws_and_comments(input: &mut &str) {
    loop {
        let before = input.len();

        consume_bom(input);
        consume_multispace1(input);

        if input.starts_with("//") {
            consume_line_comment(input);
        } else if input.starts_with("/*") {
            let _ = parse_block_comment(input);
        }

        if input.len() == before {
            break;
        }
    }
}

/// Parse a `/* ... */` block comment, returning the comment body (gracefully consuming to EOF if
/// unterminated).
fn parse_block_comment<'i>(input: &mut &'i str) -> ModalResult<&'i str> {
    let _ = "/*".parse_next(input)?;
    alt((terminated(take_until(0.., "*/"), "*/"), rest)).parse_next(input)
}

/// Skip horizontal whitespace and inline comments on the current line.
///
/// Returns `true` if a line break or line-ending comment was reached (ending the current directive).
fn skip_hspace_and_inline_comments(input: &mut &str) -> bool {
    loop {
        let before = input.len();
        consume_hspace(input);

        if input.starts_with("//") {
            consume_line_comment(input);
            return true;
        }

        if input.starts_with("/*") {
            if let Ok(body) = parse_block_comment(input)
                && (body.contains('\n') || body.contains('\r'))
            {
                return true;
            }
            continue;
        }

        if input.len() == before {
            return false;
        }
    }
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
    let mut end = 0usize;
    for (idx, ch) in s.char_indices() {
        if ch.is_whitespace() || matches!(ch, '{' | '}' | '"') {
            break;
        }
        if split_parens && matches!(ch, '(' | ')') {
            break;
        }
        if ch == '/' {
            let tail = &s[idx..];
            if tail.starts_with("//") || tail.starts_with("/*") {
                break;
            }
        }
        end = idx + ch.len_utf8();
    }
    let tok = &s[..end];
    *input = &s[end..];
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
            builder.stages.push(stage);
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

fn apply_surface_directive(
    builder: &mut ShaderBuilder,
    tokens: &[&str],
    warned: &mut HashSet<String>,
) {
    let Some(&head) = tokens.first() else {
        return;
    };
    let mut kw_buf = [0u8; 32];
    let kw = lower_keyword(head, &mut kw_buf);
    let args = &tokens[1..];

    match kw.as_ref() {
        "surfaceparm" => {
            if let Some(&flag_name) = args.first() {
                // Stock quirk (`etl_base_materials.shader`): `surfaceparm nopicmip` meant the
                // `nopicmip` surface directive.
                if flag_name.eq_ignore_ascii_case("nopicmip") {
                    builder.no_picmip = true;
                } else {
                    apply_surfaceparm(&mut builder.surface_parms, flag_name, warned);
                }
            }
        }
        "cull" => {
            if let Some(&mode) = args.first() {
                if mode.eq_ignore_ascii_case("front") || mode.eq_ignore_ascii_case("frontsided") {
                    builder.cull = CullMode::Front;
                } else if mode.eq_ignore_ascii_case("back")
                    || mode.eq_ignore_ascii_case("backsided")
                {
                    builder.cull = CullMode::Back;
                } else if mode.eq_ignore_ascii_case("none")
                    || mode.eq_ignore_ascii_case("disable")
                    || mode.eq_ignore_ascii_case("twosided")
                {
                    builder.cull = CullMode::None;
                } else {
                    warn_once(
                        warned,
                        &format!("cull:{}", mode.to_ascii_lowercase()),
                        "unknown cull mode",
                    );
                }
            }
        }
        "sort" => {
            if let Some(&arg) = args.first() {
                if let Some(named) = SortKey::from_name(arg) {
                    builder.explicit_sort = Some(named);
                } else if let Some(val) = parse_f32(arg) {
                    builder.explicit_sort = Some(SortKey(val));
                } else {
                    warn_once(
                        warned,
                        &format!("sort:{}", arg.to_ascii_lowercase()),
                        "unknown sort key",
                    );
                }
            }
        }
        "skyparms" => {
            let farbox = args
                .first()
                .copied()
                .filter(|&s| s != "-")
                .map(normalize_texture_path);
            let cloud_height = args
                .get(1)
                .copied()
                .and_then(|s| if s == "-" { Some(128.0) } else { parse_f32(s) })
                .unwrap_or(128.0);
            let nearbox = args
                .get(2)
                .copied()
                .filter(|&s| s != "-")
                .map(normalize_texture_path);
            builder.sky_parms = Some(SkyParms {
                farbox,
                cloud_height,
                nearbox,
            });
        }
        "fogparms" => {
            if let Some((color, rest)) = parse_vec3_prefix(args)
                && let Some(depth) = rest.first().and_then(|s| parse_f32(s))
            {
                builder.fog_parms = Some(FogParms {
                    color,
                    depth_for_opaque: depth,
                });
            }
        }
        "q3map_sun" | "q3map_sunext" => {
            if let (Some(r), Some(g), Some(b), Some(intensity), Some(yaw_deg), Some(pitch_deg)) = (
                args.first().and_then(|s| parse_f32(s)),
                args.get(1).and_then(|s| parse_f32(s)),
                args.get(2).and_then(|s| parse_f32(s)),
                args.get(3).and_then(|s| parse_f32(s)),
                args.get(4).and_then(|s| parse_f32(s)),
                args.get(5).and_then(|s| parse_f32(s)),
            ) {
                let deviance = args.get(6).and_then(|s| parse_f32(s));
                let samples = args
                    .get(7)
                    .and_then(|s| parse_u32(s).or_else(|| parse_f32(s).map(|v| v.max(0.0) as u32)));
                builder.sun_light = Some(SunLightDef {
                    color: Vec3::new(r, g, b),
                    intensity,
                    yaw_deg,
                    pitch_deg,
                    deviance,
                    samples,
                });
            }
        }
        "deformvertexes" => {
            if let Some(deform) = parse_deform_vertexes(args, warned) {
                builder.deform_vertexes.push(deform);
            }
        }
        "implicitmap" => {
            let tex = resolve_implicit_texture(args.first().copied(), &builder.name);
            builder.stages.push(ShaderStage {
                map: Some(MapSource::ImplicitMap(tex)),
                depth_write: true,
                ..ShaderStage::default()
            });
        }
        "implicitmask" => {
            let tex = resolve_implicit_texture(args.first().copied(), &builder.name);
            builder.stages.push(ShaderStage {
                map: Some(MapSource::ImplicitMask(tex)),
                alpha_func: Some(AlphaFunc::Ge128),
                depth_write: true,
                ..ShaderStage::default()
            });
        }
        "implicitblend" => {
            let tex = resolve_implicit_texture(args.first().copied(), &builder.name);
            builder.stages.push(ShaderStage {
                map: Some(MapSource::ImplicitBlend(tex)),
                blend_func: Some(BlendFunc::BLEND),
                depth_write: false,
                ..ShaderStage::default()
            });
        }
        "polygonoffset" => builder.polygon_offset = true,
        "nomipmaps" | "nomipmap" => builder.no_mipmaps = true,
        // `nopicmips` is a stock typo (stalingrad, mlb_daybreak, UJE terrain) for `nopicmip`.
        "nopicmip" | "nopicmips" => builder.no_picmip = true,
        "skyfogvars" => {
            if let Some((color, rest)) = parse_vec3_prefix(args)
                && let Some(density) = rest.first().and_then(|s| parse_f32(s))
            {
                builder.sky_fog = Some(SkyFogParms { color, density });
            }
        }
        "fogvars" | "waterfogvars" => {
            if let Some((color, rest)) = parse_vec3_prefix(args)
                && let Some(value) = rest.first().and_then(|s| parse_f32(s))
            {
                let vars = Some(FogVars { color, value });
                if kw == "fogvars" {
                    builder.fog_vars = vars;
                } else {
                    builder.water_fog_vars = vars;
                }
            }
        }
        "distancecull" => {
            if let (Some(inner), Some(outer), Some(threshold)) = (
                args.first().and_then(|s| parse_f32(s)),
                args.get(1).and_then(|s| parse_f32(s)),
                args.get(2).and_then(|s| parse_f32(s)),
            ) {
                builder.distance_cull = DistanceCull::new(inner, outer, threshold);
            }
        }
        "q3map_baseshader" => {
            if let Some(&base) = args.first() {
                builder.base_shader = Some(normalize_texture_path(base));
            }
        }
        "nofog" => builder.no_fog = true,
        "portal" => {
            if builder.explicit_sort.is_none() {
                builder.explicit_sort = Some(SortKey::PORTAL);
            }
        }
        "qer_editorimage" => {
            if let Some(&tex) = args.first() {
                builder.editor_image = Some(normalize_texture_path(tex));
            }
        }
        "q3map_surfacelight" => {
            if let Some(val) = args.first().and_then(|s| parse_f32(s)) {
                builder.surface_light = Some(val);
            }
        }
        "sunshader" => {
            if let Some(&shader_name) = args.first() {
                builder.sun_shader = Some(normalize_texture_path(shader_name));
            }
        }
        // Recognized Q3/W:ET compiler, editor, and engine-hint directives without IR fields.
        "nocompress" | "tesssize" | "entitymergable" | "foggen" | "fogonly"
        | "light" | "sky" | "backsided" | "cloudparms" | "allowcompress" | "nodynamiclight"
        | "lightmap" => {}
        // ET:Legacy renderer2 light-shader directives (`legacy_r2_light.shader` in the legacy
        // mod pak): meaningless to the renderer1 pipeline ETGold follows, accepted silently.
        "lightfalloffimage" => {}
        other if other.starts_with("q3map_") || other.starts_with("qer_") => {}
        _ => {
            warn_once(
                warned,
                &format!("surface:{kw}"),
                "skipping unknown shader directive",
            );
        }
    }
}

fn apply_surfaceparm(parms: &mut SurfaceParms, flag_name: &str, warned: &mut HashSet<String>) {
    let mut lower_buf = [0u8; 32];
    let lower = lower_keyword(flag_name, &mut lower_buf);
    let flag = match lower.as_ref() {
        "solid" => Some(SurfaceParms::SOLID),
        "lava" => Some(SurfaceParms::LAVA),
        "slime" => Some(SurfaceParms::SLIME),
        "water" => Some(SurfaceParms::WATER),
        "fog" => Some(SurfaceParms::FOG),
        "areaportal" => Some(SurfaceParms::AREAPORTAL),
        "playerclip" => Some(SurfaceParms::PLAYERCLIP),
        "monsterclip" => Some(SurfaceParms::MONSTERCLIP),
        "nodrop" => Some(SurfaceParms::NODROP),
        "origin" => Some(SurfaceParms::ORIGIN),
        "detail" => Some(SurfaceParms::DETAIL),
        "structural" => Some(SurfaceParms::STRUCTURAL),
        "trans" | "translucent" => Some(SurfaceParms::TRANSLUCENT),
        "ladder" => Some(SurfaceParms::LADDER),
        "nodamage" => Some(SurfaceParms::NODAMAGE),
        "slick" => Some(SurfaceParms::SLICK),
        "sky" => Some(SurfaceParms::SKY),
        "nodraw" => Some(SurfaceParms::NODRAW),
        "pointlight" => Some(SurfaceParms::POINTLIGHT),
        "nolightmap" => Some(SurfaceParms::NOLIGHTMAP),
        "nodlight" => Some(SurfaceParms::NODLIGHT),
        "nosteps" => Some(SurfaceParms::NOSTEPS),
        // ET:Legacy `infoParms[]` maps both `metal` and `metalsteps` to `SURF_METAL`.
        "metalsteps" | "metal" => Some(SurfaceParms::METALSTEPS),
        // `wood` is a stock shorthand for `woodsteps` (breakout2, saberpeak).
        "woodsteps" | "wood" => Some(SurfaceParms::WOODSTEPS),
        // `grassteps` is a stock typo (lighthouse.shader).
        "grasssteps" | "grassteps" => Some(SurfaceParms::GRASSSTEPS),
        "gravelsteps" => Some(SurfaceParms::GRAVELSTEPS),
        "carpetsteps" => Some(SurfaceParms::CARPETSTEPS),
        "snowsteps" => Some(SurfaceParms::SNOWSTEPS),
        "roofsteps" => Some(SurfaceParms::ROOFSTEPS),
        // ET:Legacy spells the rubble footstep parm `rubble`.
        "rubblesteps" | "rubble" => Some(SurfaceParms::RUBBLESTEPS),
        // Not ET engine flags; stock typos/variants (`stoneteps` in quotidian.shader,
        // `rocksteps` in UJE_xmas_warehouse.shader) kept as a stone material hint.
        "stonesteps" | "stoneteps" | "rocksteps" => Some(SurfaceParms::STONESTEPS),
        // ET uses `slag` for the slime contents flag.
        "slag" => Some(SurfaceParms::SLIME),
        // `noclip` (breakout2.shader) is not an ET parm; its intent is a non-colliding surface.
        "noclip" => Some(SurfaceParms::NONSOLID),
        "glass" => Some(SurfaceParms::GLASS),
        "alphashadow" => Some(SurfaceParms::ALPHASHADOW),
        "noimpact" => Some(SurfaceParms::NOIMPACT),
        "nomarks" => Some(SurfaceParms::NOMARKS),
        "nonsolid" => Some(SurfaceParms::NONSOLID),
        // Known W:ET / Q3Map2 compiler-only surfaceparms
        "landmine" | "monsterslick" | "monsterslicknorth" | "monsterslicksouth"
        | "monsterslickeast" | "monsterslickwest" | "clipmissile" | "clipshot" | "splash"
        | "lightfilter" | "ai_nosight" | "ai_nopass" | "ai_nopasslarge" | "antiportal"
        | "clusterportal" | "hint" | "lightgrid" | "skip" | "donotenter" | "botclip" | "dust"
        | "flesh" | "forcefield" | "nonopaque" | "donotenterlarge" => None,
        _ => {
            warn_once(
                warned,
                &format!("surfaceparm:{lower}"),
                "skipping unknown surfaceparm",
            );
            None
        }
    };

    if let Some(f) = flag {
        parms.insert(f);
    }
}

fn apply_stage_directive(
    stage: &mut StageBuilder,
    shader_name: &str,
    tokens: &[&str],
    warned: &mut HashSet<String>,
) {
    let Some(&head) = tokens.first() else {
        return;
    };
    let mut kw_buf = [0u8; 32];
    let kw = lower_keyword(head, &mut kw_buf);
    let args = &tokens[1..];

    match kw.as_ref() {
        "map" => {
            if let Some(&arg) = args.first() {
                stage.map = Some(parse_map_source(arg, false));
            }
        }
        "clampmap" => {
            if let Some(&arg) = args.first() {
                stage.map = Some(parse_map_source(arg, true));
            }
        }
        "lightmap" => {
            stage.map = Some(MapSource::Lightmap);
        }
        "animmap" => {
            if let Some(frequency) = args.first().and_then(|s| parse_f32(s)) {
                let frames = args[1..]
                    .iter()
                    .map(|s| normalize_texture_path(s))
                    .collect();
                stage.map = Some(MapSource::AnimMap { frequency, frames });
            }
        }
        "implicitmap" => {
            let tex = resolve_implicit_texture(args.first().copied(), shader_name);
            stage.map = Some(MapSource::ImplicitMap(tex));
        }
        "implicitmask" => {
            let tex = resolve_implicit_texture(args.first().copied(), shader_name);
            stage.map = Some(MapSource::ImplicitMask(tex));
            if stage.alpha_func.is_none() {
                stage.alpha_func = Some(AlphaFunc::Ge128);
            }
        }
        "implicitblend" => {
            let tex = resolve_implicit_texture(args.first().copied(), shader_name);
            stage.map = Some(MapSource::ImplicitBlend(tex));
            if stage.blend_func.is_none() {
                stage.blend_func = Some(BlendFunc::BLEND);
            }
        }
        // `blenfunc` is a stock typo (models_multiplayer.shader flagpole disc). ET:Legacy aborts the
        // whole shader on it; ETGold honours the author's evident intent instead.
        "blendfunc" | "blenfunc" => {
            if let Some(bf) = parse_blend_func(args, warned) {
                stage.blend_func = Some(bf);
            }
        }
        "alphafunc" => {
            if let Some(&arg) = args.first() {
                if arg.eq_ignore_ascii_case("gt0") {
                    stage.alpha_func = Some(AlphaFunc::Gt0);
                } else if arg.eq_ignore_ascii_case("lt128") {
                    stage.alpha_func = Some(AlphaFunc::Lt128);
                } else if arg.eq_ignore_ascii_case("ge128") {
                    stage.alpha_func = Some(AlphaFunc::Ge128);
                } else {
                    warn_once(
                        warned,
                        &format!("alphafunc:{}", arg.to_ascii_lowercase()),
                        "unknown alphaFunc",
                    );
                }
            }
        }
        "depthwrite" => {
            stage.explicit_depth_write = Some(true);
        }
        "depthfunc" => {
            if let Some(&arg) = args.first() {
                if arg.eq_ignore_ascii_case("lequal") {
                    stage.depth_func = DepthFunc::Lequal;
                } else if arg.eq_ignore_ascii_case("equal") {
                    stage.depth_func = DepthFunc::Equal;
                } else if arg.eq_ignore_ascii_case("less") {
                    stage.depth_func = DepthFunc::Less;
                } else if arg.eq_ignore_ascii_case("greater") {
                    stage.depth_func = DepthFunc::Greater;
                } else if arg.eq_ignore_ascii_case("gequal") {
                    stage.depth_func = DepthFunc::Gequal;
                } else if arg.eq_ignore_ascii_case("always") {
                    stage.depth_func = DepthFunc::Always;
                } else {
                    warn_once(
                        warned,
                        &format!("depthfunc:{}", arg.to_ascii_lowercase()),
                        "unknown depthFunc",
                    );
                }
            }
        }
        "rgbgen" => {
            if let Some(rgb) = parse_rgb_gen(args, warned) {
                // ET:Legacy `ParseStage`: `rgbGen vertex` implies `alphaGen vertex` unless an
                // alphaGen other than identity was already declared.
                if rgb == RgbGen::Vertex && stage.alpha_gen == AlphaGen::Identity {
                    stage.alpha_gen = AlphaGen::Vertex;
                }
                stage.rgb_gen = rgb;
            }
        }
        "alphagen" => {
            if let Some(alpha) = parse_alpha_gen(args, warned) {
                stage.alpha_gen = alpha;
            }
        }
        "tcgen" => {
            if let Some(tc) = parse_tc_gen(args, warned) {
                stage.explicit_tc_gen = Some(tc);
            }
        }
        "tcmod" => {
            if let Some(tm) = parse_tc_mod(args, warned) {
                stage.tc_mods.push(tm);
            }
        }
        "detail" => {
            stage.is_detail = true;
        }
        "fog" => {
            if let Some(&arg) = args.first() {
                if arg.eq_ignore_ascii_case("on") || arg == "1" {
                    stage.fog = Some(true);
                } else if arg.eq_ignore_ascii_case("off") || arg == "0" {
                    stage.fog = Some(false);
                }
            }
        }
        "videomap" => {
            if let Some(&path) = args.first() {
                let normalized = normalize_texture_path(path);
                if !normalized.is_empty() {
                    stage.map = Some(MapSource::VideoMap(normalized));
                }
            }
        }
        "alphamap" => {}
        // ET:Legacy renderer2 stage directives (`legacy_r2_light.shader` attenuation stages).
        // `colored` is renderer2's `rgbGen entity` + `alphaGen entity`; the rest only select
        // texture upload / clamp behaviour and the light attenuation slot.
        "colored" => {
            stage.rgb_gen = RgbGen::Entity;
            stage.alpha_gen = AlphaGen::Entity;
        }
        "stage" | "forcehighquality" | "highquality" | "zeroclamp" | "alphazeroclamp"
        | "edgeclamp" | "uncompressed" | "nopicmip" => {}
        // Stock quirk: a bare image path on its own stage line (lighthouse `models_seamine1`,
        // fueldump_christmas `quotidian.shader`) is treated as `map <path>`.
        _ if stage.map.is_none() && looks_like_image_path(head) => {
            stage.map = Some(parse_map_source(head, false));
        }
        _ => {
            warn_once(
                warned,
                &format!("stage:{kw}"),
                "skipping unknown shader stage directive",
            );
        }
    }
}

fn parse_map_source(arg: &str, clamp: bool) -> MapSource {
    if arg.eq_ignore_ascii_case("$lightmap") {
        MapSource::Lightmap
    } else if arg.eq_ignore_ascii_case("$whiteimage") {
        MapSource::WhiteImage
    } else if clamp {
        MapSource::ClampMap(normalize_texture_path(arg))
    } else {
        MapSource::Map(normalize_texture_path(arg))
    }
}

/// Returns `true` if `token` is a texture path with an image extension (`.tga`, `.jpg`, ...).
fn looks_like_image_path(token: &str) -> bool {
    let bytes = token.as_bytes();
    [".tga", ".jpg", ".jpeg", ".png", ".dds"].iter().any(|ext| {
        bytes.len() > ext.len()
            && bytes[bytes.len() - ext.len()..].eq_ignore_ascii_case(ext.as_bytes())
    })
}

fn resolve_implicit_texture(arg: Option<&str>, shader_name: &str) -> String {
    match arg {
        None | Some("-") => shader_name.to_owned(),
        Some(path) => normalize_texture_path(path),
    }
}

fn parse_blend_func(args: &[&str], warned: &mut HashSet<String>) -> Option<BlendFunc> {
    let first = *args.first()?;
    if first.eq_ignore_ascii_case("add") {
        return Some(BlendFunc::ADD);
    }
    if first.eq_ignore_ascii_case("filter") {
        return Some(BlendFunc::FILTER);
    }
    if first.eq_ignore_ascii_case("blend") {
        return Some(BlendFunc::BLEND);
    }

    let second = *args.get(1)?;
    let src = parse_blend_factor(first);
    let dst = parse_blend_factor(second);
    match (src, dst) {
        (Some(src), Some(dst)) => Some(BlendFunc::new(src, dst)),
        _ => {
            warn_once(
                warned,
                &format!(
                    "blendfunc:{}:{}",
                    first.to_ascii_lowercase(),
                    second.to_ascii_lowercase()
                ),
                "unknown blendFunc factors",
            );
            None
        }
    }
}

fn parse_blend_factor(tok: &str) -> Option<BlendFactor> {
    let mut buf = [0u8; 32];
    match lower_keyword(tok, &mut buf).as_ref() {
        "gl_one" => Some(BlendFactor::One),
        "gl_zero" => Some(BlendFactor::Zero),
        "gl_src_color" => Some(BlendFactor::SrcColor),
        "gl_one_minus_src_color" => Some(BlendFactor::OneMinusSrcColor),
        "gl_dst_color" => Some(BlendFactor::DstColor),
        "gl_one_minus_dst_color" => Some(BlendFactor::OneMinusDstColor),
        "gl_src_alpha" => Some(BlendFactor::SrcAlpha),
        "gl_one_minus_src_alpha" => Some(BlendFactor::OneMinusSrcAlpha),
        "gl_dst_alpha" => Some(BlendFactor::DstAlpha),
        "gl_one_minus_dst_alpha" => Some(BlendFactor::OneMinusDstAlpha),
        "gl_src_alpha_saturate" => Some(BlendFactor::SrcAlphaSaturate),
        _ => None,
    }
}

fn parse_rgb_gen(args: &[&str], warned: &mut HashSet<String>) -> Option<RgbGen> {
    let mut buf = [0u8; 32];
    let kind = lower_keyword(args.first()?, &mut buf);
    let rest = &args[1..];
    match kind.as_ref() {
        "identity" => Some(RgbGen::Identity),
        "identitylighting" => Some(RgbGen::IdentityLighting),
        "wave" => parse_waveform(rest).map(RgbGen::Wave),
        "entity" => Some(RgbGen::Entity),
        "oneminusentity" => Some(RgbGen::OneMinusEntity),
        "vertex" => Some(RgbGen::Vertex),
        "exactvertex" => Some(RgbGen::ExactVertex),
        "oneminusvertex" => Some(RgbGen::OneMinusVertex),
        "lightingdiffuse" => Some(RgbGen::LightingDiffuse),
        // Stock typo (`models_mapobjects.shader` flagpole); ET evaluates it as the stage default.
        "environment" => Some(RgbGen::Environment),
        "const" => parse_vec3_prefix(rest).map(|(c, _)| RgbGen::Const(c)),
        _ => {
            warn_once(warned, &format!("rgbgen:{kind}"), "unknown rgbGen mode");
            None
        }
    }
}

fn parse_alpha_gen(args: &[&str], warned: &mut HashSet<String>) -> Option<AlphaGen> {
    let mut buf = [0u8; 32];
    let kind = lower_keyword(args.first()?, &mut buf);
    let rest = &args[1..];
    match kind.as_ref() {
        "identity" => Some(AlphaGen::Identity),
        "wave" => parse_waveform(rest).map(AlphaGen::Wave),
        "entity" => Some(AlphaGen::Entity),
        "oneminusentity" => Some(AlphaGen::OneMinusEntity),
        "vertex" => Some(AlphaGen::Vertex),
        "oneminusvertex" => Some(AlphaGen::OneMinusVertex),
        "lightingspecular" => Some(AlphaGen::LightingSpecular),
        "portal" => Some(AlphaGen::Portal(
            rest.first().and_then(|s| parse_f32(s)).unwrap_or(256.0),
        )),
        "const" => Some(AlphaGen::Const(
            rest.first().and_then(|s| parse_f32(s)).unwrap_or(1.0),
        )),
        "normalzfade" => {
            // ET:Legacy defaults: alpha 1, bounds `-1 .. 1` when the bounds are omitted.
            let alpha = rest.first().and_then(|s| parse_f32(s)).unwrap_or(1.0);
            let (threshold, range) = match rest.get(1).and_then(|s| parse_f32(s)) {
                Some(lowest) => (
                    lowest,
                    rest.get(2).and_then(|s| parse_f32(s)).unwrap_or(0.0),
                ),
                None => (-1.0, 1.0),
            };
            Some(AlphaGen::NormalZFade {
                alpha,
                threshold,
                range,
            })
        }
        _ => {
            warn_once(warned, &format!("alphagen:{kind}"), "unknown alphaGen mode");
            None
        }
    }
}

fn parse_tc_gen(args: &[&str], warned: &mut HashSet<String>) -> Option<TcGen> {
    let mut buf = [0u8; 32];
    let kind = lower_keyword(args.first()?, &mut buf);
    let rest = &args[1..];
    match kind.as_ref() {
        "base" | "texture" => Some(TcGen::Base),
        "lightmap" => Some(TcGen::Lightmap),
        "environment" => Some(TcGen::Environment),
        "vector" => {
            let (s, tail) = parse_vec3_prefix(rest)?;
            let (t, _) = parse_vec3_prefix(tail)?;
            Some(TcGen::Vector { s, t })
        }
        _ => {
            warn_once(warned, &format!("tcgen:{kind}"), "unknown tcGen mode");
            None
        }
    }
}

fn parse_tc_mod(args: &[&str], warned: &mut HashSet<String>) -> Option<TcMod> {
    let mut buf = [0u8; 32];
    let kind = lower_keyword(args.first()?, &mut buf);
    let rest = &args[1..];
    match kind.as_ref() {
        "scroll" => {
            let s = rest.first().and_then(|v| parse_f32(v))?;
            let t = rest.get(1).and_then(|v| parse_f32(v))?;
            Some(TcMod::Scroll { s, t })
        }
        "rotate" => {
            let deg = rest.first().and_then(|v| parse_f32(v))?;
            Some(TcMod::Rotate(deg))
        }
        "scale" => {
            let s = rest.first().and_then(|v| parse_f32(v))?;
            let t = rest.get(1).and_then(|v| parse_f32(v))?;
            Some(TcMod::Scale { s, t })
        }
        "turb" => {
            // Standard: `tcMod turb <base> <amp> <phase> <freq>`,
            // also accept occasional `tcMod turb sin <base> <amp> <phase> <freq>`.
            let nums = if rest
                .first()
                .is_some_and(|tok| parse_wave_func(tok).is_some())
            {
                &rest[1..]
            } else {
                rest
            };
            let base = nums.first().and_then(|v| parse_f32(v))?;
            let amplitude = nums.get(1).and_then(|v| parse_f32(v))?;
            let phase = nums.get(2).and_then(|v| parse_f32(v))?;
            let freq = nums.get(3).and_then(|v| parse_f32(v))?;
            Some(TcMod::Turb {
                base,
                amplitude,
                phase,
                freq,
            })
        }
        "stretch" => parse_waveform(rest).map(TcMod::Stretch),
        "transform" => {
            let m00 = rest.first().and_then(|v| parse_f32(v))?;
            let m01 = rest.get(1).and_then(|v| parse_f32(v))?;
            let m10 = rest.get(2).and_then(|v| parse_f32(v))?;
            let m11 = rest.get(3).and_then(|v| parse_f32(v))?;
            let t0 = rest.get(4).and_then(|v| parse_f32(v))?;
            let t1 = rest.get(5).and_then(|v| parse_f32(v))?;
            Some(TcMod::Transform {
                m00,
                m01,
                m10,
                m11,
                t0,
                t1,
            })
        }
        "entitytranslate" => Some(TcMod::EntityTranslate),
        "swap" => Some(TcMod::Swap),
        _ => {
            warn_once(warned, &format!("tcmod:{kind}"), "unknown tcMod mode");
            None
        }
    }
}

fn parse_deform_vertexes(args: &[&str], warned: &mut HashSet<String>) -> Option<DeformVertexes> {
    let mut buf = [0u8; 32];
    let kind = lower_keyword(args.first()?, &mut buf);
    let rest = &args[1..];
    match kind.as_ref() {
        "wave" => {
            let div = rest.first().and_then(|v| parse_f32(v))?;
            let wave = parse_waveform(&rest[1..])?;
            Some(DeformVertexes::Wave { div, wave })
        }
        "autosprite" => Some(DeformVertexes::AutoSprite),
        "autosprite2" => Some(DeformVertexes::AutoSprite2),
        "bulge" => {
            let width = rest.first().and_then(|v| parse_f32(v))?;
            let height = rest.get(1).and_then(|v| parse_f32(v))?;
            let speed = rest.get(2).and_then(|v| parse_f32(v))?;
            Some(DeformVertexes::Bulge {
                width,
                height,
                speed,
            })
        }
        "move" => {
            let x = rest.first().and_then(|v| parse_f32(v))?;
            let y = rest.get(1).and_then(|v| parse_f32(v))?;
            let z = rest.get(2).and_then(|v| parse_f32(v))?;
            let wave = parse_waveform(&rest[3..])?;
            Some(DeformVertexes::Move {
                offset: Vec3::new(x, y, z),
                wave,
            })
        }
        "normal" => {
            let amplitude = rest.first().and_then(|v| parse_f32(v))?;
            let frequency = rest.get(1).and_then(|v| parse_f32(v))?;
            Some(DeformVertexes::Normal {
                amplitude,
                frequency,
            })
        }
        "projectionshadow" => Some(DeformVertexes::ProjectionShadow),
        // ET:Legacy `ParseDeform`: `text<n>` with an out-of-range digit falls back to `text0`.
        text if text.starts_with("text") => {
            let n = text.as_bytes().get(4).map_or(0, |b| b.wrapping_sub(b'0'));
            Some(DeformVertexes::Text(if n > 7 { 0 } else { n }))
        }
        _ => {
            warn_once(
                warned,
                &format!("deformvertexes:{kind}"),
                "unknown deformVertexes mode",
            );
            None
        }
    }
}

fn parse_wave_func(tok: &str) -> Option<WaveFunc> {
    let mut buf = [0u8; 32];
    match lower_keyword(tok, &mut buf).as_ref() {
        "sin" => Some(WaveFunc::Sin),
        "triangle" => Some(WaveFunc::Triangle),
        "square" => Some(WaveFunc::Square),
        "sawtooth" => Some(WaveFunc::Sawtooth),
        "inversesawtooth" => Some(WaveFunc::InverseSawtooth),
        "noise" => Some(WaveFunc::Noise),
        _ => None,
    }
}

fn parse_waveform(args: &[&str]) -> Option<WaveForm> {
    let func = args.first().and_then(|s| parse_wave_func(s))?;
    let base = args.get(1).and_then(|s| parse_f32(s))?;
    let amplitude = args.get(2).and_then(|s| parse_f32(s))?;
    let phase = args.get(3).and_then(|s| parse_f32(s))?;
    let freq = args.get(4).and_then(|s| parse_f32(s))?;
    Some(WaveForm {
        func,
        base,
        amplitude,
        phase,
        freq,
    })
}

/// Parse a 3-component vector either parenthesized `( x y z )` or bare `x y z`, returning the
/// parsed [`Vec3`] and remaining token slice.
fn parse_vec3_prefix<'a>(args: &'a [&'a str]) -> Option<(Vec3, &'a [&'a str])> {
    let (has_paren, slice) = if args.first() == Some(&"(") {
        (true, &args[1..])
    } else {
        (false, args)
    };

    let x = slice.first().and_then(|s| parse_f32(s))?;
    let y = slice.get(1).and_then(|s| parse_f32(s))?;
    let z = slice.get(2).and_then(|s| parse_f32(s))?;
    let mut rest = &slice[3..];
    if has_paren && rest.first() == Some(&")") {
        rest = &rest[1..];
    }
    Some((Vec3::new(x, y, z), rest))
}

fn parse_f32(tok: &str) -> Option<f32> {
    let mut input = tok;
    let res: ModalResult<f32> = float.parse_next(&mut input);
    let value = res.ok()?;
    if input.is_empty() && value.is_finite() {
        Some(value)
    } else {
        None
    }
}

fn parse_u32(tok: &str) -> Option<u32> {
    let mut input = tok;
    let res: ModalResult<u32> = dec_uint.parse_next(&mut input);
    let value = res.ok()?;
    if input.is_empty() { Some(value) } else { None }
}

fn normalize_texture_path(raw: &str) -> String {
    let trimmed = raw.trim().trim_start_matches(['/', '\\']);
    if !trimmed.contains('\\') {
        return trimmed.to_owned();
    }
    trimmed.replace('\\', "/")
}

fn warn_once(warned: &mut HashSet<String>, key: &str, message: &str) {
    if !warned.contains(key) {
        warned.insert(key.to_owned());
        tracing::warn!(directive = %key, "{message}");
    }
}
