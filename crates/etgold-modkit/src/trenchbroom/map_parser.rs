use std::collections::BTreeMap;

use glam::{DVec3, Vec3};

use super::tex_proj::{TexProjection, face_projection};

/// Maximum entities accepted from a single TrenchBroom `.map` file.
pub const MAX_MAP_ENTITIES: usize = 16_384;
/// Maximum total brushes accepted across all entities in a `.map` file.
pub const MAX_MAP_BRUSHES: usize = 65_536;
/// Maximum planes accepted on a single convex brush.
pub const MAX_PLANES_PER_BRUSH: usize = 64;

/// Maximum key/value properties accepted on a single entity.
const MAX_PROPERTIES_PER_ENTITY: usize = 4_096;
/// Maximum brace nesting depth while skipping unsupported blocks (`patchDef2`, etc.).
const MAX_SKIP_DEPTH: usize = 32;
/// Maximum tokens skipped inside a single unsupported block.
const MAX_SKIP_TOKENS: usize = 1_000_000;
/// Maximum trailing texture/flag tokens on a single brush face line.
const MAX_FACE_TRAILING_TOKENS: usize = 64;
/// Half-extent (id units) of the initial face polygon built by `base_winding_for_plane`.
const MAX_WINDING_COORD: f64 = 1.0e7;
/// On-plane tolerance (id units) used when clipping face windings against brush half-spaces.
const WINDING_CLIP_EPSILON: f64 = 1e-3;

/// A single brush face half-space plane (`normal.dot(p) <= dist`) in id Tech 3 `+Z`-up space.
#[derive(Debug, Clone, PartialEq)]
pub struct MapPlane {
    /// Outward unit normal in id Tech 3 `+Z`-up space.
    pub normal: Vec3,
    /// Signed distance along [`Self::normal`] (`normal.dot(point_on_plane)`).
    pub dist: f32,
    /// Material or shader path referenced by this face.
    pub shader: String,
    /// Optional Q3 contents / surface flags / value triplet, surface flags only.
    pub surface_flags: u32,
    /// Texture projection of this face in texel units (`None` when the face line carries no
    /// usable Quake 3 / Valve 220 texture parameters).
    pub tex: Option<TexProjection>,
}

/// A convex brush parsed from a TrenchBroom Quake 3 `.map` file.
#[derive(Debug, Clone, PartialEq)]
pub struct MapBrush {
    /// Outward half-space planes bounding the convex solid.
    pub planes: Vec<MapPlane>,
    /// `true` when any face shader starts with `col_` (or `common/col_` / `textures/common/col_`).
    pub is_collision_hull: bool,
    /// Minimum corner of the convex brush's axis-aligned bounding box (id Tech 3 `+Z`-up).
    pub mins: Vec3,
    /// Maximum corner of the convex brush's axis-aligned bounding box (id Tech 3 `+Z`-up).
    pub maxs: Vec3,
}

/// An entity block parsed from a TrenchBroom Quake 3 `.map` file.
#[derive(Debug, Clone, PartialEq)]
pub struct MapEntity {
    /// Entity key/value pairs sorted by key.
    pub properties: BTreeMap<String, String>,
    /// Convex brushes attached to this entity (`worldspawn` or inline `func_*` / `trigger_*`).
    pub brushes: Vec<MapBrush>,
}

/// Parses a TrenchBroom Quake 3 (standard or Valve 220) `.map` file into entities and convex
/// brushes with computed half-space planes and exact AABB bounds.
///
/// Comments (`// ...`) and patch blocks (`patchDef2`, `patchDef3`, `brushDef`, `brushDef3`) are
/// skipped gracefully. Enforces [`MAX_MAP_ENTITIES`], [`MAX_MAP_BRUSHES`], and
/// [`MAX_PLANES_PER_BRUSH`] so untrusted inputs never panic or OOM.
///
/// # Errors
/// Returns a human-readable diagnostic describing syntax errors, degenerate/unbounded brushes,
/// or exceeded bounds.
pub fn parse_trenchbroom_map(text: &str) -> Result<Vec<MapEntity>, String> {
    let mut lexer = MapLexer::new(text);
    let mut entities = Vec::new();
    let mut total_brushes = 0usize;

    while let Some(token) = lexer.next_token()? {
        match token {
            Token::LBrace => {
                if entities.len() >= MAX_MAP_ENTITIES {
                    return Err(format!(
                        "line {}: entity count exceeds limit of {MAX_MAP_ENTITIES}",
                        lexer.line
                    ));
                }
                let entity = parse_entity(&mut lexer, &mut total_brushes)?;
                entities.push(entity);
            }
            other => {
                return Err(format!(
                    "line {}: expected '{{' to start entity, found {other:?}",
                    lexer.line
                ));
            }
        }
    }

    Ok(entities)
}

