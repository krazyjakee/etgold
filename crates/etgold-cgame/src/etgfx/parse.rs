//! `.etgfx` parser: tokens -> [`EtgfxFile`].
//!
//! Top level: `<keyword> <header args...>` on one line, then a `{ ... }` body (the brace may be
//! on the next line). Inside a body every statement is `<keyword> <args...>` ending at a newline,
//! `;` or `}`. Keywords are ASCII case-insensitive.
//!
//! Error policy:
//! - unknown top-level blocks, unknown keywords, unknown enum words (blend mode, velocity
//!   shape, ...) and nested blocks are skipped with one warning each (forward compatibility);
//! - a known keyword with unusable arguments (missing/non-numeric/too long) makes its block
//!   malformed and the whole block is dropped;
//! - out-of-range numbers are clamped; extra arguments are ignored with a warning.

use glam::Vec3;

use super::lexer::{Lexer, TokKind, Token};
use super::{
    AtmosphereDef, Binding, BlendMode, CONE_ANGLE_RANGE, ColorKey, DRAG_RANGE, EffectDef,
    EtgfxDiagnostics, EtgfxEvent, EtgfxFile, GRAVITY_RANGE, LIFETIME_RANGE, MAX_ATMOSPHERE_LEN,
    MAX_ATMOSPHERES, MAX_BINDINGS_PER_EVENT, MAX_COLOR_KEYS, MAX_EFFECTS, MAX_ETGFX_FILE_BYTES,
    MAX_MAP_GLOBS, MAX_NAME_LEN, MAX_PARTICLES_PER_EFFECT, MAX_SPAWNS_PER_BINDING, Orientation,
    RADIUS_RANGE, RangeF32, RangeU32, SIZE_RANGE, SPEED_RANGE, SizeOverLife, StockEffect,
    VelocityShape, normalize_effect_name, truncate_chars,
};

/// Maximum arguments collected per statement; further arguments are ignored.
const MAX_ARGS: usize = 16;

/// Parses one `.etgfx` source. Never fails: problems are reported through `diag` and the
/// affected statement or block is skipped. `source_path` is used for diagnostics and recorded
/// in the IR.
///
/// Sources larger than [`MAX_ETGFX_FILE_BYTES`] are rejected whole. At most [`MAX_EFFECTS`]
/// effects, [`MAX_BINDINGS_PER_EVENT`] bindings per event and [`MAX_ATMOSPHERES`] atmosphere
/// blocks are kept per file (the first ones in file order).
#[must_use]
pub fn parse_etgfx(source_path: &str, text: &str, diag: &mut EtgfxDiagnostics) -> EtgfxFile {
    let mut file = EtgfxFile::default();
    if text.len() > MAX_ETGFX_FILE_BYTES {
        diag.warn(&format!("cap:file:{source_path}"), || {
            format!(
                "{source_path}: {} bytes exceeds the {MAX_ETGFX_FILE_BYTES}-byte limit; skipped",
                text.len()
            )
        });
        return file;
    }
    Parser {
        lx: Lexer::new(text),
        src: source_path,
        diag,
    }
    .run(&mut file);
    file
}

/// One statement: keyword plus up to [`MAX_ARGS`] arguments.
struct Stmt<'a> {
    keyword: &'a str,
    line: u32,
    args: Vec<&'a str>,
    /// More arguments than [`MAX_ARGS`] were present.
    overflow: bool,
}

/// Why a statement could not be applied.
enum StmtError {
    /// Known keyword with unusable arguments: drop the block.
    Malformed(String),
}

type StmtResult = Result<(), StmtError>;

fn malformed(msg: impl Into<String>) -> StmtResult {
    Err(StmtError::Malformed(msg.into()))
}

struct Parser<'a, 'd> {
    lx: Lexer<'a>,
    src: &'a str,
    diag: &'d mut EtgfxDiagnostics,
}