fn is_collision_shader(shader: &str) -> bool {
    let lower = shader.to_ascii_lowercase();
    lower.starts_with("col_")
        || lower.starts_with("common/col_")
        || lower.starts_with("textures/common/col_")
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Token<'a> {
    LBrace,
    RBrace,
    LParen,
    RParen,
    LBracket,
    RBracket,
    Quoted(String),
    Word(&'a str),
}

#[derive(Clone, Copy)]
struct MapLexer<'a> {
    src: &'a str,
    bytes: &'a [u8],
    pos: usize,
    line: usize,
}

impl<'a> MapLexer<'a> {
    fn new(src: &'a str) -> Self {
        Self {
            src,
            bytes: src.as_bytes(),
            pos: 0,
            line: 1,
        }
    }

    fn skip_ws_and_comments(&mut self) {
        while self.pos < self.bytes.len() {
            match self.bytes[self.pos] {
                b' ' | b'\t' | b'\r' => self.pos += 1,
                b'\n' => {
                    self.pos += 1;
                    self.line += 1;
                }
                b'/' if self.bytes.get(self.pos + 1) == Some(&b'/') => {
                    self.pos += 2;
                    while self.pos < self.bytes.len() && self.bytes[self.pos] != b'\n' {
                        self.pos += 1;
                    }
                }
                _ => break,
            }
        }
    }

    fn peek_token(&self) -> Result<Option<Token<'a>>, String> {
        let mut copy = *self;
        copy.next_token()
    }

    fn next_token(&mut self) -> Result<Option<Token<'a>>, String> {
        self.skip_ws_and_comments();
        if self.pos >= self.bytes.len() {
            return Ok(None);
        }
        match self.bytes[self.pos] {
            b'{' => {
                self.pos += 1;
                Ok(Some(Token::LBrace))
            }
            b'}' => {
                self.pos += 1;
                Ok(Some(Token::RBrace))
            }
            b'(' => {
                self.pos += 1;
                Ok(Some(Token::LParen))
            }
            b')' => {
                self.pos += 1;
                Ok(Some(Token::RParen))
            }
            b'[' => {
                self.pos += 1;
                Ok(Some(Token::LBracket))
            }
            b']' => {
                self.pos += 1;
                Ok(Some(Token::RBracket))
            }
            b'"' => self.read_quoted(),
            _ => {
                let start = self.pos;
                while self.pos < self.bytes.len() {
                    let b = self.bytes[self.pos];
                    if b.is_ascii_whitespace()
                        || matches!(b, b'{' | b'}' | b'(' | b')' | b'[' | b']' | b'"')
                        || (b == b'/' && self.bytes.get(self.pos + 1) == Some(&b'/'))
                    {
                        break;
                    }
                    self.pos += 1;
                }
                Ok(Some(Token::Word(&self.src[start..self.pos])))
            }
        }
    }

    fn read_quoted(&mut self) -> Result<Option<Token<'a>>, String> {
        let start_line = self.line;
        self.pos += 1; // opening '"'
        let mut out = String::new();
        let mut closed = false;
        while self.pos < self.bytes.len() {
            let Some(ch) = self.src[self.pos..].chars().next() else {
                break;
            };
            self.pos += ch.len_utf8();
            match ch {
                '"' => {
                    closed = true;
                    break;
                }
                '\\' => {
                    let Some(esc) = self.src[self.pos..].chars().next() else {
                        return Err(format!("line {start_line}: unterminated quoted string"));
                    };
                    self.pos += esc.len_utf8();
                    match esc {
                        'n' => out.push('\n'),
                        'r' => out.push('\r'),
                        't' => out.push('\t'),
                        '"' => out.push('"'),
                        '\\' => out.push('\\'),
                        other => {
                            out.push('\\');
                            out.push(other);
                        }
                    }
                }
                '\n' => {
                    self.line += 1;
                    out.push('\n');
                }
                other => out.push(other),
            }
        }
        if !closed {
            return Err(format!("line {start_line}: unterminated quoted string"));
        }
        Ok(Some(Token::Quoted(out)))
    }
}

fn parse_entity(lexer: &mut MapLexer<'_>, total_brushes: &mut usize) -> Result<MapEntity, String> {
    let start_line = lexer.line;
    let mut properties = BTreeMap::new();
    let mut brushes = Vec::new();

    loop {
        match lexer.next_token()? {
            Some(Token::RBrace) => {
                return Ok(MapEntity {
                    properties,
                    brushes,
                });
            }
            Some(Token::Quoted(key)) => {
                if properties.len() >= MAX_PROPERTIES_PER_ENTITY && !properties.contains_key(&key) {
                    return Err(format!(
                        "line {}: entity exceeds {MAX_PROPERTIES_PER_ENTITY} properties",
                        lexer.line
                    ));
                }
                let value = match lexer.next_token()? {
                    Some(Token::Quoted(v)) => v,
                    other => {
                        return Err(format!(
                            "line {}: expected quoted value for key '{key}', found {other:?}",
                            lexer.line
                        ));
                    }
                };
                properties.insert(key, value);
            }
            Some(Token::LBrace) => {
                let block_line = lexer.line;
                match lexer.peek_token()? {
                    Some(Token::LParen) => {
                        if *total_brushes >= MAX_MAP_BRUSHES {
                            return Err(format!(
                                "line {block_line}: brush count exceeds limit of {MAX_MAP_BRUSHES}"
                            ));
                        }
                        let brush = parse_brush(lexer, block_line)?;
                        *total_brushes += 1;
                        brushes.push(brush);
                    }
                    Some(Token::Word("patchDef2" | "patchDef3" | "brushDef" | "brushDef3")) => {
                        skip_balanced_block(lexer, block_line)?;
                    }
                    other => {
                        return Err(format!(
                            "line {block_line}: unexpected token {other:?} \
                             inside entity brush block"
                        ));
                    }
                }
            }
            Some(other) => {
                return Err(format!(
                    "line {}: unexpected token {other:?} inside entity",
                    lexer.line
                ));
            }
            None => {
                return Err(format!("line {start_line}: unclosed entity block"));
            }
        }
    }
}

fn skip_balanced_block(lexer: &mut MapLexer<'_>, start_line: usize) -> Result<(), String> {
    let mut depth = 1usize;
    let mut skipped = 0usize;
    while depth > 0 {
        skipped += 1;
        if skipped > MAX_SKIP_TOKENS {
            return Err(format!(
                "line {start_line}: skipped block exceeds {MAX_SKIP_TOKENS} tokens"
            ));
        }
        match lexer.next_token()? {
            Some(Token::LBrace) => {
                depth += 1;
                if depth > MAX_SKIP_DEPTH {
                    return Err(format!(
                        "line {}: nested block depth exceeds {MAX_SKIP_DEPTH}",
                        lexer.line
                    ));
                }
            }
            Some(Token::RBrace) => depth -= 1,
            Some(_) => {}
            None => return Err(format!("line {start_line}: unclosed skipped block")),
        }
    }
    Ok(())
}