impl<'a> Parser<'a, '_> {
    fn run(&mut self, file: &mut EtgfxFile) {
        while let Some(tok) = self.lx.next_token() {
            match tok.kind {
                TokKind::Semi => {}
                TokKind::Close => self.warn("stray-close", tok.line, "unexpected `}`".into()),
                TokKind::Open => {
                    self.warn(
                        "stray-open",
                        tok.line,
                        "block without a header skipped".into(),
                    );
                    self.skip_block();
                }
                TokKind::Word | TokKind::Quoted => {
                    let header = self.rest_of_statement(tok);
                    self.top_level(header, file);
                }
            }
        }
    }

    fn top_level(&mut self, header: Stmt<'a>, file: &mut EtgfxFile) {
        let kw = header.keyword;
        let line = header.line;
        // The body brace may follow on the next line.
        if !self.lx.peek().is_some_and(|t| t.kind == TokKind::Open) {
            self.warn(
                &format!("no-body:{}", kw.to_ascii_lowercase()),
                line,
                format!("`{kw}` without a `{{ ... }}` body skipped"),
            );
            return;
        }
        self.lx.next_token();

        if kw.eq_ignore_ascii_case("effect") {
            self.effect_block(&header, file);
        } else if kw.eq_ignore_ascii_case("on") {
            self.binding_block(&header, file);
        } else if kw.eq_ignore_ascii_case("atmosphere") {
            self.atmosphere_block(&header, file);
        } else {
            self.warn(
                &format!("unknown-block:{}", kw.to_ascii_lowercase()),
                line,
                format!("unknown block `{kw}` skipped"),
            );
            self.skip_block();
        }
    }

    // ---- effect ---------------------------------------------------------------------------

    fn effect_block(&mut self, header: &Stmt<'a>, file: &mut EtgfxFile) {
        let Some(&raw_name) = header.args.first() else {
            self.reject_header(header.line, "`effect` needs a name");
            return;
        };
        self.extra_args(header, 1);
        let name = normalize_effect_name(raw_name);
        if name.is_empty() || name.len() > MAX_NAME_LEN {
            let msg = format!(
                "effect name `{}` is empty or too long",
                truncate_chars(raw_name, 64)
            );
            self.reject_header(header.line, &msg);
            return;
        }
        let mut fx = EffectDef::with_defaults(name, self.src.to_owned());
        let ok = self.body(&format!("effect {}", fx.name), |p, st| {
            p.effect_stmt(&mut fx, st)
        });
        if !ok {
            return;
        }
        if fx.gradient.is_empty() {
            fx.gradient.extend_from_slice(&EffectDef::DEFAULT_GRADIENT);
        }
        fx.gradient.sort_by(|a, b| a.t.total_cmp(&b.t));
        if file.effects.len() >= MAX_EFFECTS {
            self.warn(
                "cap:effects",
                header.line,
                format!("more than {MAX_EFFECTS} effects"),
            );
            return;
        }
        file.effects.push(fx);
    }

    fn effect_stmt(&mut self, fx: &mut EffectDef, st: &Stmt<'a>) -> StmtResult {
        let kw = st.keyword.to_ascii_lowercase();
        match kw.as_str() {
            "count" => {
                let (lo, hi) = self.range_args(st, 2)?;
                let clamp = |v: f32| v.clamp(1.0, MAX_PARTICLES_PER_EFFECT as f32).round() as u32;
                let (lo, hi) = (clamp(lo), clamp(hi));
                fx.count = RangeU32 {
                    min: lo.min(hi),
                    max: lo.max(hi),
                };
            }
            "lifetime" => {
                let (lo, hi) = self.range_args(st, 2)?;
                fx.lifetime = clamp_range(lo, hi, LIFETIME_RANGE);
            }
            "sprite" => {
                let name = self.one_arg(st)?;
                let name = name.replace('\\', "/");
                if name.len() > MAX_NAME_LEN {
                    return malformed("sprite shader name too long");
                }
                fx.sprite = Some(name);
            }
            "size" => {
                let v = self.numbers(st, 1, 3)?;
                let c = |x: f32| x.clamp(SIZE_RANGE.0, SIZE_RANGE.1);
                fx.size = match *v.as_slice() {
                    [s] => SizeOverLife {
                        start: c(s),
                        mid: c(s),
                        end: c(s),
                    },
                    [s, e] => SizeOverLife {
                        start: c(s),
                        mid: c((s + e) * 0.5),
                        end: c(e),
                    },
                    [s, m, e, ..] => SizeOverLife {
                        start: c(s),
                        mid: c(m),
                        end: c(e),
                    },
                    [] => return malformed("size needs a value"),
                };
            }
            "color" => {
                let v = self.numbers(st, 4, 5)?;
                if fx.gradient.len() >= MAX_COLOR_KEYS {
                    self.warn(
                        "cap:color",
                        st.line,
                        format!("more than {MAX_COLOR_KEYS} colour keys; extra keys ignored"),
                    );
                    return Ok(());
                }
                let u = |x: f32| x.clamp(0.0, 1.0);
                fx.gradient.push(ColorKey {
                    t: u(v[0]),
                    rgba: [u(v[1]), u(v[2]), u(v[3]), v.get(4).copied().map_or(1.0, u)],
                });
            }
            "velocity" => self.velocity(fx, st)?,
            "gravity" => fx.gravity = self.one_number(st, GRAVITY_RANGE)?,
            "drag" => fx.drag = self.one_number(st, DRAG_RANGE)?,
            "radius" => fx.spawn_radius = self.one_number(st, RADIUS_RANGE)?,
            "blend" => {
                let mode = self.one_arg(st)?.to_ascii_lowercase();
                match mode.as_str() {
                    "add" | "additive" => fx.blend = BlendMode::Add,
                    "alpha" | "blend" => fx.blend = BlendMode::Alpha,
                    "premultiplied" | "premultiply" => fx.blend = BlendMode::Premultiplied,
                    "multiply" | "filter" => fx.blend = BlendMode::Multiply,
                    _ => self.unknown_word("blend", &mode, st.line),
                }
            }
            "orient" => {
                let mode = self.one_arg(st)?.to_ascii_lowercase();
                match mode.as_str() {
                    "billboard" => fx.orient = Orientation::Billboard,
                    "velocity" => fx.orient = Orientation::AlongVelocity,
                    _ => self.unknown_word("orient", &mode, st.line),
                }
            }
            _ => self.unknown_keyword("effect", st),
        }
        Ok(())
    }

    fn velocity(&mut self, fx: &mut EffectDef, st: &Stmt<'a>) -> StmtResult {
        let Some(shape) = st.args.first() else {
            return malformed("velocity needs a shape");
        };
        let shape = shape.to_ascii_lowercase();
        let nums = |p: &mut Self, min: usize, max: usize| -> Result<Vec<f32>, StmtError> {
            let rest = Stmt {
                keyword: st.keyword,
                line: st.line,
                args: st.args[1..].to_vec(),
                overflow: st.overflow,
            };
            p.numbers(&rest, min, max)
        };
        let speed = |v: &[f32]| {
            let lo = v[0];
            let hi = v.get(1).copied().unwrap_or(lo);
            clamp_range(lo, hi, SPEED_RANGE)
        };
        fx.velocity = match shape.as_str() {
            "sphere" => {
                let v = nums(self, 1, 2)?;
                VelocityShape::Sphere { speed: speed(&v) }
            }
            "cone" => {
                let v = nums(self, 2, 3)?;
                VelocityShape::Cone {
                    half_angle_deg: v[0].clamp(CONE_ANGLE_RANGE.0, CONE_ANGLE_RANGE.1),
                    speed: speed(&v[1..]),
                }
            }
            "direction" => {
                let v = nums(self, 4, 5)?;
                let dir = Vec3::new(v[0], v[1], v[2]);
                let dir = if dir.length_squared() > 1e-12 && dir.is_finite() {
                    dir.normalize()
                } else {
                    self.warn(
                        "zero-direction",
                        st.line,
                        "velocity direction is zero; using +Z".into(),
                    );
                    Vec3::Z
                };
                VelocityShape::Direction {
                    dir,
                    speed: speed(&v[3..]),
                }
            }
            _ => {
                self.unknown_word("velocity", &shape, st.line);
                return Ok(());
            }
        };
        Ok(())
    }

    // ---- on <event> -------------------------------------------------------------------------

    fn binding_block(&mut self, header: &Stmt<'a>, file: &mut EtgfxFile) {
        let Some(&event_word) = header.args.first() else {
            self.reject_header(header.line, "`on` needs an event");
            return;
        };
        let Some(event) = EtgfxEvent::from_keyword(event_word) else {
            self.warn(
                &format!("unknown-event:{}", event_word.to_ascii_lowercase()),
                header.line,
                format!("unknown event `on {event_word}` skipped"),
            );
            self.skip_block();
            return;
        };
        self.extra_args(header, 2);
        let filter = match header.args.get(1) {
            Some(f) if f.len() > MAX_NAME_LEN || f.is_empty() => {
                self.reject_header(header.line, "binding filter is empty or too long");
                return;
            }
            Some(f) => Some(f.to_ascii_lowercase()),
            None => None,
        };
        let mut binding = Binding {
            event,
            filter,
            spawns: Vec::new(),
            suppress: Vec::new(),
            source: self.src.to_owned(),
        };
        let ok = self.body(&format!("on {event}"), |p, st| {
            p.binding_stmt(&mut binding, st)
        });
        if !ok {
            return;
        }
        if file.bindings.iter().filter(|b| b.event == event).count() >= MAX_BINDINGS_PER_EVENT {
            self.warn(
                &format!("cap:bindings:{event}"),
                header.line,
                format!("more than {MAX_BINDINGS_PER_EVENT} `on {event}` bindings"),
            );
            return;
        }
        file.bindings.push(binding);
    }

    fn binding_stmt(&mut self, b: &mut Binding, st: &Stmt<'a>) -> StmtResult {
        let kw = st.keyword.to_ascii_lowercase();
        match kw.as_str() {
            "spawn" => {
                if st.args.is_empty() {
                    return malformed("spawn needs an effect name");
                }
                for raw in &st.args {
                    let name = normalize_effect_name(raw);
                    if name.is_empty() || name.len() > MAX_NAME_LEN {
                        return malformed("spawn effect name is empty or too long");
                    }
                    if b.spawns.contains(&name) {
                        continue;
                    }
                    if b.spawns.len() >= MAX_SPAWNS_PER_BINDING {
                        self.warn(
                            "cap:spawns",
                            st.line,
                            format!("more than {MAX_SPAWNS_PER_BINDING} spawns in a binding"),
                        );
                        break;
                    }
                    b.spawns.push(name);
                }
            }
            "suppress" => {
                if st.args.is_empty() {
                    return malformed("suppress needs a stock effect");
                }
                for raw in &st.args {
                    match StockEffect::from_keyword(raw) {
                        Some(s) if !b.suppress.contains(&s) => b.suppress.push(s),
                        Some(_) => {}
                        None => self.unknown_word("suppress", &raw.to_ascii_lowercase(), st.line),
                    }
                }
            }
            _ => self.unknown_keyword("on", st),
        }
        Ok(())
    }

    // ---- atmosphere -------------------------------------------------------------------------

    fn atmosphere_block(&mut self, header: &Stmt<'a>, file: &mut EtgfxFile) {
        self.extra_args(header, 0);
        let mut atmo = AtmosphereDef {
            maps: Vec::new(),
            unless_map_has: false,
            effect: String::new(),
            source: self.src.to_owned(),
        };
        let ok = self.body("atmosphere", |p, st| p.atmosphere_stmt(&mut atmo, st));
        if !ok {
            return;
        }
        if atmo.effect.is_empty() {
            self.drop_block(header.line, "`atmosphere` without `effect` dropped");
            return;
        }
        if atmo.maps.is_empty() {
            atmo.maps.push("*".to_owned());
        }
        if file.atmospheres.len() >= MAX_ATMOSPHERES {
            self.warn(
                "cap:atmospheres",
                header.line,
                format!("more than {MAX_ATMOSPHERES} atmosphere blocks"),
            );
            return;
        }
        file.atmospheres.push(atmo);
    }

    fn atmosphere_stmt(&mut self, a: &mut AtmosphereDef, st: &Stmt<'a>) -> StmtResult {
        let kw = st.keyword.to_ascii_lowercase();
        match kw.as_str() {
            "maps" => {
                if st.args.is_empty() {
                    return malformed("maps needs at least one glob");
                }
                if st.overflow {
                    self.warn(
                        "cap:args",
                        st.line,
                        format!("more than {MAX_ARGS} arguments"),
                    );
                }
                for raw in &st.args {
                    if raw.len() > MAX_NAME_LEN {
                        return malformed("map glob too long");
                    }
                    if a.maps.len() >= MAX_MAP_GLOBS {
                        self.warn(
                            "cap:maps",
                            st.line,
                            format!("more than {MAX_MAP_GLOBS} map globs; extra ignored"),
                        );
                        break;
                    }
                    a.maps.push(raw.to_ascii_lowercase());
                }
            }
            "unlessmaphas" => {
                self.extra_args(st, 0);
                a.unless_map_has = true;
            }
            "effect" => {
                if st.args.is_empty() {
                    return malformed("effect needs an atmosphere string");
                }
                // Normally one quoted token; tolerate an unquoted string split on spaces.
                let joined = st.args.join(" ");
                if joined.len() > MAX_ATMOSPHERE_LEN {
                    return malformed("atmosphere string too long");
                }
                a.effect = joined;
            }
            _ => self.unknown_keyword("atmosphere", st),
        }
        Ok(())
    }

    // ---- block machinery --------------------------------------------------------------------

    /// Parses statements until the closing `}` (the opening one is already consumed). Returns
    /// `false` when the block is malformed or unterminated, after warning once.
    fn body(
        &mut self,
        what: &str,
        mut stmt: impl FnMut(&mut Self, &Stmt<'a>) -> StmtResult,
    ) -> bool {
        let mut error: Option<(u32, String)> = None;
        loop {
            let Some(tok) = self.lx.next_token() else {
                let line = self.lx.line();
                self.drop_block(line, &format!("`{what}` is missing its closing `}}`"));
                return false;
            };
            match tok.kind {
                TokKind::Close => break,
                TokKind::Semi => {}
                TokKind::Open => {
                    self.warn(
                        "nested-block",
                        tok.line,
                        format!("nested block inside `{what}` skipped"),
                    );
                    self.skip_block();
                }
                TokKind::Word | TokKind::Quoted => {
                    let st = self.rest_of_statement(tok);
                    if error.is_none()
                        && let Err(StmtError::Malformed(msg)) = stmt(self, &st)
                    {
                        error = Some((st.line, format!("`{}`: {msg}", st.keyword)));
                    }
                }
            }
        }
        if let Some((line, msg)) = error {
            self.drop_block(line, &format!("malformed `{what}` dropped ({msg})"));
            return false;
        }
        true
    }

    /// Collects the arguments following `first` on the same line, stopping before `;` (which
    /// is consumed), `{` or `}` (left for the caller).
    fn rest_of_statement(&mut self, first: Token<'a>) -> Stmt<'a> {
        let mut st = Stmt {
            keyword: first.text,
            line: first.line,
            args: Vec::new(),
            overflow: false,
        };
        while let Some(tok) = self.lx.peek() {
            if tok.newline_before {
                break;
            }
            if tok.kind == TokKind::Semi {
                self.lx.next_token();
                break;
            }
            if !tok.is_value() {
                break;
            }
            self.lx.next_token();
            if st.args.len() < MAX_ARGS {
                st.args.push(tok.text);
            } else {
                st.overflow = true;
            }
        }
        st
    }

    /// Skips to the `}` matching an already consumed `{` (or EOF).
    fn skip_block(&mut self) {
        let mut depth: u32 = 1;
        while let Some(tok) = self.lx.next_token() {
            match tok.kind {
                TokKind::Open => depth = depth.saturating_add(1),
                TokKind::Close => {
                    depth -= 1;
                    if depth == 0 {
                        return;
                    }
                }
                _ => {}
            }
        }
    }

    /// Skips the body of a block whose header is unusable (its `{` is consumed), then warns.
    fn reject_header(&mut self, line: u32, msg: &str) {
        self.skip_block();
        self.drop_block(line, msg);
    }

    /// Warns that a block was dropped.
    fn drop_block(&mut self, line: u32, msg: &str) {
        self.warn(&format!("drop:{msg}"), line, msg.to_owned());
    }

    // ---- argument helpers -------------------------------------------------------------------

    fn one_arg(&mut self, st: &Stmt<'a>) -> Result<&'a str, StmtError> {
        let Some(&arg) = st.args.first() else {
            return Err(StmtError::Malformed("missing argument".into()));
        };
        self.extra_args(st, 1);
        Ok(arg)
    }

    fn one_number(&mut self, st: &Stmt<'a>, range: (f32, f32)) -> Result<f32, StmtError> {
        let v = self.numbers(st, 1, 1)?;
        Ok(v[0].clamp(range.0, range.1))
    }

    /// `<min> [max]` with `max` defaulting to `min`.
    fn range_args(&mut self, st: &Stmt<'a>, max: usize) -> Result<(f32, f32), StmtError> {
        let v = self.numbers(st, 1, max)?;
        Ok((v[0], v.get(1).copied().unwrap_or(v[0])))
    }

    /// Parses between `min` and `max` leading numeric arguments.
    fn numbers(&mut self, st: &Stmt<'a>, min: usize, max: usize) -> Result<Vec<f32>, StmtError> {
        if st.args.len() < min {
            return Err(StmtError::Malformed(format!(
                "expected at least {min} number(s), got {}",
                st.args.len()
            )));
        }
        self.extra_args(st, max);
        st.args
            .iter()
            .take(max)
            .map(|a| {
                parse_number(a).ok_or_else(|| {
                    StmtError::Malformed(format!("`{}` is not a number", truncate_chars(a, 32)))
                })
            })
            .collect()
    }

    fn extra_args(&mut self, st: &Stmt<'a>, max: usize) {
        if st.args.len() > max || st.overflow {
            let kw = st.keyword.to_ascii_lowercase();
            self.warn(
                &format!("extra-args:{kw}"),
                st.line,
                format!("extra arguments to `{}` ignored", st.keyword),
            );
        }
    }

    // ---- diagnostics ------------------------------------------------------------------------

    fn warn(&mut self, key: &str, line: u32, msg: String) {
        let src = self.src;
        self.diag.warn(key, || format!("{src}:{line}: {msg}"));
    }

    fn unknown_keyword(&mut self, block: &str, st: &Stmt<'a>) {
        let kw = st.keyword.to_ascii_lowercase();
        self.warn(
            &format!("unknown-keyword:{block}:{kw}"),
            st.line,
            format!("unknown keyword `{}` in `{block}` skipped", st.keyword),
        );
    }

    fn unknown_word(&mut self, keyword: &str, word: &str, line: u32) {
        self.warn(
            &format!("unknown-value:{keyword}:{word}"),
            line,
            format!("unknown `{keyword}` value `{word}` ignored"),
        );
    }
}

/// Strict finite float parse (`atof` leniency is not reproduced: `1.5x` is an error).
fn parse_number(s: &str) -> Option<f32> {
    if s.len() > 32 {
        return None;
    }
    s.parse::<f32>().ok().filter(|v| v.is_finite())
}

/// Orders and clamps a `min max` pair.
fn clamp_range(a: f32, b: f32, (lo, hi): (f32, f32)) -> RangeF32 {
    let (a, b) = (a.clamp(lo, hi), b.clamp(lo, hi));
    RangeF32 {
        min: a.min(b),
        max: a.max(b),
    }
}