fn parse_brush(lexer: &mut MapLexer<'_>, start_line: usize) -> Result<MapBrush, String> {
    let mut planes = Vec::new();
    let mut exact_planes = Vec::new();

    loop {
        match lexer.peek_token()? {
            Some(Token::RBrace) => {
                let _ = lexer.next_token()?;
                break;
            }
            Some(Token::LParen) => {
                if planes.len() >= MAX_PLANES_PER_BRUSH {
                    return Err(format!(
                        "line {}: brush exceeds limit of {MAX_PLANES_PER_BRUSH} planes",
                        lexer.line
                    ));
                }
                let face_line = lexer.line;
                let p0 = parse_point(lexer)?;
                let p1 = parse_point(lexer)?;
                let p2 = parse_point(lexer)?;

                let shader = match lexer.next_token()? {
                    Some(Token::Word(s)) if !s.is_empty() => s.to_owned(),
                    Some(Token::Quoted(s)) if !s.is_empty() => s,
                    other => {
                        return Err(format!(
                            "line {face_line}: expected shader name on brush face, found {other:?}"
                        ));
                    }
                };

                // Texture projection / surface flag parameters (Quake 3 or Valve 220) up to the
                // next face '(' or closing '}': bracketed numbers are Valve 220 axes.
                let mut trailing = 0usize;
                let mut in_bracket = false;
                let mut valve: Vec<f64> = Vec::new();
                let mut plain: Vec<f64> = Vec::new();
                while let Some(peek) = lexer.peek_token()? {
                    if matches!(peek, Token::LParen | Token::RBrace) {
                        break;
                    }
                    trailing += 1;
                    if trailing > MAX_FACE_TRAILING_TOKENS {
                        return Err(format!(
                            "line {face_line}: too many trailing parameters on brush face"
                        ));
                    }
                    match lexer.next_token()? {
                        Some(Token::LBracket) => in_bracket = true,
                        Some(Token::RBracket) => in_bracket = false,
                        Some(Token::Word(w)) if w.parse::<f64>().is_ok() => {
                            let v = w.parse::<f64>().unwrap_or(0.0);
                            if in_bracket {
                                valve.push(v);
                            } else {
                                plain.push(v);
                            }
                        }
                        other => {
                            return Err(format!(
                                "line {}: unexpected brush face parameter {other:?}",
                                lexer.line
                            ));
                        }
                    }
                }

                // id Tech 3 / TrenchBroom .map plane points are clockwise when viewed from outside
                // the brush, so `(p2 - p0).cross(p1 - p0)` yields the outward face normal.
                let raw_normal = (p2 - p0).cross(p1 - p0);
                let len = raw_normal.length();
                if !len.is_finite() || len < 1e-6 {
                    return Err(format!(
                        "line {face_line}: degenerate brush plane (collinear points)"
                    ));
                }
                let normal_d = raw_normal / len;
                let dist_d = normal_d.dot(p0);
                let normal = Vec3::new(normal_d.x as f32, normal_d.y as f32, normal_d.z as f32);
                let dist = dist_d as f32;
                if !normal.is_finite() || !dist.is_finite() {
                    return Err(format!("line {face_line}: non-finite brush plane"));
                }

                // Valve axes are kept separately, leaving rotation and two scales.
                let projection_len = if valve.is_empty() { 5 } else { 3 };
                let surface_flags = match plain.get(projection_len..) {
                    Some([_, flags, _])
                        if (0.0..=f64::from(u32::MAX)).contains(flags) && flags.fract() == 0.0 =>
                    {
                        *flags as u32
                    }
                    _ => 0,
                };
                planes.push(MapPlane {
                    surface_flags,
                    normal,
                    dist,
                    shader,
                    tex: face_projection(normal_d, &valve, &plain),
                });
                exact_planes.push((normal_d, dist_d));
            }
            Some(other) => {
                return Err(format!(
                    "line {}: expected '(' or '}}' in brush, found {other:?}",
                    lexer.line
                ));
            }
            None => return Err(format!("line {start_line}: unclosed brush")),
        }
    }

    if planes.len() < 4 {
        return Err(format!(
            "line {start_line}: brush has {} plane(s), need at least 4",
            planes.len()
        ));
    }

    let (mins, maxs) =
        compute_brush_bounds(&exact_planes).map_err(|msg| format!("line {start_line}: {msg}"))?;
    let is_collision_hull = planes.iter().any(|p| is_collision_shader(&p.shader));

    Ok(MapBrush {
        planes,
        is_collision_hull,
        mins,
        maxs,
    })
}

fn parse_point(lexer: &mut MapLexer<'_>) -> Result<DVec3, String> {
    let line = lexer.line;
    match lexer.next_token()? {
        Some(Token::LParen) => {}
        other => {
            return Err(format!(
                "line {line}: expected '(' to start plane point, found {other:?}"
            ));
        }
    }
    let x = parse_finite_f64(lexer, line)?;
    let y = parse_finite_f64(lexer, line)?;
    let z = parse_finite_f64(lexer, line)?;
    match lexer.next_token()? {
        Some(Token::RParen) => Ok(DVec3::new(x, y, z)),
        other => Err(format!(
            "line {}: expected ')' to end plane point, found {other:?}",
            lexer.line
        )),
    }
}

fn parse_finite_f64(lexer: &mut MapLexer<'_>, line: usize) -> Result<f64, String> {
    match lexer.next_token()? {
        Some(Token::Word(w)) => {
            let v: f64 = w
                .parse()
                .map_err(|_| format!("line {line}: invalid coordinate '{w}'"))?;
            if !v.is_finite() {
                return Err(format!("line {line}: non-finite coordinate '{w}'"));
            }
            Ok(v)
        }
        other => Err(format!(
            "line {line}: expected numeric coordinate, found {other:?}"
        )),
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PlaneSide {
    Front,
    Back,
    On,
}

fn base_winding_for_plane(normal: DVec3, dist: f64, out: &mut Vec<DVec3>) {
    let ax = normal.x.abs();
    let ay = normal.y.abs();
    let az = normal.z.abs();
    let vup = if az >= ax && az >= ay {
        DVec3::X
    } else {
        DVec3::Z
    };
    let vup = (vup - normal * vup.dot(normal)).normalize() * MAX_WINDING_COORD;
    let vright = vup.cross(normal);
    let org = normal * dist;

    out.clear();
    out.push(org - vright + vup);
    out.push(org + vright + vup);
    out.push(org + vright - vup);
    out.push(org - vright - vup);
}

#[inline]
fn clip_axis(n_axis: f64, dist: f64, p1: f64, p2: f64, t: f64) -> f64 {
    if n_axis == 1.0 {
        dist
    } else if n_axis == -1.0 {
        -dist
    } else {
        p1 + t * (p2 - p1)
    }
}

fn chop_winding_in_place(
    winding: &mut Vec<DVec3>,
    normal: DVec3,
    dist: f64,
    scratch: &mut Vec<DVec3>,
    dists: &mut Vec<f64>,
    sides: &mut Vec<PlaneSide>,
) {
    let n = winding.len();
    if n < 3 {
        winding.clear();
        return;
    }

    dists.clear();
    sides.clear();
    let mut front_count = 0usize;
    let mut back_count = 0usize;
    for &p in winding.iter() {
        let dot = normal.dot(p) - dist;
        dists.push(dot);
        let side = if dot > WINDING_CLIP_EPSILON {
            front_count += 1;
            PlaneSide::Front
        } else if dot < -WINDING_CLIP_EPSILON {
            back_count += 1;
            PlaneSide::Back
        } else {
            PlaneSide::On
        };
        sides.push(side);
    }
    if front_count == 0 {
        return;
    }
    if back_count == 0 {
        winding.clear();
        return;
    }

    dists.push(dists[0]);
    sides.push(sides[0]);

    scratch.clear();
    for i in 0..n {
        let p1 = winding[i];
        let s1 = sides[i];
        if s1 == PlaneSide::On {
            scratch.push(p1);
            continue;
        }
        if s1 == PlaneSide::Back {
            scratch.push(p1);
        }
        let s2 = sides[i + 1];
        if s2 == PlaneSide::On || s2 == s1 {
            continue;
        }
        let p2 = winding[(i + 1) % n];
        let dot = dists[i] / (dists[i] - dists[i + 1]);
        let mid = DVec3::new(
            clip_axis(normal.x, dist, p1.x, p2.x, dot),
            clip_axis(normal.y, dist, p1.y, p2.y, dot),
            clip_axis(normal.z, dist, p1.z, p2.z, dot),
        );
        scratch.push(mid);
    }

    std::mem::swap(winding, scratch);
    if winding.len() < 3 {
        winding.clear();
    }
}

pub(super) fn compute_brush_bounds(planes: &[(DVec3, f64)]) -> Result<(Vec3, Vec3), String> {
    let mut mins = DVec3::splat(f64::INFINITY);
    let mut maxs = DVec3::splat(f64::NEG_INFINITY);
    let mut found = false;

    let mut winding = Vec::with_capacity(16);
    let mut scratch = Vec::with_capacity(16);
    let mut dists = Vec::with_capacity(16);
    let mut sides = Vec::with_capacity(16);

    for (i, &(n_i, d_i)) in planes.iter().enumerate() {
        base_winding_for_plane(n_i, d_i, &mut winding);
        for (j, &(n_j, d_j)) in planes.iter().enumerate() {
            if i == j {
                continue;
            }
            chop_winding_in_place(&mut winding, n_j, d_j, &mut scratch, &mut dists, &mut sides);
            if winding.is_empty() {
                break;
            }
        }
        for &p in &winding {
            if !p.is_finite() {
                return Err("brush bounds overflow f64".to_owned());
            }
            mins = mins.min(p);
            maxs = maxs.max(p);
            found = true;
        }
    }

    if !found {
        return Err("brush has no bounded convex volume".to_owned());
    }
    let mins_f32 = Vec3::new(mins.x as f32, mins.y as f32, mins.z as f32);
    let maxs_f32 = Vec3::new(maxs.x as f32, maxs.y as f32, maxs.z as f32);
    if !mins_f32.is_finite() || !maxs_f32.is_finite() {
        return Err("brush bounds overflow f32".to_owned());
    }
    Ok((mins_f32, maxs_f32))
}
