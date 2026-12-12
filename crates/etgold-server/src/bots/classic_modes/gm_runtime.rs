//! Layer 2B sandboxed Omni-Bot `.gm` (GameMonkey Script) map-script compatibility runtime (#221).
//!
//! Executes the standard Omni-Bot ET `.gm` map-script subset under strict CPU, stack, memory,
//! thread, and string caps with zero FFI and zero `unsafe` code:
//! - `global Map`, `global OnMapLoad`, `global InitializeRoutes`, `OnTrigger`, `OnTriggerRegion`
//! - `SetAvailableMapGoals`, `SetGoalPriority`, `SetMapGoalProperties`, `SetGoalRole`,
//!   `ClearGoalRole`, `SetGoalGroup`
//! - `Util.MapDebugPrint`, `Util.ChangeSpawn`, `Util.ChangeSpawnForRole`, `Util.AddUsePoint`,
//!   `Util.SetMaxUsers`, `Util.SetMaxUsersInProgress`, `Util.SetMaxUsersInUse`,
//!   `Util.LimitToClass`, `Util.LimitToWeapon`, `Util.EnableGroup`, `Util.DisableGroup`,
//!   `Util.EnableGoal`, `Util.DisableGoal`, `Util.Routes`, `Util.SetGoalPosition`,
//!   `Util.SetGoalOffset`
//! - `Map.Routes`, `Map.Roles`, `WeaponTable`, `Server.MinClassCount`, `Wp.SetWaypointFlag`,
//!   `DynamicPathsUpdated`, `AABB`, `Vec3`/`Vector3`, and cooperative `sleep` / `thread` timers.
//!
//! Untrusted scripts cannot hang, OOM, or escape the sandbox; all violations terminate cleanly with
//! a bounded [`GmError`]. Pure Rust (Bevy-free), native id Tech 3 Z-up (`glam::Vec3`).

use std::collections::{BTreeMap, HashSet};

use etgold_physics::bg_classes::{
    WP_AKIMBO_COLT, WP_AKIMBO_LUGER, WP_AKIMBO_SILENCEDCOLT, WP_AKIMBO_SILENCEDLUGER, WP_BAZOOKA,
    WP_CARBINE, WP_COLT, WP_FG42, WP_FG42_SCOPE, WP_FLAMETHROWER, WP_GARAND, WP_GARAND_SCOPE,
    WP_GPG40, WP_GRENADE_LAUNCHER, WP_GRENADE_PINEAPPLE, WP_K43, WP_K43_SCOPE, WP_KAR98, WP_KNIFE,
    WP_KNIFE_KABAR, WP_LANDMINE, WP_LUGER, WP_M7, WP_MEDIC_SYRINGE, WP_MOBILE_BROWNING,
    WP_MOBILE_MG42, WP_MORTAR, WP_MORTAR2, WP_MP34, WP_MP40, WP_PANZERFAUST, WP_PLIERS,
    WP_SILENCED_COLT, WP_SILENCER, WP_SMOKE_BOMB, WP_SMOKE_MARKER, WP_STEN, WP_THOMPSON,
};
use etgold_physics::weapon::{WP_AMMO, WP_BINOCULARS, WP_DYNAMITE, WP_MEDKIT, WP_SATCHEL};
use glam::Vec3;
use thiserror::Error;

use super::map_script::normalize_match_text;
use super::roles::{BotRoleMask, RoleQuota};
use super::routes::{MAX_ROUTE_DEPTH, MAX_ROUTE_NODES};
use super::types::{GoalStance, GoalTeamMask};
use crate::bots::lifecycle::BotClass;
use crate::bots::path::BotTeam;

/// Maximum `.gm` source size accepted by the sandboxed parser (512 KiB).
pub const MAX_GM_SCRIPT_BYTES: usize = 512 * 1024;
/// Maximum lexical tokens permitted in one `.gm` script.
pub const MAX_GM_TOKENS: usize = 65_536;
/// Maximum parser AST nesting depth (guards against adversarial `((((...))))` inputs).
pub const MAX_GM_AST_DEPTH: usize = 48;
/// Maximum AST nodes allocated while parsing one `.gm` script.
pub const MAX_GM_AST_NODES: usize = 32_768;
/// Hard bytecode instruction step budget per `load` / `OnMapLoad` / `OnTrigger` / `tick` slice.
pub const MAX_VM_STEPS: usize = 50_000;
/// Hard cumulative heap allocation unit cap (tables, table entries, strings) across the VM.
pub const MAX_HEAP_VALUES: usize = 16_384;
/// Hard maximum byte length of any single VM string (prevents exponential `s = s + s` OOM).
pub const MAX_STRING_BYTES: usize = 4_096;
/// Maximum call frame nesting depth (guards against infinite recursion).
pub const MAX_STACK_DEPTH: usize = 32;
/// Maximum concurrent cooperative `thread(...)` fibers.
pub const MAX_THREADS: usize = 64;
/// Maximum [`GmCommand`] entries emitted during a single runtime invocation.
pub const MAX_COMMANDS_PER_STEP: usize = 2_048;
/// Maximum `OnTrigger` callbacks registered by one script.
pub const MAX_TRIGGERS: usize = 256;
/// Maximum `OnTriggerRegion` volumes registered by one script.
pub const MAX_TRIGGER_REGIONS: usize = 128;
/// Maximum retained `Util.MapDebugPrint` lines for telemetry/tests.
const MAX_DEBUG_MESSAGES: usize = 128;

/// Bounded error returned when an untrusted `.gm` script is malformed or breaches sandbox limits.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum GmError {
    #[error(".gm script exceeds maximum size ({MAX_GM_SCRIPT_BYTES} bytes)")]
    ScriptTooLarge,
    #[error(".gm script exceeds maximum token count ({MAX_GM_TOKENS})")]
    TokenLimitExceeded,
    #[error(".gm parse error: {0}")]
    ParseError(String),
    #[error(".gm script exceeds maximum AST nesting depth ({MAX_GM_AST_DEPTH})")]
    AstDepthExceeded,
    #[error(".gm script exceeds maximum AST node budget ({MAX_GM_AST_NODES})")]
    AstNodeLimitExceeded,
    #[error(".gm execution exceeded VM step budget ({MAX_VM_STEPS} steps)")]
    StepLimitExceeded,
    #[error(".gm execution exceeded heap allocation budget ({MAX_HEAP_VALUES} units)")]
    MemoryLimitExceeded,
    #[error(".gm execution exceeded call stack depth ({MAX_STACK_DEPTH})")]
    StackOverflow,
    #[error(".gm script exceeded concurrent thread limit ({MAX_THREADS})")]
    ThreadLimitExceeded,
    #[error(".gm runtime error: {0}")]
    RuntimeError(String),
}

/// Concurrency cap target for `Util.SetMaxUsers*`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GmMaxUsersMode {
    Both,
    InProgress,
    InUse,
}

/// Pure, side-effect-free gameplay command emitted by the sandboxed `.gm` VM and consumed by
/// [`super::stage_engine::StageProgressionEngine`].
#[derive(Debug, Clone, PartialEq)]
pub enum GmCommand {
    SetAvailableMapGoals {
        team: GoalTeamMask,
        available: bool,
        pattern: String,
    },
    SetGoalPriority {
        pattern: String,
        priority: f32,
        team: GoalTeamMask,
        class: Option<BotClass>,
    },
    SetGoalProperties {
        pattern: String,
        stance: Option<GoalStance>,
        min_camp_ms: Option<u32>,
        max_camp_ms: Option<u32>,
        radius: Option<f32>,
        role_priority_bonus: Option<f32>,
        aim_vectors: Vec<Vec3>,
    },
    SetGoalRole {
        pattern: String,
        roles: BotRoleMask,
    },
    ClearGoalRole {
        pattern: String,
        roles: BotRoleMask,
    },
    SetRoleQuotas {
        team: BotTeam,
        quotas: Vec<RoleQuota>,
    },
    ChangeSpawn {
        team: BotTeam,
        spawn_index: u8,
        role: Option<BotRoleMask>,
    },
    AddUsePoint {
        pattern: String,
        point: Vec3,
    },
    SetMaxUsers {
        pattern: String,
        count: usize,
        mode: GmMaxUsersMode,
    },
    LimitToClass {
        pattern: String,
        team: GoalTeamMask,
        classes: Vec<BotClass>,
    },
    LimitToWeapon {
        pattern: String,
        weapons: Vec<i32>,
    },
    SetGoalGroup {
        pattern: String,
        group: String,
    },
    SetGroupEnabled {
        group: String,
        team: GoalTeamMask,
        enabled: bool,
    },
    SetGoalPosition {
        pattern: String,
        pos: Vec3,
    },
    SetGoalOffset {
        pattern: String,
        offset: Vec3,
    },
    RegisterRouteBranch {
        goal_pattern: String,
        parent_node: Option<String>,
        target_node: String,
        weight: f32,
    },
    SetRouteNodeEnabled {
        node_name: String,
        enabled: bool,
    },
    SetNavGate {
        name: String,
        open: bool,
    },
    DynamicPathsUpdated,
    SetWeaponAvailability {
        team: Option<BotTeam>,
        class: Option<BotClass>,
        weapon_id: u8,
        available: bool,
    },
    SetMinClassCount {
        team: BotTeam,
        class: BotClass,
        min: usize,
    },
    MapDebugPrint {
        message: String,
    },
}

/// Optional metadata table passed as the `trigger` argument to `OnTrigger` callbacks.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GmTriggerInfo {
    pub entity_num: Option<i32>,
    pub entity_name: Option<String>,
    pub action: String,
}

/// Live entity position snapshot tested against registered `OnTriggerRegion` AABBs.
#[derive(Debug, Clone, PartialEq)]
pub struct GmRegionEntity {
    pub entity_num: i32,
    pub name: String,
    pub team: BotTeam,
    pub class: Option<BotClass>,
    pub pos: Vec3,
}

// ---------------------------------------------------------------------------
// Lexer
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
enum Tok {
    Ident(String),
    Int(i64),
    Float(f64),
    Str(String),
    // Keywords
    Global,
    Local,
    Member,
    Function,
    If,
    Else,
    While,
    For,
    ForEach,
    In,
    AndKw,
    OrKw,
    Return,
    Break,
    Continue,
    True,
    False,
    Null,
    This,
    // Delimiters
    LParen,
    RParen,
    LBrace,
    RBrace,
    LBracket,
    RBracket,
    Comma,
    Semi,
    Dot,
    Colon,
    Question,
    // Operators
    Assign,
    PlusAssign,
    MinusAssign,
    StarAssign,
    SlashAssign,
    PlusPlus,
    MinusMinus,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    Plus,
    Minus,
    Star,
    Slash,
    Percent,
    AndAnd,
    OrOr,
    Bang,
    BitAnd,
    BitOr,
    BitXor,
    Shl,
    Shr,
}

fn tokenize_gm(src: &str) -> Result<Vec<Tok>, GmError> {
    if src.len() > MAX_GM_SCRIPT_BYTES {
        return Err(GmError::ScriptTooLarge);
    }
    let bytes = src.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    let mut out = Vec::new();

    let push_tok = |out: &mut Vec<Tok>, tok: Tok| -> Result<(), GmError> {
        if out.len() >= MAX_GM_TOKENS {
            return Err(GmError::TokenLimitExceeded);
        }
        out.push(tok);
        Ok(())
    };

    while i < len {
        let b = bytes[i];
        if b.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        // Comments
        if b == b'/' && i + 1 < len && bytes[i + 1] == b'/' {
            i += 2;
            while i < len && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if b == b'/' && i + 1 < len && bytes[i + 1] == b'*' {
            i += 2;
            while i + 1 < len && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(len);
            continue;
        }
        // String literals: `"..."`, `'...'`, or raw backtick `` `...` ``
        if b == b'"' || b == b'\'' || b == b'`' {
            let quote = b;
            i += 1;
            let mut s = String::new();
            while i < len && bytes[i] != quote {
                if s.len() >= MAX_STRING_BYTES {
                    return Err(GmError::MemoryLimitExceeded);
                }
                if quote != b'`' && bytes[i] == b'\\' && i + 1 < len {
                    i += 1;
                    let ch = src[i..].chars().next().unwrap_or('\0');
                    let esc = match ch {
                        'n' => '\n',
                        'r' => '\r',
                        't' => '\t',
                        '\\' => '\\',
                        '"' => '"',
                        '\'' => '\'',
                        other => other,
                    };
                    s.push(esc);
                    i += ch.len_utf8();
                } else {
                    let ch = src[i..].chars().next().unwrap_or('\0');
                    s.push(ch);
                    i += ch.len_utf8();
                }
            }
            if i >= len || bytes[i] != quote {
                return Err(GmError::ParseError(
                    "unterminated string literal".to_owned(),
                ));
            }
            i += 1;
            push_tok(&mut out, Tok::Str(s))?;
            continue;
        }
        // Numbers (hex, int, float with optional `f` suffix)
        if b.is_ascii_digit() || (b == b'.' && i + 1 < len && bytes[i + 1].is_ascii_digit()) {
            let start = i;
            if b == b'0' && i + 1 < len && (bytes[i + 1] == b'x' || bytes[i + 1] == b'X') {
                i += 2;
                let hex_start = i;
                while i < len && bytes[i].is_ascii_hexdigit() {
                    i += 1;
                }
                let val = i64::from_str_radix(&src[hex_start..i], 16)
                    .map_err(|_| GmError::ParseError("invalid hex literal".to_owned()))?;
                push_tok(&mut out, Tok::Int(val))?;
                continue;
            }
            let mut is_float = false;
            while i < len && bytes[i].is_ascii_digit() {
                i += 1;
            }
            if i < len && bytes[i] == b'.' {
                is_float = true;
                i += 1;
                while i < len && bytes[i].is_ascii_digit() {
                    i += 1;
                }
            }
            let num_end = i;
            if i < len && (bytes[i] == b'f' || bytes[i] == b'F') {
                is_float = true;
                i += 1;
            }
            let slice = &src[start..num_end];
            if is_float {
                let f = slice
                    .parse::<f64>()
                    .map_err(|_| GmError::ParseError(format!("invalid float '{slice}'")))?;
                push_tok(&mut out, Tok::Float(f))?;
            } else {
                let n = slice
                    .parse::<i64>()
                    .map_err(|_| GmError::ParseError(format!("invalid int '{slice}'")))?;
                push_tok(&mut out, Tok::Int(n))?;
            }
            continue;
        }
        // Identifiers & keywords
        if b.is_ascii_alphabetic() || b == b'_' {
            let start = i;
            while i < len && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            let ident = &src[start..i];
            let tok = match ident {
                "global" => Tok::Global,
                "local" => Tok::Local,
                "member" => Tok::Member,
                "function" => Tok::Function,
                "if" => Tok::If,
                "else" => Tok::Else,
                "while" => Tok::While,
                "for" => Tok::For,
                "foreach" => Tok::ForEach,
                "in" => Tok::In,
                "and" => Tok::AndKw,
                "or" => Tok::OrKw,
                "return" => Tok::Return,
                "break" => Tok::Break,
                "continue" => Tok::Continue,
                "true" => Tok::True,
                "false" => Tok::False,
                "null" => Tok::Null,
                "this" => Tok::This,
                _ => Tok::Ident(ident.to_owned()),
            };
            push_tok(&mut out, tok)?;
            continue;
        }
        // Two-char operators
        if i + 1 < len {
            let pair = (b, bytes[i + 1]);
            let two = match pair {
                (b'=', b'=') => Some(Tok::Eq),
                (b'!', b'=') => Some(Tok::Ne),
                (b'<', b'<') => Some(Tok::Shl),
                (b'>', b'>') => Some(Tok::Shr),
                (b'<', b'=') => Some(Tok::Le),
                (b'>', b'=') => Some(Tok::Ge),
                (b'&', b'&') => Some(Tok::AndAnd),
                (b'|', b'|') => Some(Tok::OrOr),
                (b'+', b'=') => Some(Tok::PlusAssign),
                (b'-', b'=') => Some(Tok::MinusAssign),
                (b'*', b'=') => Some(Tok::StarAssign),
                (b'/', b'=') => Some(Tok::SlashAssign),
                (b'+', b'+') => Some(Tok::PlusPlus),
                (b'-', b'-') => Some(Tok::MinusMinus),
                _ => None,
            };
            if let Some(tok) = two {
                i += 2;
                push_tok(&mut out, tok)?;
                continue;
            }
        }
        // Single-char operators & punctuation
        let single = match b {
            b'(' => Tok::LParen,
            b')' => Tok::RParen,
            b'{' => Tok::LBrace,
            b'}' => Tok::RBrace,
            b'[' => Tok::LBracket,
            b']' => Tok::RBracket,
            b',' => Tok::Comma,
            b';' => Tok::Semi,
            b'.' => Tok::Dot,
            b':' => Tok::Colon,
            b'?' => Tok::Question,
            b'=' => Tok::Assign,
            b'<' => Tok::Lt,
            b'>' => Tok::Gt,
            b'+' => Tok::Plus,
            b'-' => Tok::Minus,
            b'*' => Tok::Star,
            b'/' => Tok::Slash,
            b'%' => Tok::Percent,
            b'!' => Tok::Bang,
            b'&' => Tok::BitAnd,
            b'|' => Tok::BitOr,
            b'^' => Tok::BitXor,
            other => {
                return Err(GmError::ParseError(format!(
                    "unexpected character '{}'",
                    char::from(other)
                )));
            }
        };
        i += 1;
        push_tok(&mut out, single)?;
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// AST & Bounded Recursive-Descent Parser
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum VarScope {
    Global,
    Local,
    Member,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum UnaryOp {
    Neg,
    Not,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BinOp {
    Add,
    Sub,
    Mul,
    Div,
    Mod,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    BitAnd,
    BitOr,
    BitXor,
    Shl,
    Shr,
    LogAnd,
    LogOr,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AssignOp {
    Set,
    Add,
    Sub,
    Mul,
    Div,
}

#[derive(Debug, Clone)]
enum TableEntry {
    Indexed(Expr),
    Named(String, Expr),
    Computed(Expr, Expr),
}

#[derive(Debug, Clone)]
enum Expr {
    Null,
    Bool(bool),
    Int(i64),
    Float(f64),
    Str(String),
    Ident(String),
    This,
    Table(Vec<TableEntry>),
    Func {
        params: Vec<String>,
        body: Vec<Stmt>,
    },
    Member {
        object: Box<Expr>,
        field: String,
    },
    Index {
        object: Box<Expr>,
        index: Box<Expr>,
    },
    Call {
        callee: Box<Expr>,
        args: Vec<Expr>,
    },
    Unary {
        op: UnaryOp,
        expr: Box<Expr>,
    },
    Binary {
        op: BinOp,
        lhs: Box<Expr>,
        rhs: Box<Expr>,
    },
    Assign {
        target: Box<Expr>,
        op: AssignOp,
        value: Box<Expr>,
    },
    IncDec {
        target: Box<Expr>,
        inc: bool,
        prefix: bool,
    },
    Ternary {
        cond: Box<Expr>,
        then_expr: Box<Expr>,
        else_expr: Box<Expr>,
    },
}

#[derive(Debug, Clone)]
enum Stmt {
    Block(Vec<Stmt>),
    Switch {
        value: Expr,
        cases: Vec<(Expr, Stmt)>,
        fallback: Option<Box<Stmt>>,
    },
    VarDecl {
        scope: VarScope,
        name: String,
        init: Option<Expr>,
    },
    Expr(Expr),
    If {
        cond: Expr,
        then_branch: Box<Stmt>,
        else_branch: Option<Box<Stmt>>,
    },
    While {
        cond: Expr,
        body: Box<Stmt>,
    },
    For {
        init: Option<Box<Stmt>>,
        cond: Option<Expr>,
        step: Option<Expr>,
        body: Box<Stmt>,
    },
    ForEach {
        key_var: Option<String>,
        val_var: String,
        iterable: Expr,
        body: Box<Stmt>,
    },
    Return(Option<Expr>),
    Break,
    Continue,
}

struct Parser<'a> {
    tokens: &'a [Tok],
    pos: usize,
    depth: usize,
    nodes: usize,
}

impl<'a> Parser<'a> {
    fn new(tokens: &'a [Tok]) -> Self {
        Self {
            tokens,
            pos: 0,
            depth: 0,
            nodes: 0,
        }
    }

    fn bump_node(&mut self) -> Result<(), GmError> {
        self.nodes += 1;
        if self.nodes > MAX_GM_AST_NODES {
            Err(GmError::AstNodeLimitExceeded)
        } else {
            Ok(())
        }
    }

    fn enter(&mut self) -> Result<(), GmError> {
        self.depth += 1;
        if self.depth > MAX_GM_AST_DEPTH {
            Err(GmError::AstDepthExceeded)
        } else {
            Ok(())
        }
    }

    fn leave(&mut self) {
        self.depth = self.depth.saturating_sub(1);
    }

    fn peek(&self) -> Option<&Tok> {
        self.tokens.get(self.pos)
    }

    fn peek_next(&self) -> Option<&Tok> {
        self.tokens.get(self.pos + 1)
    }

    fn advance(&mut self) -> Option<&Tok> {
        let tok = self.tokens.get(self.pos);
        if tok.is_some() {
            self.pos += 1;
        }
        tok
    }

    fn eat(&mut self, expected: &Tok) -> bool {
        if self.peek() == Some(expected) {
            self.pos += 1;
            true
        } else {
            false
        }
    }

    fn expect(&mut self, expected: &Tok, desc: &str) -> Result<(), GmError> {
        if self.eat(expected) {
            Ok(())
        } else {
            Err(GmError::ParseError(format!("expected {desc}")))
        }
    }

    fn parse_program(&mut self) -> Result<Vec<Stmt>, GmError> {
        let mut stmts = Vec::new();
        while self.peek().is_some() {
            if self.eat(&Tok::Semi) {
                continue;
            }
            stmts.push(self.parse_stmt()?);
        }
        Ok(stmts)
    }

    fn parse_stmt(&mut self) -> Result<Stmt, GmError> {
        self.enter()?;
        self.bump_node()?;
        let res = match self.peek() {
            Some(Tok::LBrace) => self.parse_block(),
            Some(Tok::Global) => self.parse_var_decl(VarScope::Global),
            Some(Tok::Local) => self.parse_var_decl(VarScope::Local),
            Some(Tok::Member) => self.parse_var_decl(VarScope::Member),
            Some(Tok::If) => self.parse_if(),
            Some(Tok::Ident(id)) if id == "switch" => self.parse_switch(),
            Some(Tok::While) => self.parse_while(),
            Some(Tok::For) => self.parse_for(),
            Some(Tok::ForEach) => self.parse_foreach(),
            Some(Tok::Return) => {
                self.advance();
                let val = if matches!(self.peek(), Some(Tok::Semi | Tok::RBrace) | None) {
                    None
                } else {
                    Some(self.parse_expr()?)
                };
                self.eat(&Tok::Semi);
                Ok(Stmt::Return(val))
            }
            Some(Tok::Break) => {
                self.advance();
                self.eat(&Tok::Semi);
                Ok(Stmt::Break)
            }
            Some(Tok::Continue) => {
                self.advance();
                self.eat(&Tok::Semi);
                Ok(Stmt::Continue)
            }
            _ => {
                let expr = self.parse_expr()?;
                self.eat(&Tok::Semi);
                Ok(Stmt::Expr(expr))
            }
        };
        self.leave();
        res
    }

    fn parse_block(&mut self) -> Result<Stmt, GmError> {
        self.expect(&Tok::LBrace, "'{'")?;
        let mut stmts = Vec::new();
        while let Some(tok) = self.peek() {
            if *tok == Tok::RBrace {
                self.advance();
                return Ok(Stmt::Block(stmts));
            }
            if *tok == Tok::Semi {
                self.advance();
                continue;
            }
            stmts.push(self.parse_stmt()?);
        }
        Err(GmError::ParseError("unclosed '{' block".to_owned()))
    }

    fn parse_var_decl(&mut self, scope: VarScope) -> Result<Stmt, GmError> {
        self.advance(); // consume global/local/member
        // Support `global function Foo(a) { ... }` shorthand as well as `global Foo = ...`.
        if self.eat(&Tok::Function) {
            let name = self.parse_ident_name()?;
            let func = self.parse_func_tail()?;
            self.eat(&Tok::Semi);
            return Ok(Stmt::VarDecl {
                scope,
                name,
                init: Some(func),
            });
        }
        let name = self.parse_ident_name()?;
        let init = if self.eat(&Tok::Assign) {
            Some(self.parse_expr()?)
        } else {
            None
        };
        self.eat(&Tok::Semi);
        Ok(Stmt::VarDecl { scope, name, init })
    }

    fn parse_switch(&mut self) -> Result<Stmt, GmError> {
        self.advance();
        self.expect(&Tok::LParen, "'(' after switch")?;
        let value = self.parse_expr()?;
        self.expect(&Tok::RParen, "')' after selector")?;
        self.expect(&Tok::LBrace, "'{' before cases")?;
        let mut cases = Vec::new();
        let mut fallback = None;
        while !self.eat(&Tok::RBrace) {
            if self.eat(&Tok::Semi) {
                continue;
            }
            match self.parse_ident_name()?.as_str() {
                "case" => {
                    let key = self.parse_expr()?;
                    self.expect(&Tok::Colon, "':' after case")?;
                    cases.push((key, self.parse_stmt()?));
                }
                "default" if fallback.is_none() => {
                    self.expect(&Tok::Colon, "':' after default")?;
                    fallback = Some(Box::new(self.parse_stmt()?));
                }
                _ => return Err(GmError::ParseError("expected switch case".into())),
            }
        }
        Ok(Stmt::Switch {
            value,
            cases,
            fallback,
        })
    }

    fn parse_if(&mut self) -> Result<Stmt, GmError> {
        self.advance(); // if
        self.expect(&Tok::LParen, "'(' after if")?;
        let cond = self.parse_expr()?;
        self.expect(&Tok::RParen, "')' after if condition")?;
        let then_branch = Box::new(self.parse_stmt()?);
        let else_branch = if self.eat(&Tok::Else) {
            Some(Box::new(self.parse_stmt()?))
        } else {
            None
        };
        Ok(Stmt::If {
            cond,
            then_branch,
            else_branch,
        })
    }

    fn parse_while(&mut self) -> Result<Stmt, GmError> {
        self.advance(); // while
        self.expect(&Tok::LParen, "'(' after while")?;
        let cond = self.parse_expr()?;
        self.expect(&Tok::RParen, "')' after while condition")?;
        let body = Box::new(self.parse_stmt()?);
        Ok(Stmt::While { cond, body })
    }

    fn parse_for(&mut self) -> Result<Stmt, GmError> {
        self.advance(); // for
        self.expect(&Tok::LParen, "'(' after for")?;
        let init = if self.eat(&Tok::Semi) {
            None
        } else if self.peek() == Some(&Tok::Local) {
            Some(Box::new(self.parse_var_decl(VarScope::Local)?))
        } else {
            let e = self.parse_expr()?;
            self.expect(&Tok::Semi, "';' in for init")?;
            Some(Box::new(Stmt::Expr(e)))
        };
        let cond = if self.eat(&Tok::Semi) {
            None
        } else {
            let e = self.parse_expr()?;
            self.expect(&Tok::Semi, "';' in for cond")?;
            Some(e)
        };
        let step = if self.eat(&Tok::RParen) {
            None
        } else {
            let e = self.parse_expr()?;
            self.expect(&Tok::RParen, "')' after for step")?;
            Some(e)
        };
        let body = Box::new(self.parse_stmt()?);
        Ok(Stmt::For {
            init,
            cond,
            step,
            body,
        })
    }

    fn parse_foreach(&mut self) -> Result<Stmt, GmError> {
        self.advance(); // foreach
        self.expect(&Tok::LParen, "'(' after foreach")?;
        let first = self.parse_ident_name()?;
        let (key_var, val_var) = if self.eat(&Tok::AndKw) {
            let val = self.parse_ident_name()?;
            (Some(first), val)
        } else {
            (None, first)
        };
        self.expect(&Tok::In, "'in' in foreach")?;
        let iterable = self.parse_expr()?;
        self.expect(&Tok::RParen, "')' after foreach")?;
        let body = Box::new(self.parse_stmt()?);
        Ok(Stmt::ForEach {
            key_var,
            val_var,
            iterable,
            body,
        })
    }

    fn parse_expr(&mut self) -> Result<Expr, GmError> {
        self.enter()?;
        let res = self.parse_assign();
        self.leave();
        res
    }

    fn parse_assign(&mut self) -> Result<Expr, GmError> {
        let lhs = self.parse_ternary()?;
        let op = match self.peek() {
            Some(Tok::Assign) => Some(AssignOp::Set),
            Some(Tok::PlusAssign) => Some(AssignOp::Add),
            Some(Tok::MinusAssign) => Some(AssignOp::Sub),
            Some(Tok::StarAssign) => Some(AssignOp::Mul),
            Some(Tok::SlashAssign) => Some(AssignOp::Div),
            _ => None,
        };
        if let Some(op) = op {
            self.advance();
            self.bump_node()?;
            let rhs = self.parse_expr()?;
            return Ok(Expr::Assign {
                target: Box::new(lhs),
                op,
                value: Box::new(rhs),
            });
        }
        Ok(lhs)
    }

    fn parse_ternary(&mut self) -> Result<Expr, GmError> {
        let cond = self.parse_or()?;
        if self.eat(&Tok::Question) {
            self.bump_node()?;
            let then_expr = self.parse_expr()?;
            self.expect(&Tok::Colon, "':' in ternary expression")?;
            let else_expr = self.parse_expr()?;
            return Ok(Expr::Ternary {
                cond: Box::new(cond),
                then_expr: Box::new(then_expr),
                else_expr: Box::new(else_expr),
            });
        }
        Ok(cond)
    }

    fn parse_or(&mut self) -> Result<Expr, GmError> {
        let mut chain = 0;
        let mut lhs = self.parse_and()?;
        while matches!(self.peek(), Some(Tok::OrOr | Tok::OrKw)) {
            self.advance();
            chain += 1;
            if chain > MAX_GM_AST_DEPTH {
                return Err(GmError::AstDepthExceeded);
            }
            self.bump_node()?;
            let rhs = self.parse_and()?;
            lhs = Expr::Binary {
                op: BinOp::LogOr,
                lhs: Box::new(lhs),
                rhs: Box::new(rhs),
            };
        }
        Ok(lhs)
    }

    fn parse_and(&mut self) -> Result<Expr, GmError> {
        let mut chain = 0;
        let mut lhs = self.parse_bitor()?;
        while matches!(self.peek(), Some(Tok::AndAnd | Tok::AndKw)) {
            self.advance();
            chain += 1;
            if chain > MAX_GM_AST_DEPTH {
                return Err(GmError::AstDepthExceeded);
            }
            self.bump_node()?;
            let rhs = self.parse_bitor()?;
            lhs = Expr::Binary {
                op: BinOp::LogAnd,
                lhs: Box::new(lhs),
                rhs: Box::new(rhs),
            };
        }
        Ok(lhs)
    }

    fn parse_bitor(&mut self) -> Result<Expr, GmError> {
        let mut chain = 0;
        let mut lhs = self.parse_bitxor()?;
        while self.eat(&Tok::BitOr) {
            chain += 1;
            if chain > MAX_GM_AST_DEPTH {
                return Err(GmError::AstDepthExceeded);
            }
            self.bump_node()?;
            let rhs = self.parse_bitxor()?;
            lhs = Expr::Binary {
                op: BinOp::BitOr,
                lhs: Box::new(lhs),
                rhs: Box::new(rhs),
            };
        }
        Ok(lhs)
    }

    fn parse_bitxor(&mut self) -> Result<Expr, GmError> {
        let mut chain = 0;
        let mut lhs = self.parse_bitand()?;
        while self.eat(&Tok::BitXor) {
            chain += 1;
            if chain > MAX_GM_AST_DEPTH {
                return Err(GmError::AstDepthExceeded);
            }
            self.bump_node()?;
            let rhs = self.parse_bitand()?;
            lhs = Expr::Binary {
                op: BinOp::BitXor,
                lhs: Box::new(lhs),
                rhs: Box::new(rhs),
            };
        }
        Ok(lhs)
    }

    fn parse_bitand(&mut self) -> Result<Expr, GmError> {
        let mut chain = 0;
        let mut lhs = self.parse_equality()?;
        while self.eat(&Tok::BitAnd) {
            chain += 1;
            if chain > MAX_GM_AST_DEPTH {
                return Err(GmError::AstDepthExceeded);
            }
            self.bump_node()?;
            let rhs = self.parse_equality()?;
            lhs = Expr::Binary {
                op: BinOp::BitAnd,
                lhs: Box::new(lhs),
                rhs: Box::new(rhs),
            };
        }
        Ok(lhs)
    }

    fn parse_equality(&mut self) -> Result<Expr, GmError> {
        let mut chain = 0;
        let mut lhs = self.parse_comparison()?;
        while let Some(op) = match self.peek() {
            Some(Tok::Eq) => Some(BinOp::Eq),
            Some(Tok::Ne) => Some(BinOp::Ne),
            _ => None,
        } {
            self.advance();
            chain += 1;
            if chain > MAX_GM_AST_DEPTH {
                return Err(GmError::AstDepthExceeded);
            }
            self.bump_node()?;
            let rhs = self.parse_comparison()?;
            lhs = Expr::Binary {
                op,
                lhs: Box::new(lhs),
                rhs: Box::new(rhs),
            };
        }
        Ok(lhs)
    }

    fn parse_comparison(&mut self) -> Result<Expr, GmError> {
        let mut chain = 0;
        let mut lhs = self.parse_shift()?;
        while let Some(op) = match self.peek() {
            Some(Tok::Lt) => Some(BinOp::Lt),
            Some(Tok::Le) => Some(BinOp::Le),
            Some(Tok::Gt) => Some(BinOp::Gt),
            Some(Tok::Ge) => Some(BinOp::Ge),
            _ => None,
        } {
            self.advance();
            chain += 1;
            if chain > MAX_GM_AST_DEPTH {
                return Err(GmError::AstDepthExceeded);
            }
            self.bump_node()?;
            let rhs = self.parse_shift()?;
            lhs = Expr::Binary {
                op,
                lhs: Box::new(lhs),
                rhs: Box::new(rhs),
            };
        }
        Ok(lhs)
    }

    fn parse_shift(&mut self) -> Result<Expr, GmError> {
        let mut chain = 0;
        let mut lhs = self.parse_term()?;
        while let Some(op) = match self.peek() {
            Some(Tok::Shl) => Some(BinOp::Shl),
            Some(Tok::Shr) => Some(BinOp::Shr),
            _ => None,
        } {
            self.advance();
            chain += 1;
            if chain > MAX_GM_AST_DEPTH {
                return Err(GmError::AstDepthExceeded);
            }
            self.bump_node()?;
            let rhs = self.parse_term()?;
            lhs = Expr::Binary {
                op,
                lhs: Box::new(lhs),
                rhs: Box::new(rhs),
            };
        }
        Ok(lhs)
    }

    fn parse_term(&mut self) -> Result<Expr, GmError> {
        let mut chain = 0;
        let mut lhs = self.parse_factor()?;
        while let Some(op) = match self.peek() {
            Some(Tok::Plus) => Some(BinOp::Add),
            Some(Tok::Minus) => Some(BinOp::Sub),
            _ => None,
        } {
            self.advance();
            chain += 1;
            if chain > MAX_GM_AST_DEPTH {
                return Err(GmError::AstDepthExceeded);
            }
            self.bump_node()?;
            let rhs = self.parse_factor()?;
            lhs = Expr::Binary {
                op,
                lhs: Box::new(lhs),
                rhs: Box::new(rhs),
            };
        }
        Ok(lhs)
    }

    fn parse_factor(&mut self) -> Result<Expr, GmError> {
        let mut chain = 0;
        let mut lhs = self.parse_unary()?;
        while let Some(op) = match self.peek() {
            Some(Tok::Star) => Some(BinOp::Mul),
            Some(Tok::Slash) => Some(BinOp::Div),
            Some(Tok::Percent) => Some(BinOp::Mod),
            _ => None,
        } {
            self.advance();
            chain += 1;
            if chain > MAX_GM_AST_DEPTH {
                return Err(GmError::AstDepthExceeded);
            }
            self.bump_node()?;
            let rhs = self.parse_unary()?;
            lhs = Expr::Binary {
                op,
                lhs: Box::new(lhs),
                rhs: Box::new(rhs),
            };
        }
        Ok(lhs)
    }

    fn parse_unary(&mut self) -> Result<Expr, GmError> {
        self.enter()?;
        let result = self.parse_unary_inner();
        self.leave();
        result
    }

    fn parse_unary_inner(&mut self) -> Result<Expr, GmError> {
        match self.peek() {
            Some(Tok::Minus) => {
                self.advance();
                self.bump_node()?;
                let expr = self.parse_unary()?;
                Ok(Expr::Unary {
                    op: UnaryOp::Neg,
                    expr: Box::new(expr),
                })
            }
            Some(Tok::Bang) => {
                self.advance();
                self.bump_node()?;
                let expr = self.parse_unary()?;
                Ok(Expr::Unary {
                    op: UnaryOp::Not,
                    expr: Box::new(expr),
                })
            }
            Some(Tok::PlusPlus) => {
                self.advance();
                self.bump_node()?;
                let target = self.parse_unary()?;
                Ok(Expr::IncDec {
                    target: Box::new(target),
                    inc: true,
                    prefix: true,
                })
            }
            Some(Tok::MinusMinus) => {
                self.advance();
                self.bump_node()?;
                let target = self.parse_unary()?;
                Ok(Expr::IncDec {
                    target: Box::new(target),
                    inc: false,
                    prefix: true,
                })
            }
            _ => self.parse_postfix(),
        }
    }

    fn parse_postfix(&mut self) -> Result<Expr, GmError> {
        let mut expr = self.parse_primary()?;
        let mut chain = 0;
        loop {
            chain += 1;
            if chain > MAX_GM_AST_DEPTH {
                return Err(GmError::AstDepthExceeded);
            }
            match self.peek() {
                Some(Tok::Dot) => {
                    self.advance();
                    self.bump_node()?;
                    let field = self.parse_field_name()?;
                    expr = Expr::Member {
                        object: Box::new(expr),
                        field,
                    };
                }
                Some(Tok::LBracket) => {
                    self.advance();
                    self.bump_node()?;
                    let index = self.parse_expr()?;
                    self.expect(&Tok::RBracket, "']'")?;
                    expr = Expr::Index {
                        object: Box::new(expr),
                        index: Box::new(index),
                    };
                }
                Some(Tok::LParen) => {
                    self.advance();
                    self.bump_node()?;
                    let mut args = Vec::new();
                    if self.peek() != Some(&Tok::RParen) {
                        loop {
                            args.push(self.parse_expr()?);
                            if !self.eat(&Tok::Comma) {
                                break;
                            }
                            if self.peek() == Some(&Tok::RParen) {
                                break;
                            }
                        }
                    }
                    self.expect(&Tok::RParen, "')'")?;
                    expr = Expr::Call {
                        callee: Box::new(expr),
                        args,
                    };
                }
                Some(Tok::PlusPlus) => {
                    self.advance();
                    self.bump_node()?;
                    expr = Expr::IncDec {
                        target: Box::new(expr),
                        inc: true,
                        prefix: false,
                    };
                }
                Some(Tok::MinusMinus) => {
                    self.advance();
                    self.bump_node()?;
                    expr = Expr::IncDec {
                        target: Box::new(expr),
                        inc: false,
                        prefix: false,
                    };
                }
                _ => break,
            }
        }
        Ok(expr)
    }

    fn parse_primary(&mut self) -> Result<Expr, GmError> {
        self.bump_node()?;
        match self.peek().cloned() {
            Some(Tok::Null) => {
                self.advance();
                Ok(Expr::Null)
            }
            Some(Tok::True) => {
                self.advance();
                Ok(Expr::Bool(true))
            }
            Some(Tok::False) => {
                self.advance();
                Ok(Expr::Bool(false))
            }
            Some(Tok::Int(n)) => {
                self.advance();
                Ok(Expr::Int(n))
            }
            Some(Tok::Float(f)) => {
                self.advance();
                Ok(Expr::Float(f))
            }
            Some(Tok::Str(s)) => {
                self.advance();
                Ok(Expr::Str(s))
            }
            Some(Tok::Ident(name)) => {
                self.advance();
                Ok(Expr::Ident(name))
            }
            Some(Tok::This) => {
                self.advance();
                Ok(Expr::This)
            }
            Some(Tok::LParen) => {
                self.advance();
                let inner = self.parse_expr()?;
                self.expect(&Tok::RParen, "')'")?;
                Ok(inner)
            }
            Some(Tok::LBrace) => self.parse_table_literal(),
            Some(Tok::Function) => {
                self.advance();
                self.parse_func_tail()
            }
            other => Err(GmError::ParseError(format!(
                "unexpected token {other:?} in expression"
            ))),
        }
    }

    fn parse_func_tail(&mut self) -> Result<Expr, GmError> {
        self.expect(&Tok::LParen, "'(' in function")?;
        let mut params = Vec::new();
        if self.peek() != Some(&Tok::RParen) {
            loop {
                params.push(self.parse_ident_name()?);
                if !self.eat(&Tok::Comma) {
                    break;
                }
                if self.peek() == Some(&Tok::RParen) {
                    break;
                }
            }
        }
        self.expect(&Tok::RParen, "')' after function parameters")?;
        let Stmt::Block(body) = self.parse_block()? else {
            return Err(GmError::ParseError("expected function body".to_owned()));
        };
        Ok(Expr::Func { params, body })
    }

    fn parse_table_literal(&mut self) -> Result<Expr, GmError> {
        self.expect(&Tok::LBrace, "'{'")?;
        let mut entries = Vec::new();
        while self.peek().is_some() && self.peek() != Some(&Tok::RBrace) {
            if self.eat(&Tok::Comma) || self.eat(&Tok::Semi) {
                continue;
            }
            // `[expr] = value`
            if self.eat(&Tok::LBracket) {
                let key = self.parse_expr()?;
                self.expect(&Tok::RBracket, "']' in table key")?;
                self.expect(&Tok::Assign, "'=' after table key")?;
                let val = self.parse_expr()?;
                entries.push(TableEntry::Computed(key, val));
            } else if let Some(Tok::Ident(k)) = self.peek().cloned()
                && self.peek_next() == Some(&Tok::Assign)
            {
                self.advance();
                self.advance();
                let val = self.parse_expr()?;
                entries.push(TableEntry::Named(k, val));
            } else if let Some(Tok::Str(k)) = self.peek().cloned()
                && self.peek_next() == Some(&Tok::Assign)
            {
                self.advance();
                self.advance();
                let val = self.parse_expr()?;
                entries.push(TableEntry::Named(k, val));
            } else {
                let val = self.parse_expr()?;
                entries.push(TableEntry::Indexed(val));
            }
            if !self.eat(&Tok::Comma) && !self.eat(&Tok::Semi) {
                break;
            }
        }
        self.expect(&Tok::RBrace, "'}' closing table literal")?;
        Ok(Expr::Table(entries))
    }

    fn parse_ident_name(&mut self) -> Result<String, GmError> {
        match self.advance().cloned() {
            Some(Tok::Ident(s)) => Ok(s),
            other => Err(GmError::ParseError(format!(
                "expected identifier, got {other:?}"
            ))),
        }
    }

    fn parse_field_name(&mut self) -> Result<String, GmError> {
        match self.advance().cloned() {
            Some(Tok::Ident(s)) => Ok(s),
            Some(Tok::In) => Ok("in".to_owned()),
            Some(Tok::Global) => Ok("global".to_owned()),
            Some(Tok::Local) => Ok("local".to_owned()),
            Some(Tok::Member) => Ok("member".to_owned()),
            other => Err(GmError::ParseError(format!(
                "expected field name, got {other:?}"
            ))),
        }
    }
}

// ---------------------------------------------------------------------------
// Bytecode & Compiler
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
enum ConstVal {
    Int(i64),
    Float(f64),
    Str(String),
}

#[derive(Debug, Clone)]
enum Instr {
    LoadConst(u16),
    LoadNull,
    LoadBool(bool),
    LoadThis,
    LoadLocal(u16),
    StoreLocal(u16),
    LoadGlobal(u16),
    StoreGlobal(u16),
    NewTable,
    InitTableField(u16),
    InitTableIndex,
    InitTablePush,
    GetField(u16),
    SetField(u16),
    GetIndex,
    SetIndex,
    Unary(UnaryOp),
    Binary(BinOp),
    Jump(usize),
    JumpIfFalse(usize),
    JumpIfFalsePeek(usize),
    JumpIfTruePeek(usize),
    MakeFunc(usize),
    Call(u16),
    CallMethod(u16, u16),
    MakeIter,
    IterNext {
        iter_local: u16,
        key_local: Option<u16>,
        val_local: u16,
        jump_end: usize,
    },
    Return,
    Pop,
    Dup,
}

#[derive(Debug, Clone)]
struct CompiledFunc {
    param_count: usize,
    local_count: usize,
    code: Vec<Instr>,
    consts: Vec<ConstVal>,
}

struct LoopCtx {
    break_jumps: Vec<usize>,
    continue_jumps: Vec<usize>,
    continue_target: Option<usize>,
}

struct Compiler {
    funcs: Vec<CompiledFunc>,
}

impl Compiler {
    fn compile_program(stmts: &[Stmt]) -> Result<Vec<CompiledFunc>, GmError> {
        let mut compiler = Self { funcs: Vec::new() };
        compiler.compile_function(&[], stmts)?;
        Ok(compiler.funcs)
    }

    fn compile_function(&mut self, params: &[String], body: &[Stmt]) -> Result<usize, GmError> {
        let func_id = self.funcs.len();
        self.funcs.push(CompiledFunc {
            param_count: params.len(),
            local_count: params.len(),
            code: Vec::new(),
            consts: Vec::new(),
        });

        let mut fc = FuncCompiler {
            parent: self,
            locals: params.to_vec(),
            code: Vec::new(),
            consts: Vec::new(),
            loops: Vec::new(),
        };
        for stmt in body {
            fc.compile_stmt(stmt)?;
        }
        fc.code.push(Instr::LoadNull);
        fc.code.push(Instr::Return);

        let local_count = fc.locals.len();
        let code = fc.code;
        let consts = fc.consts;
        self.funcs[func_id] = CompiledFunc {
            param_count: params.len(),
            local_count,
            code,
            consts,
        };
        Ok(func_id)
    }
}

struct FuncCompiler<'a> {
    parent: &'a mut Compiler,
    locals: Vec<String>,
    code: Vec<Instr>,
    consts: Vec<ConstVal>,
    loops: Vec<LoopCtx>,
}

impl FuncCompiler<'_> {
    fn add_const(&mut self, val: ConstVal) -> Result<u16, GmError> {
        let idx = self.consts.len();
        if idx >= usize::from(u16::MAX) {
            return Err(GmError::AstNodeLimitExceeded);
        }
        self.consts.push(val);
        Ok(idx as u16)
    }

    fn add_str_const(&mut self, s: &str) -> Result<u16, GmError> {
        for (idx, c) in self.consts.iter().enumerate() {
            if let ConstVal::Str(existing) = c
                && existing == s
            {
                return Ok(idx as u16);
            }
        }
        self.add_const(ConstVal::Str(s.to_owned()))
    }

    fn find_local(&self, name: &str) -> Option<u16> {
        self.locals
            .iter()
            .rposition(|n| n == name)
            .map(|idx| idx as u16)
    }

    fn alloc_local(&mut self, name: &str) -> Result<u16, GmError> {
        if let Some(existing) = self.find_local(name) {
            return Ok(existing);
        }
        let idx = self.locals.len();
        if idx >= usize::from(u16::MAX) {
            return Err(GmError::AstNodeLimitExceeded);
        }
        self.locals.push(name.to_owned());
        Ok(idx as u16)
    }

    fn alloc_hidden_local(&mut self) -> Result<u16, GmError> {
        let idx = self.locals.len();
        if idx >= usize::from(u16::MAX) {
            return Err(GmError::AstNodeLimitExceeded);
        }
        self.locals.push(format!("$tmp_{idx}"));
        Ok(idx as u16)
    }

    fn emit(&mut self, instr: Instr) -> usize {
        let pos = self.code.len();
        self.code.push(instr);
        pos
    }

    fn patch_jump(&mut self, pos: usize, target: usize) {
        match &mut self.code[pos] {
            Instr::Jump(t)
            | Instr::JumpIfFalse(t)
            | Instr::JumpIfFalsePeek(t)
            | Instr::JumpIfTruePeek(t)
            | Instr::IterNext { jump_end: t, .. } => *t = target,
            _ => {}
        }
    }

    fn compile_stmt(&mut self, stmt: &Stmt) -> Result<(), GmError> {
        match stmt {
            Stmt::Switch {
                value,
                cases,
                fallback,
            } => {
                // GameMonkey case blocks don't fall through. Evaluate a selector
                // with side effects just once and jump past all remaining arms.
                let slot = self.alloc_hidden_local()?;
                self.compile_expr(value)?;
                self.emit(Instr::StoreLocal(slot));
                self.emit(Instr::Pop);
                let mut exits = Vec::new();
                for (key, body) in cases {
                    self.emit(Instr::LoadLocal(slot));
                    self.compile_expr(key)?;
                    self.emit(Instr::Binary(BinOp::Eq));
                    let skip = self.emit(Instr::JumpIfFalse(0));
                    self.compile_stmt(body)?;
                    exits.push(self.emit(Instr::Jump(0)));
                    self.patch_jump(skip, self.code.len());
                }
                if let Some(body) = fallback {
                    self.compile_stmt(body)?;
                }
                for exit in exits {
                    self.patch_jump(exit, self.code.len());
                }
            }
            Stmt::Block(stmts) => {
                for s in stmts {
                    self.compile_stmt(s)?;
                }
            }
            Stmt::VarDecl { scope, name, init } => {
                if let Some(expr) = init {
                    self.compile_expr(expr)?;
                } else {
                    self.emit(Instr::LoadNull);
                }
                match scope {
                    VarScope::Local => {
                        let slot = self.alloc_local(name)?;
                        self.emit(Instr::StoreLocal(slot));
                        self.emit(Instr::Pop);
                    }
                    VarScope::Global => {
                        let c = self.add_str_const(name)?;
                        self.emit(Instr::StoreGlobal(c));
                        self.emit(Instr::Pop);
                    }
                    VarScope::Member => {
                        // `member x = val;` stores onto `this.x`.
                        let tmp = self.alloc_hidden_local()?;
                        self.emit(Instr::StoreLocal(tmp));
                        self.emit(Instr::Pop);
                        self.emit(Instr::LoadThis);
                        self.emit(Instr::LoadLocal(tmp));
                        let c = self.add_str_const(name)?;
                        self.emit(Instr::SetField(c));
                        self.emit(Instr::Pop);
                    }
                }
            }
            Stmt::Expr(expr) => {
                self.compile_expr(expr)?;
                self.emit(Instr::Pop);
            }
            Stmt::If {
                cond,
                then_branch,
                else_branch,
            } => {
                self.compile_expr(cond)?;
                let jf = self.emit(Instr::JumpIfFalse(0));
                self.compile_stmt(then_branch)?;
                if let Some(else_stmt) = else_branch {
                    let j_end = self.emit(Instr::Jump(0));
                    let else_start = self.code.len();
                    self.patch_jump(jf, else_start);
                    self.compile_stmt(else_stmt)?;
                    let end = self.code.len();
                    self.patch_jump(j_end, end);
                } else {
                    let end = self.code.len();
                    self.patch_jump(jf, end);
                }
            }
            Stmt::While { cond, body } => {
                let loop_start = self.code.len();
                self.compile_expr(cond)?;
                let jf = self.emit(Instr::JumpIfFalse(0));
                self.loops.push(LoopCtx {
                    break_jumps: Vec::new(),
                    continue_jumps: Vec::new(),
                    continue_target: Some(loop_start),
                });
                self.compile_stmt(body)?;
                self.emit(Instr::Jump(loop_start));
                let loop_end = self.code.len();
                self.patch_jump(jf, loop_end);
                if let Some(ctx) = self.loops.pop() {
                    for bj in ctx.break_jumps {
                        self.patch_jump(bj, loop_end);
                    }
                    for cj in ctx.continue_jumps {
                        self.patch_jump(cj, loop_start);
                    }
                }
            }
            Stmt::For {
                init,
                cond,
                step,
                body,
            } => {
                if let Some(init_stmt) = init {
                    self.compile_stmt(init_stmt)?;
                }
                let cond_start = self.code.len();
                let jf = if let Some(c) = cond {
                    self.compile_expr(c)?;
                    Some(self.emit(Instr::JumpIfFalse(0)))
                } else {
                    None
                };
                self.loops.push(LoopCtx {
                    break_jumps: Vec::new(),
                    continue_jumps: Vec::new(),
                    continue_target: None,
                });
                self.compile_stmt(body)?;
                let step_start = self.code.len();
                if let Some(s) = step {
                    self.compile_expr(s)?;
                    self.emit(Instr::Pop);
                }
                self.emit(Instr::Jump(cond_start));
                let loop_end = self.code.len();
                if let Some(jf_pos) = jf {
                    self.patch_jump(jf_pos, loop_end);
                }
                if let Some(ctx) = self.loops.pop() {
                    for bj in ctx.break_jumps {
                        self.patch_jump(bj, loop_end);
                    }
                    for cj in ctx.continue_jumps {
                        self.patch_jump(cj, step_start);
                    }
                }
            }
            Stmt::ForEach {
                key_var,
                val_var,
                iterable,
                body,
            } => {
                self.compile_expr(iterable)?;
                self.emit(Instr::MakeIter);
                let iter_local = self.alloc_hidden_local()?;
                self.emit(Instr::StoreLocal(iter_local));
                self.emit(Instr::Pop);

                let key_local = match key_var {
                    Some(k) => Some(self.alloc_local(k)?),
                    None => None,
                };
                let val_local = self.alloc_local(val_var)?;

                let loop_start = self.code.len();
                let iter_pos = self.emit(Instr::IterNext {
                    iter_local,
                    key_local,
                    val_local,
                    jump_end: 0,
                });
                self.loops.push(LoopCtx {
                    break_jumps: Vec::new(),
                    continue_jumps: Vec::new(),
                    continue_target: Some(loop_start),
                });
                self.compile_stmt(body)?;
                self.emit(Instr::Jump(loop_start));
                let loop_end = self.code.len();
                self.patch_jump(iter_pos, loop_end);
                if let Some(ctx) = self.loops.pop() {
                    for bj in ctx.break_jumps {
                        self.patch_jump(bj, loop_end);
                    }
                    for cj in ctx.continue_jumps {
                        self.patch_jump(cj, loop_start);
                    }
                }
            }
            Stmt::Return(val) => {
                if let Some(expr) = val {
                    self.compile_expr(expr)?;
                } else {
                    self.emit(Instr::LoadNull);
                }
                self.emit(Instr::Return);
            }
            Stmt::Break => {
                if self.loops.is_empty() {
                    return Err(GmError::ParseError("'break' outside loop".to_owned()));
                }
                let j = self.emit(Instr::Jump(0));
                if let Some(ctx) = self.loops.last_mut() {
                    ctx.break_jumps.push(j);
                }
            }
            Stmt::Continue => {
                if self.loops.is_empty() {
                    return Err(GmError::ParseError("'continue' outside loop".to_owned()));
                }
                let target = self.loops.last().and_then(|c| c.continue_target);
                let j = self.emit(Instr::Jump(target.unwrap_or(0)));
                if target.is_none()
                    && let Some(ctx) = self.loops.last_mut()
                {
                    ctx.continue_jumps.push(j);
                }
            }
        }
        Ok(())
    }

    fn compile_expr(&mut self, expr: &Expr) -> Result<(), GmError> {
        match expr {
            Expr::Null => {
                self.emit(Instr::LoadNull);
            }
            Expr::Bool(b) => {
                self.emit(Instr::LoadBool(*b));
            }
            Expr::Int(n) => {
                let c = self.add_const(ConstVal::Int(*n))?;
                self.emit(Instr::LoadConst(c));
            }
            Expr::Float(f) => {
                let c = self.add_const(ConstVal::Float(*f))?;
                self.emit(Instr::LoadConst(c));
            }
            Expr::Str(s) => {
                let c = self.add_str_const(s)?;
                self.emit(Instr::LoadConst(c));
            }
            Expr::This => {
                self.emit(Instr::LoadThis);
            }
            Expr::Ident(name) => {
                if let Some(slot) = self.find_local(name) {
                    self.emit(Instr::LoadLocal(slot));
                } else {
                    let c = self.add_str_const(name)?;
                    self.emit(Instr::LoadGlobal(c));
                }
            }
            Expr::Table(entries) => {
                self.emit(Instr::NewTable);
                for entry in entries {
                    match entry {
                        TableEntry::Indexed(val) => {
                            self.compile_expr(val)?;
                            self.emit(Instr::InitTablePush);
                        }
                        TableEntry::Named(key, val) => {
                            let c = self.add_str_const(key)?;
                            self.compile_expr(val)?;
                            self.emit(Instr::InitTableField(c));
                        }
                        TableEntry::Computed(key, val) => {
                            self.compile_expr(key)?;
                            self.compile_expr(val)?;
                            self.emit(Instr::InitTableIndex);
                        }
                    }
                }
            }
            Expr::Func { params, body } => {
                let id = self.parent.compile_function(params, body)?;
                self.emit(Instr::MakeFunc(id));
            }
            Expr::Member { object, field } => {
                self.compile_expr(object)?;
                let c = self.add_str_const(field)?;
                self.emit(Instr::GetField(c));
            }
            Expr::Index { object, index } => {
                self.compile_expr(object)?;
                self.compile_expr(index)?;
                self.emit(Instr::GetIndex);
            }
            Expr::Call { callee, args } => {
                if args.len() > usize::from(u16::MAX) {
                    return Err(GmError::AstNodeLimitExceeded);
                }
                if let Expr::Member { object, field } = callee.as_ref() {
                    self.compile_expr(object)?;
                    for a in args {
                        self.compile_expr(a)?;
                    }
                    let c = self.add_str_const(field)?;
                    self.emit(Instr::CallMethod(c, args.len() as u16));
                } else {
                    self.compile_expr(callee)?;
                    for a in args {
                        self.compile_expr(a)?;
                    }
                    self.emit(Instr::Call(args.len() as u16));
                }
            }
            Expr::Unary { op, expr } => {
                self.compile_expr(expr)?;
                self.emit(Instr::Unary(*op));
            }
            Expr::Binary { op, lhs, rhs } => match op {
                BinOp::LogAnd => {
                    self.compile_expr(lhs)?;
                    let jf = self.emit(Instr::JumpIfFalsePeek(0));
                    self.emit(Instr::Pop);
                    self.compile_expr(rhs)?;
                    let end = self.code.len();
                    self.patch_jump(jf, end);
                }
                BinOp::LogOr => {
                    self.compile_expr(lhs)?;
                    let jt = self.emit(Instr::JumpIfTruePeek(0));
                    self.emit(Instr::Pop);
                    self.compile_expr(rhs)?;
                    let end = self.code.len();
                    self.patch_jump(jt, end);
                }
                _ => {
                    self.compile_expr(lhs)?;
                    self.compile_expr(rhs)?;
                    self.emit(Instr::Binary(*op));
                }
            },
            Expr::Assign { target, op, value } => {
                self.compile_assign(target, *op, value)?;
            }
            Expr::IncDec {
                target,
                inc,
                prefix,
            } => {
                let bin = if *inc { BinOp::Add } else { BinOp::Sub };
                if *prefix {
                    self.compile_assign(target, AssignOp::from_bin(bin), &Expr::Int(1))?;
                } else {
                    // Postfix: keep old value on stack after updating target.
                    self.compile_expr(target)?;
                    self.compile_assign(target, AssignOp::from_bin(bin), &Expr::Int(1))?;
                    self.emit(Instr::Pop);
                }
            }
            Expr::Ternary {
                cond,
                then_expr,
                else_expr,
            } => {
                self.compile_expr(cond)?;
                let jf = self.emit(Instr::JumpIfFalse(0));
                self.compile_expr(then_expr)?;
                let j_end = self.emit(Instr::Jump(0));
                let else_start = self.code.len();
                self.patch_jump(jf, else_start);
                self.compile_expr(else_expr)?;
                let end = self.code.len();
                self.patch_jump(j_end, end);
            }
        }
        Ok(())
    }

    fn compile_assign(&mut self, target: &Expr, op: AssignOp, value: &Expr) -> Result<(), GmError> {
        let compound_bin = match op {
            AssignOp::Set => None,
            AssignOp::Add => Some(BinOp::Add),
            AssignOp::Sub => Some(BinOp::Sub),
            AssignOp::Mul => Some(BinOp::Mul),
            AssignOp::Div => Some(BinOp::Div),
        };
        match target {
            Expr::Ident(name) => {
                if let Some(bin) = compound_bin {
                    self.compile_expr(target)?;
                    self.compile_expr(value)?;
                    self.emit(Instr::Binary(bin));
                } else {
                    self.compile_expr(value)?;
                }
                if let Some(slot) = self.find_local(name) {
                    self.emit(Instr::StoreLocal(slot));
                } else {
                    let c = self.add_str_const(name)?;
                    self.emit(Instr::StoreGlobal(c));
                }
                Ok(())
            }
            Expr::Member { object, field } => {
                let c = self.add_str_const(field)?;
                self.compile_expr(object)?;
                if let Some(bin) = compound_bin {
                    self.emit(Instr::Dup);
                    self.emit(Instr::GetField(c));
                    self.compile_expr(value)?;
                    self.emit(Instr::Binary(bin));
                } else {
                    self.compile_expr(value)?;
                }
                self.emit(Instr::SetField(c));
                Ok(())
            }
            Expr::Index { object, index } => {
                self.compile_expr(object)?;
                self.compile_expr(index)?;
                if let Some(bin) = compound_bin {
                    let obj_tmp = self.alloc_hidden_local()?;
                    let idx_tmp = self.alloc_hidden_local()?;
                    self.emit(Instr::StoreLocal(idx_tmp));
                    self.emit(Instr::Pop);
                    self.emit(Instr::StoreLocal(obj_tmp));
                    self.emit(Instr::LoadLocal(idx_tmp));
                    self.emit(Instr::LoadLocal(obj_tmp));
                    self.emit(Instr::LoadLocal(idx_tmp));
                    self.emit(Instr::GetIndex);
                    self.compile_expr(value)?;
                    self.emit(Instr::Binary(bin));
                } else {
                    self.compile_expr(value)?;
                }
                self.emit(Instr::SetIndex);
                Ok(())
            }
            _ => Err(GmError::ParseError("invalid assignment target".to_owned())),
        }
    }
}

impl AssignOp {
    const fn from_bin(bin: BinOp) -> Self {
        match bin {
            BinOp::Sub => Self::Sub,
            _ => Self::Add,
        }
    }
}

// ---------------------------------------------------------------------------
// VM Values, Bounded Heap & Cooperative Threads
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NativeFn {
    // Global Omni-Bot APIs
    OnTrigger,
    OnTriggerRegion,
    SetAvailableMapGoals,
    SetGoalPriority,
    SetMapGoalProperties,
    SetGoalRole,
    ClearGoalRole,
    SetGoalGroup,
    DynamicPathsUpdated,
    Aabb,
    Vec3Ctor,
    Sleep,
    Yield,
    Thread,
    Print,
    TableCount,
    GetEntName,
    GetEntTeam,
    GetEntClass,
    GetEntPosition,
    EntityIsValid,
    // Util.*
    UtilMapDebugPrint,
    UtilChangeSpawn,
    UtilChangeSpawnForRole,
    UtilAddUsePoint,
    UtilSetMaxUsers,
    UtilSetMaxUsersInProgress,
    UtilSetMaxUsersInUse,
    UtilLimitToClass,
    UtilLimitToWeapon,
    UtilLimitToTeam,
    UtilEnableGroup,
    UtilDisableGroup,
    UtilSetGroup,
    UtilEnableGoal,
    UtilDisableGoal,
    UtilRoutes,
    UtilSetGoalPosition,
    UtilSetGoalOffset,
    UtilClearRoleForGoals,
    UtilSetRoleForGoals,
    UtilNoOp,
    // WeaponTable.*
    WeaponSetAvailability,
    WeaponSetTeamAvailability,
    // Wp.*
    WpSetWaypointFlag,
    // RegionTrigger.*
    RegionTriggerCreate,
}

#[derive(Debug, Clone, PartialEq)]
enum GmValue {
    Null,
    Bool(bool),
    Int(i64),
    Float(f64),
    Str(String),
    Vec3(Vec3),
    Aabb {
        mins: Vec3,
        maxs: Vec3,
    },
    Table(usize),
    Func(usize),
    Native(NativeFn),
    Iter {
        entries: Vec<(GmValue, GmValue)>,
        cursor: usize,
    },
}

impl GmValue {
    fn is_truthy(&self) -> bool {
        match self {
            Self::Null => false,
            Self::Bool(b) => *b,
            Self::Int(n) => *n != 0,
            Self::Float(f) => *f != 0.0 && !f.is_nan(),
            _ => true,
        }
    }

    fn as_f64(&self) -> Option<f64> {
        match self {
            Self::Int(n) => Some(*n as f64),
            Self::Float(f) if f.is_finite() => Some(*f),
            _ => None,
        }
    }

    fn as_i64(&self) -> Option<i64> {
        match self {
            Self::Int(n) => Some(*n),
            Self::Float(f) if f.is_finite() => Some(*f as i64),
            Self::Bool(b) => Some(i64::from(*b)),
            _ => None,
        }
    }

    fn as_str(&self) -> Option<&str> {
        match self {
            Self::Str(s) => Some(s.as_str()),
            _ => None,
        }
    }

    fn to_key_string(&self) -> String {
        match self {
            Self::Str(s) => s.clone(),
            Self::Int(n) => n.to_string(),
            Self::Float(f) => format!("{f}"),
            Self::Bool(b) => b.to_string(),
            Self::Null => "null".to_owned(),
            _ => String::new(),
        }
    }

    fn to_display_string(&self) -> String {
        match self {
            Self::Null => "null".to_owned(),
            Self::Bool(b) => b.to_string(),
            Self::Int(n) => n.to_string(),
            Self::Float(f) => format!("{f}"),
            Self::Str(s) => s.clone(),
            Self::Vec3(v) => format!("({:.1}, {:.1}, {:.1})", v.x, v.y, v.z),
            Self::Aabb { mins, maxs } => format!("AABB({mins:?}, {maxs:?})"),
            Self::Table(id) => format!("table#{id}"),
            Self::Func(id) => format!("func#{id}"),
            Self::Native(_) => "native_fn".to_owned(),
            Self::Iter { .. } => "iter".to_owned(),
        }
    }
}

#[derive(Debug, Clone, Default)]
struct GmTable {
    entries: BTreeMap<String, GmValue>,
    next_index: i64,
}

#[derive(Debug, Clone, Default)]
struct GmHeap {
    tables: Vec<GmTable>,
    alloc_units: usize,
}

impl GmHeap {
    fn charge(&mut self, units: usize) -> Result<(), GmError> {
        self.alloc_units = self.alloc_units.saturating_add(units);
        if self.alloc_units > MAX_HEAP_VALUES {
            Err(GmError::MemoryLimitExceeded)
        } else {
            Ok(())
        }
    }

    fn new_table(&mut self) -> Result<usize, GmError> {
        self.charge(1)?;
        let id = self.tables.len();
        self.tables.push(GmTable::default());
        Ok(id)
    }

    fn set(&mut self, table_id: usize, key: String, val: GmValue) -> Result<(), GmError> {
        let is_new = self
            .tables
            .get(table_id)
            .is_some_and(|t| !t.entries.contains_key(&key));
        if is_new {
            self.charge(1)?;
        }
        if let Some(tbl) = self.tables.get_mut(table_id) {
            if let Ok(idx) = key.parse::<i64>()
                && idx >= tbl.next_index
            {
                tbl.next_index = idx.saturating_add(1);
            }
            tbl.entries.insert(key, val);
        }
        Ok(())
    }

    fn push_indexed(&mut self, table_id: usize, val: GmValue) -> Result<(), GmError> {
        let key = self
            .tables
            .get(table_id)
            .map_or(0, |t| t.next_index)
            .to_string();
        self.set(table_id, key, val)
    }

    fn get(&self, table_id: usize, key: &str) -> GmValue {
        self.tables
            .get(table_id)
            .and_then(|t| t.entries.get(key))
            .cloned()
            .unwrap_or(GmValue::Null)
    }
}

#[derive(Debug, Clone)]
struct CallFrame {
    func_id: usize,
    ip: usize,
    locals: Vec<GmValue>,
    this_val: GmValue,
}

#[derive(Debug, Clone)]
struct GmThread {
    frames: Vec<CallFrame>,
    stack: Vec<GmValue>,
    wake_ms: u64,
}

#[derive(Debug, Clone)]
struct RegisteredTrigger {
    raw_pattern: String,
    norm_pattern: String,
    callback: GmValue,
}

#[derive(Debug, Clone)]
struct RegisteredRegion {
    mins: Vec3,
    maxs: Vec3,
    trigger_on_entity: Option<String>,
    trigger_on_class: Option<BotClass>,
    on_enter: Option<GmValue>,
    on_exit: Option<GmValue>,
    inside_entities: HashSet<i32>,
}

/// Sandboxed Omni-Bot `.gm` runtime instance for one loaded map script.
#[derive(Debug, Clone)]
pub struct GmRuntime {
    funcs: Vec<CompiledFunc>,
    heap: GmHeap,
    globals: BTreeMap<String, GmValue>,
    threads: Vec<GmThread>,
    triggers: Vec<RegisteredTrigger>,
    regions: Vec<RegisteredRegion>,
    server_min_class_tables: [usize; 2],
    last_min_class: [[Option<usize>; 5]; 2],
    debug_messages: Vec<String>,
    map_loaded: bool,
}

impl GmRuntime {
    /// Parse, compile, and initialize an Omni-Bot `.gm` map script under strict sandbox caps.
    ///
    /// Executes top-level declarations (`global Map = { ... }`, `global OnMapLoad = ...`, etc.)
    /// without invoking `OnMapLoad` yet; call [`Self::run_on_map_load`] once the map is ready.
    pub fn load_script(source: &str) -> Result<Self, GmError> {
        let tokens = tokenize_gm(source)?;
        let mut parser = Parser::new(&tokens);
        let stmts = parser.parse_program()?;
        let funcs = Compiler::compile_program(&stmts)?;

        let mut rt = Self {
            funcs,
            heap: GmHeap::default(),
            globals: BTreeMap::new(),
            threads: Vec::new(),
            triggers: Vec::new(),
            regions: Vec::new(),
            server_min_class_tables: [0, 0],
            last_min_class: [[None; 5]; 2],
            debug_messages: Vec::new(),
            map_loaded: false,
        };
        rt.install_stdlib()?;

        // Execute top-level module body (`FuncId(0)`).
        let mut out_cmds = Vec::new();
        let mut steps = 0usize;
        let mut main_thread = rt.make_thread(0, GmValue::Null, &[])?;
        rt.run_thread(&mut main_thread, 0, &mut steps, &mut out_cmds)?;
        if !main_thread.frames.is_empty() && rt.threads.len() < MAX_THREADS {
            rt.threads.push(main_thread);
        }
        Ok(rt)
    }

    /// Invoke `global OnMapLoad` (and `global InitializeRoutes` if defined), extract `Map.Routes`,
    /// `Map.Roles`, and `Server.MinClassCount`, and return all emitted [`GmCommand`]s.
    pub fn run_on_map_load(&mut self, now_ms: u64) -> Result<Vec<GmCommand>, GmError> {
        let mut cmds = Vec::new();
        let mut steps = 0usize;

        if let Some(on_load) = self.globals.get("OnMapLoad").cloned()
            && matches!(on_load, GmValue::Func(_))
        {
            let map_this = self.globals.get("Map").cloned().unwrap_or(GmValue::Null);
            self.invoke_callback(on_load, map_this, &[], now_ms, &mut steps, &mut cmds)?;
        }

        if let Some(init_routes) = self.globals.get("InitializeRoutes").cloned()
            && matches!(init_routes, GmValue::Func(_))
        {
            let map_this = self.globals.get("Map").cloned().unwrap_or(GmValue::Null);
            self.invoke_callback(init_routes, map_this, &[], now_ms, &mut steps, &mut cmds)?;
        }

        // Extract declarative `Map.Routes` and `Map.Roles` if populated on `global Map`.
        if let Some(GmValue::Table(map_tid)) = self.globals.get("Map").cloned() {
            if let GmValue::Table(routes_tid) = self.heap.get(map_tid, "Routes") {
                self.extract_routes_table(routes_tid, &mut cmds);
            }
            if let GmValue::Table(roles_tid) = self.heap.get(map_tid, "Roles") {
                self.extract_roles_table(roles_tid, &mut cmds);
            }
        }

        // Run any threads spawned immediately during `OnMapLoad` whose wake time is `<= now_ms`.
        self.step_threads(now_ms, &mut steps, &mut cmds)?;
        self.sync_min_class_counts(&mut cmds);
        self.map_loaded = true;
        Ok(cmds)
    }

    /// Dispatch a server announcement or trigger string to every matching `OnTrigger` callback.
    pub fn dispatch_trigger(
        &mut self,
        trigger_text: &str,
        info: Option<&GmTriggerInfo>,
        now_ms: u64,
    ) -> Result<Vec<GmCommand>, GmError> {
        let norm = normalize_match_text(trigger_text);
        if norm.is_empty() {
            return Ok(Vec::new());
        }
        let matching: Vec<GmValue> = self
            .triggers
            .iter()
            .filter(|t| {
                !t.norm_pattern.is_empty()
                    && (t.norm_pattern == norm
                        || norm.contains(&t.norm_pattern)
                        || t.raw_pattern.eq_ignore_ascii_case(trigger_text.trim()))
            })
            .map(|t| t.callback.clone())
            .collect();

        if matching.is_empty() {
            return Ok(Vec::new());
        }

        let trig_table_id = self.heap.new_table()?;
        if let Some(ti) = info {
            if let Some(ent_num) = ti.entity_num {
                self.heap.set(
                    trig_table_id,
                    "Entity".to_owned(),
                    GmValue::Int(i64::from(ent_num)),
                )?;
            }
            if let Some(ref name) = ti.entity_name {
                self.heap.set(
                    trig_table_id,
                    "EntityName".to_owned(),
                    GmValue::Str(name.clone()),
                )?;
            }
            self.heap.set(
                trig_table_id,
                "Action".to_owned(),
                GmValue::Str(ti.action.clone()),
            )?;
        } else {
            self.heap.set(
                trig_table_id,
                "Action".to_owned(),
                GmValue::Str(trigger_text.to_owned()),
            )?;
        }

        let map_this = self.globals.get("Map").cloned().unwrap_or(GmValue::Null);
        let arg = GmValue::Table(trig_table_id);
        let mut cmds = Vec::new();
        let mut steps = 0usize;

        for cb in matching {
            self.invoke_callback(
                cb,
                map_this.clone(),
                std::slice::from_ref(&arg),
                now_ms,
                &mut steps,
                &mut cmds,
            )?;
        }
        self.step_threads(now_ms, &mut steps, &mut cmds)?;
        self.sync_min_class_counts(&mut cmds);
        Ok(cmds)
    }

    /// Check `entity` against every registered `OnTriggerRegion` AABB, firing `OnEnter` / `OnExit`
    /// transitions cleanly.
    pub fn observe_region_entity(
        &mut self,
        entity: &GmRegionEntity,
        now_ms: u64,
    ) -> Result<Vec<GmCommand>, GmError> {
        if self.regions.is_empty() {
            return Ok(Vec::new());
        }
        let mut callbacks: Vec<GmValue> = Vec::new();
        for reg in &mut self.regions {
            if let Some(req_class) = reg.trigger_on_class
                && entity.class != Some(req_class)
            {
                continue;
            }
            if let Some(ref req_ent) = reg.trigger_on_entity {
                let ent_low = entity.name.to_ascii_lowercase();
                let pat_low = req_ent.to_ascii_lowercase();
                if !ent_low.contains(&pat_low) {
                    continue;
                }
            }
            let inside_now = point_in_aabb(entity.pos, reg.mins, reg.maxs);
            let was_inside = reg.inside_entities.contains(&entity.entity_num);
            if inside_now && !was_inside {
                reg.inside_entities.insert(entity.entity_num);
                if let Some(ref cb) = reg.on_enter {
                    callbacks.push(cb.clone());
                }
            } else if !inside_now && was_inside {
                reg.inside_entities.remove(&entity.entity_num);
                if let Some(ref cb) = reg.on_exit {
                    callbacks.push(cb.clone());
                }
            }
        }

        if callbacks.is_empty() {
            return Ok(Vec::new());
        }

        let ent_tid = self.heap.new_table()?;
        self.heap.set(
            ent_tid,
            "_ent_num".to_owned(),
            GmValue::Int(i64::from(entity.entity_num)),
        )?;
        self.heap.set(
            ent_tid,
            "_name".to_owned(),
            GmValue::Str(entity.name.clone()),
        )?;
        self.heap.set(
            ent_tid,
            "_team".to_owned(),
            GmValue::Int(team_to_omnibot_id(entity.team)),
        )?;
        if let Some(cls) = entity.class {
            self.heap.set(
                ent_tid,
                "_class".to_owned(),
                GmValue::Int(class_to_omnibot_id(cls)),
            )?;
        }
        self.heap
            .set(ent_tid, "_pos".to_owned(), GmValue::Vec3(entity.pos))?;

        let map_this = self.globals.get("Map").cloned().unwrap_or(GmValue::Null);
        let arg = GmValue::Table(ent_tid);
        let mut cmds = Vec::new();
        let mut steps = 0usize;
        for cb in callbacks {
            self.invoke_callback(
                cb,
                map_this.clone(),
                std::slice::from_ref(&arg),
                now_ms,
                &mut steps,
                &mut cmds,
            )?;
        }
        self.step_threads(now_ms, &mut steps, &mut cmds)?;
        self.sync_min_class_counts(&mut cmds);
        Ok(cmds)
    }

    /// Advance cooperative `thread(...)` fibers whose `sleep(...)` timers have expired by `now_ms`.
    pub fn tick(&mut self, now_ms: u64) -> Result<Vec<GmCommand>, GmError> {
        if self.threads.is_empty() {
            return Ok(Vec::new());
        }
        let mut cmds = Vec::new();
        let mut steps = 0usize;
        self.step_threads(now_ms, &mut steps, &mut cmds)?;
        self.sync_min_class_counts(&mut cmds);
        Ok(cmds)
    }

    /// Number of active/sleeping cooperative threads currently tracked by the VM.
    #[inline]
    #[must_use]
    pub fn active_thread_count(&self) -> usize {
        self.threads.len()
    }

    /// Number of registered `OnTrigger` callbacks.
    #[inline]
    #[must_use]
    pub fn trigger_count(&self) -> usize {
        self.triggers.len()
    }

    /// Number of registered `OnTriggerRegion` volumes.
    #[inline]
    #[must_use]
    pub fn region_count(&self) -> usize {
        self.regions.len()
    }

    /// Messages logged via `Util.MapDebugPrint` / `print`.
    #[inline]
    #[must_use]
    pub fn debug_messages(&self) -> &[String] {
        &self.debug_messages
    }

    /// Returns `true` after [`Self::run_on_map_load`] has executed.
    #[inline]
    #[must_use]
    pub const fn is_map_loaded(&self) -> bool {
        self.map_loaded
    }

    // -----------------------------------------------------------------------
    // Standard Omni-Bot ET Environment Installation
    // -----------------------------------------------------------------------

    fn install_stdlib(&mut self) -> Result<(), GmError> {
        // TEAM
        let team_t = self.heap.new_table()?;
        self.heap.set(team_t, "AXIS".to_owned(), GmValue::Int(1))?;
        self.heap
            .set(team_t, "ALLIES".to_owned(), GmValue::Int(2))?;
        self.globals
            .insert("TEAM".to_owned(), GmValue::Table(team_t));

        // CLASS (Omni-Bot ET IDs: 1=SOLDIER, 2=MEDIC, 3=ENGINEER, 4=FIELDOPS, 5=COVERTOPS)
        let class_t = self.heap.new_table()?;
        self.heap
            .set(class_t, "ANYPLAYER".to_owned(), GmValue::Int(0))?;
        self.heap
            .set(class_t, "SOLDIER".to_owned(), GmValue::Int(1))?;
        self.heap
            .set(class_t, "MEDIC".to_owned(), GmValue::Int(2))?;
        self.heap
            .set(class_t, "ENGINEER".to_owned(), GmValue::Int(3))?;
        self.heap
            .set(class_t, "FIELDOPS".to_owned(), GmValue::Int(4))?;
        self.heap
            .set(class_t, "COVERTOPS".to_owned(), GmValue::Int(5))?;
        self.globals
            .insert("CLASS".to_owned(), GmValue::Table(class_t));

        // ROLE (exact bit values matching BotRoleMask)
        let role_t = self.heap.new_table()?;
        let role_entries: [(&str, BotRoleMask); 17] = [
            ("NONE", BotRoleMask::NONE),
            ("ATTACKER", BotRoleMask::ATTACKER),
            ("ATTACKER1", BotRoleMask::ATTACKER1),
            ("ATTACKER2", BotRoleMask::ATTACKER2),
            ("ATTACKER3", BotRoleMask::ATTACKER3),
            ("DEFENDER", BotRoleMask::DEFENDER),
            ("DEFENDER1", BotRoleMask::DEFENDER1),
            ("DEFENDER2", BotRoleMask::DEFENDER2),
            ("DEFENDER3", BotRoleMask::DEFENDER3),
            ("INFILTRATOR", BotRoleMask::INFILTRATOR),
            ("ESCORT", BotRoleMask::ESCORT),
            ("ROAMER", BotRoleMask::ROAMER),
            ("AMBUSHER", BotRoleMask::AMBUSHER),
            ("SNIPER", BotRoleMask::SNIPER),
            ("OFFENSECAP", BotRoleMask::OFFENSECAP),
            ("DEFENSECAP", BotRoleMask::DEFENSECAP),
            ("ALL", BotRoleMask::ALL),
        ];
        for (name, mask) in role_entries {
            self.heap.set(
                role_t,
                name.to_owned(),
                GmValue::Int(i64::from(mask.bits())),
            )?;
        }
        self.globals
            .insert("ROLE".to_owned(), GmValue::Table(role_t));

        // WEAPON (mapped to exact W:ET WP_* IDs)
        let wep_t = self.heap.new_table()?;
        let wep_entries: [(&str, i32); 37] = [
            ("KNIFE", WP_KNIFE),
            ("KNIFE_KABAR", WP_KNIFE_KABAR),
            ("LUGER", WP_LUGER),
            ("COLT", WP_COLT),
            ("MP40", WP_MP40),
            ("THOMPSON", WP_THOMPSON),
            ("AXIS_GRENADE", WP_GRENADE_LAUNCHER),
            ("ALLY_GRENADE", WP_GRENADE_PINEAPPLE),
            ("PANZERFAUST", WP_PANZERFAUST),
            ("BAZOOKA", WP_BAZOOKA),
            ("FLAMETHROWER", WP_FLAMETHROWER),
            ("STEN", WP_STEN),
            ("MP34", WP_MP34),
            ("SYRINGE", WP_MEDIC_SYRINGE),
            ("AMMO_PACK", WP_AMMO),
            ("MEDKIT", WP_MEDKIT),
            ("DYNAMITE", WP_DYNAMITE),
            ("BINOCULARS", WP_BINOCULARS),
            ("PLIERS", WP_PLIERS),
            ("SMOKE_MARKER", WP_SMOKE_MARKER),
            ("KAR98", WP_KAR98),
            ("CARBINE", WP_CARBINE),
            ("GARAND", WP_GARAND),
            ("LANDMINE", WP_LANDMINE),
            ("SATCHEL", WP_SATCHEL),
            ("SMOKE_GRENADE", WP_SMOKE_BOMB),
            ("MOBILE_MG42", WP_MOBILE_MG42),
            ("MOBILE_BROWNING", WP_MOBILE_BROWNING),
            ("K43", WP_K43),
            ("FG42", WP_FG42),
            ("MORTAR", WP_MORTAR),
            ("MORTAR2", WP_MORTAR2),
            ("GPG40", WP_GPG40),
            ("M7", WP_M7),
            ("SILENCER", WP_SILENCER),
            ("SILENCED_COLT", WP_SILENCED_COLT),
            ("AKIMBO_COLT", WP_AKIMBO_COLT),
        ];
        for (name, id) in wep_entries {
            self.heap
                .set(wep_t, name.to_owned(), GmValue::Int(i64::from(id)))?;
        }
        self.heap.set(
            wep_t,
            "AKIMBO_LUGER".to_owned(),
            GmValue::Int(i64::from(WP_AKIMBO_LUGER)),
        )?;
        self.heap.set(
            wep_t,
            "AKIMBO_SILENCED_COLT".to_owned(),
            GmValue::Int(i64::from(WP_AKIMBO_SILENCEDCOLT)),
        )?;
        self.heap.set(
            wep_t,
            "AKIMBO_SILENCED_LUGER".to_owned(),
            GmValue::Int(i64::from(WP_AKIMBO_SILENCEDLUGER)),
        )?;
        self.heap.set(
            wep_t,
            "GARAND_SCOPE".to_owned(),
            GmValue::Int(i64::from(WP_GARAND_SCOPE)),
        )?;
        self.heap.set(
            wep_t,
            "K43_SCOPE".to_owned(),
            GmValue::Int(i64::from(WP_K43_SCOPE)),
        )?;
        self.heap.set(
            wep_t,
            "FG42_SCOPE".to_owned(),
            GmValue::Int(i64::from(WP_FG42_SCOPE)),
        )?;
        self.globals
            .insert("WEAPON".to_owned(), GmValue::Table(wep_t));

        // Util.*
        let util_t = self.heap.new_table()?;
        let util_fns: [(&str, NativeFn); 25] = [
            ("MapDebugPrint", NativeFn::UtilMapDebugPrint),
            ("ChangeSpawn", NativeFn::UtilChangeSpawn),
            ("ChangeSpawnForRole", NativeFn::UtilChangeSpawnForRole),
            ("AddUsePoint", NativeFn::UtilAddUsePoint),
            ("SetMaxUsers", NativeFn::UtilSetMaxUsers),
            ("SetMaxUsersInProgress", NativeFn::UtilSetMaxUsersInProgress),
            ("SetMaxUsersInUse", NativeFn::UtilSetMaxUsersInUse),
            ("LimitToClass", NativeFn::UtilLimitToClass),
            ("LimitToWeapon", NativeFn::UtilLimitToWeapon),
            ("LimitToTeam", NativeFn::UtilLimitToTeam),
            ("EnableGroup", NativeFn::UtilEnableGroup),
            ("DisableGroup", NativeFn::UtilDisableGroup),
            ("SetGroup", NativeFn::UtilSetGroup),
            ("EnableGoal", NativeFn::UtilEnableGoal),
            ("DisableGoal", NativeFn::UtilDisableGoal),
            ("Routes", NativeFn::UtilRoutes),
            ("SetGoalPosition", NativeFn::UtilSetGoalPosition),
            ("SetGoalOffset", NativeFn::UtilSetGoalOffset),
            ("ClearRoleForGoals", NativeFn::UtilClearRoleForGoals),
            ("SetRoleForGoals", NativeFn::UtilSetRoleForGoals),
            ("SetRoleForTable", NativeFn::UtilSetRoleForGoals),
            ("RandomSpawn", NativeFn::UtilChangeSpawn),
            ("ForceRouting", NativeFn::UtilNoOp),
            ("UpdateSwitchData", NativeFn::UtilNoOp),
            ("BotChat", NativeFn::UtilNoOp),
        ];
        for (name, f) in util_fns {
            self.heap.set(util_t, name.to_owned(), GmValue::Native(f))?;
        }
        self.globals
            .insert("Util".to_owned(), GmValue::Table(util_t));

        // WeaponTable.*
        let wt_t = self.heap.new_table()?;
        self.heap.set(
            wt_t,
            "SetWeaponAvailability".to_owned(),
            GmValue::Native(NativeFn::WeaponSetAvailability),
        )?;
        self.heap.set(
            wt_t,
            "SetWeaponTeamAvailability".to_owned(),
            GmValue::Native(NativeFn::WeaponSetTeamAvailability),
        )?;
        self.globals
            .insert("WeaponTable".to_owned(), GmValue::Table(wt_t));

        // Server.MinClassCount[TEAM.AXIS][CLASS.*]
        let server_t = self.heap.new_table()?;
        let mcc_t = self.heap.new_table()?;
        let axis_mcc = self.heap.new_table()?;
        let allies_mcc = self.heap.new_table()?;
        self.heap
            .set(mcc_t, "1".to_owned(), GmValue::Table(axis_mcc))?;
        self.heap
            .set(mcc_t, "2".to_owned(), GmValue::Table(allies_mcc))?;
        self.heap
            .set(server_t, "MinClassCount".to_owned(), GmValue::Table(mcc_t))?;
        self.server_min_class_tables = [axis_mcc, allies_mcc];
        self.globals
            .insert("Server".to_owned(), GmValue::Table(server_t));

        // Wp.*
        let wp_t = self.heap.new_table()?;
        self.heap.set(
            wp_t,
            "SetWaypointFlag".to_owned(),
            GmValue::Native(NativeFn::WpSetWaypointFlag),
        )?;
        self.globals.insert("Wp".to_owned(), GmValue::Table(wp_t));

        // RegionTrigger.*
        let rt_t = self.heap.new_table()?;
        self.heap.set(
            rt_t,
            "Create".to_owned(),
            GmValue::Native(NativeFn::RegionTriggerCreate),
        )?;
        self.globals
            .insert("RegionTrigger".to_owned(), GmValue::Table(rt_t));

        // Trigger.* constants
        let trig_t = self.heap.new_table()?;
        self.heap
            .set(trig_t, "OnEnter".to_owned(), GmValue::Int(1))?;
        self.heap
            .set(trig_t, "OnExit".to_owned(), GmValue::Int(2))?;
        self.globals
            .insert("Trigger".to_owned(), GmValue::Table(trig_t));

        // Global functions
        let global_fns: [(&str, NativeFn); 22] = [
            ("OnTrigger", NativeFn::OnTrigger),
            ("OnTriggerRegion", NativeFn::OnTriggerRegion),
            ("SetAvailableMapGoals", NativeFn::SetAvailableMapGoals),
            ("SetGoalPriority", NativeFn::SetGoalPriority),
            ("SetMapGoalProperties", NativeFn::SetMapGoalProperties),
            ("SetGoalRole", NativeFn::SetGoalRole),
            ("ClearGoalRole", NativeFn::ClearGoalRole),
            ("SetGoalGroup", NativeFn::SetGoalGroup),
            ("DynamicPathsUpdated", NativeFn::DynamicPathsUpdated),
            ("AABB", NativeFn::Aabb),
            ("Vec3", NativeFn::Vec3Ctor),
            ("Vector3", NativeFn::Vec3Ctor),
            ("sleep", NativeFn::Sleep),
            ("yield", NativeFn::Yield),
            ("thread", NativeFn::Thread),
            ("print", NativeFn::Print),
            ("echo", NativeFn::Print),
            ("tableCount", NativeFn::TableCount),
            ("GetEntName", NativeFn::GetEntName),
            ("GetEntTeam", NativeFn::GetEntTeam),
            ("GetEntClass", NativeFn::GetEntClass),
            ("GetEntPosition", NativeFn::GetEntPosition),
        ];
        for (name, f) in global_fns {
            self.globals.insert(name.to_owned(), GmValue::Native(f));
        }
        self.globals.insert(
            "EntityIsValid".to_owned(),
            GmValue::Native(NativeFn::EntityIsValid),
        );
        self.globals
            .insert("Map".to_owned(), GmValue::Table(self.heap.new_table()?));

        Ok(())
    }

    // -----------------------------------------------------------------------
    // Thread & Bytecode Execution
    // -----------------------------------------------------------------------

    fn make_thread(
        &self,
        func_id: usize,
        this_val: GmValue,
        args: &[GmValue],
    ) -> Result<GmThread, GmError> {
        let Some(func) = self.funcs.get(func_id) else {
            return Err(GmError::RuntimeError("invalid function ID".to_owned()));
        };
        let mut locals = vec![GmValue::Null; func.local_count];
        for (i, arg) in args.iter().take(func.param_count).enumerate() {
            locals[i] = arg.clone();
        }
        Ok(GmThread {
            frames: vec![CallFrame {
                func_id,
                ip: 0,
                locals,
                this_val,
            }],
            stack: Vec::with_capacity(16),
            wake_ms: 0,
        })
    }

    fn invoke_callback(
        &mut self,
        cb: GmValue,
        this_val: GmValue,
        args: &[GmValue],
        now_ms: u64,
        steps: &mut usize,
        cmds: &mut Vec<GmCommand>,
    ) -> Result<(), GmError> {
        let GmValue::Func(func_id) = cb else {
            return Ok(());
        };
        let mut th = self.make_thread(func_id, this_val, args)?;
        self.run_thread(&mut th, now_ms, steps, cmds)?;
        if !th.frames.is_empty() {
            if self.threads.len() >= MAX_THREADS {
                return Err(GmError::ThreadLimitExceeded);
            }
            self.threads.push(th);
        }
        Ok(())
    }

    fn step_threads(
        &mut self,
        now_ms: u64,
        steps: &mut usize,
        cmds: &mut Vec<GmCommand>,
    ) -> Result<(), GmError> {
        let mut idx = 0usize;
        while idx < self.threads.len() {
            if self.threads[idx].wake_ms > now_ms {
                idx += 1;
                continue;
            }
            let mut th = self.threads.remove(idx);
            self.run_thread(&mut th, now_ms, steps, cmds)?;
            if !th.frames.is_empty() {
                // Thread yielded / slept again; keep it alive for future ticks.
                self.threads.insert(idx, th);
                idx += 1;
            }
        }
        Ok(())
    }

    fn run_thread(
        &mut self,
        th: &mut GmThread,
        now_ms: u64,
        steps: &mut usize,
        cmds: &mut Vec<GmCommand>,
    ) -> Result<(), GmError> {
        while !th.frames.is_empty() {
            *steps += 1;
            if *steps > MAX_VM_STEPS {
                return Err(GmError::StepLimitExceeded);
            }
            let (func_id, ip) = {
                let Some(frame) = th.frames.last_mut() else {
                    break;
                };
                let pair = (frame.func_id, frame.ip);
                frame.ip += 1;
                pair
            };
            let instr = match self.funcs.get(func_id).and_then(|f| f.code.get(ip)) {
                Some(ins) => ins.clone(),
                None => {
                    th.frames.pop();
                    continue;
                }
            };

            match instr {
                Instr::LoadConst(cidx) => {
                    let val = match self.funcs[func_id].consts.get(usize::from(cidx)) {
                        Some(ConstVal::Int(n)) => GmValue::Int(*n),
                        Some(ConstVal::Float(f)) => GmValue::Float(*f),
                        Some(ConstVal::Str(s)) => GmValue::Str(s.clone()),
                        None => GmValue::Null,
                    };
                    th.stack.push(val);
                }
                Instr::LoadNull => th.stack.push(GmValue::Null),
                Instr::LoadBool(b) => th.stack.push(GmValue::Bool(b)),
                Instr::LoadThis => {
                    let this_val = th
                        .frames
                        .last()
                        .map_or(GmValue::Null, |f| f.this_val.clone());
                    th.stack.push(this_val);
                }
                Instr::LoadLocal(slot) => {
                    let v = th
                        .frames
                        .last()
                        .and_then(|f| f.locals.get(usize::from(slot)))
                        .cloned()
                        .unwrap_or(GmValue::Null);
                    th.stack.push(v);
                }
                Instr::StoreLocal(slot) => {
                    let v = th.stack.last().cloned().unwrap_or(GmValue::Null);
                    if let Some(frame) = th.frames.last_mut()
                        && let Some(cell) = frame.locals.get_mut(usize::from(slot))
                    {
                        *cell = v;
                    }
                }
                Instr::LoadGlobal(cidx) => {
                    let name = str_const(&self.funcs[func_id], cidx);
                    let v = self.globals.get(name).cloned().unwrap_or(GmValue::Null);
                    th.stack.push(v);
                }
                Instr::StoreGlobal(cidx) => {
                    let name = str_const(&self.funcs[func_id], cidx).to_owned();
                    let v = th.stack.last().cloned().unwrap_or(GmValue::Null);
                    if !self.globals.contains_key(&name) {
                        self.heap.charge(1)?;
                    }
                    self.globals.insert(name, v);
                }
                Instr::NewTable => {
                    let tid = self.heap.new_table()?;
                    th.stack.push(GmValue::Table(tid));
                }
                Instr::InitTableField(cidx) => {
                    let val = th.stack.pop().unwrap_or(GmValue::Null);
                    let key = str_const(&self.funcs[func_id], cidx).to_owned();
                    if let Some(GmValue::Table(tid)) = th.stack.last().copied_table() {
                        self.heap.set(tid, key, val)?;
                    }
                }
                Instr::InitTableIndex => {
                    let val = th.stack.pop().unwrap_or(GmValue::Null);
                    let key = th.stack.pop().unwrap_or(GmValue::Null).to_key_string();
                    if let Some(GmValue::Table(tid)) = th.stack.last().copied_table() {
                        self.heap.set(tid, key, val)?;
                    }
                }
                Instr::InitTablePush => {
                    let val = th.stack.pop().unwrap_or(GmValue::Null);
                    if let Some(GmValue::Table(tid)) = th.stack.last().copied_table() {
                        self.heap.push_indexed(tid, val)?;
                    }
                }
                Instr::GetField(cidx) => {
                    let obj = th.stack.pop().unwrap_or(GmValue::Null);
                    let field = str_const(&self.funcs[func_id], cidx);
                    let out = match obj {
                        GmValue::Table(tid) => self.heap.get(tid, field),
                        GmValue::Vec3(v) => match field {
                            "x" => GmValue::Float(f64::from(v.x)),
                            "y" => GmValue::Float(f64::from(v.y)),
                            "z" => GmValue::Float(f64::from(v.z)),
                            _ => GmValue::Null,
                        },
                        _ => GmValue::Null,
                    };
                    th.stack.push(out);
                }
                Instr::SetField(cidx) => {
                    let val = th.stack.pop().unwrap_or(GmValue::Null);
                    let obj = th.stack.pop().unwrap_or(GmValue::Null);
                    let field = str_const(&self.funcs[func_id], cidx).to_owned();
                    if let GmValue::Table(tid) = obj {
                        self.heap.set(tid, field, val.clone())?;
                    }
                    th.stack.push(val);
                }
                Instr::GetIndex => {
                    let key = th.stack.pop().unwrap_or(GmValue::Null);
                    let obj = th.stack.pop().unwrap_or(GmValue::Null);
                    let out = match obj {
                        GmValue::Table(tid) => self.heap.get(tid, &key.to_key_string()),
                        _ => GmValue::Null,
                    };
                    th.stack.push(out);
                }
                Instr::SetIndex => {
                    let val = th.stack.pop().unwrap_or(GmValue::Null);
                    let key = th.stack.pop().unwrap_or(GmValue::Null).to_key_string();
                    let obj = th.stack.pop().unwrap_or(GmValue::Null);
                    if let GmValue::Table(tid) = obj {
                        self.heap.set(tid, key, val.clone())?;
                    }
                    th.stack.push(val);
                }
                Instr::Unary(op) => {
                    let v = th.stack.pop().unwrap_or(GmValue::Null);
                    let res = match op {
                        UnaryOp::Not => GmValue::Bool(!v.is_truthy()),
                        UnaryOp::Neg => match v {
                            GmValue::Int(n) => GmValue::Int(n.saturating_neg()),
                            GmValue::Float(f) => GmValue::Float(-f),
                            GmValue::Vec3(vec) => GmValue::Vec3(-vec),
                            _ => GmValue::Int(0),
                        },
                    };
                    th.stack.push(res);
                }
                Instr::Binary(op) => {
                    let rhs = th.stack.pop().unwrap_or(GmValue::Null);
                    let lhs = th.stack.pop().unwrap_or(GmValue::Null);
                    let res = self.eval_binary(op, lhs, rhs)?;
                    th.stack.push(res);
                }
                Instr::Jump(target) => {
                    if let Some(frame) = th.frames.last_mut() {
                        frame.ip = target;
                    }
                }
                Instr::JumpIfFalse(target) => {
                    let cond = th.stack.pop().unwrap_or(GmValue::Null);
                    if !cond.is_truthy()
                        && let Some(frame) = th.frames.last_mut()
                    {
                        frame.ip = target;
                    }
                }
                Instr::JumpIfFalsePeek(target) => {
                    let truthy = th.stack.last().is_some_and(GmValue::is_truthy);
                    if !truthy && let Some(frame) = th.frames.last_mut() {
                        frame.ip = target;
                    }
                }
                Instr::JumpIfTruePeek(target) => {
                    let truthy = th.stack.last().is_some_and(GmValue::is_truthy);
                    if truthy && let Some(frame) = th.frames.last_mut() {
                        frame.ip = target;
                    }
                }
                Instr::MakeFunc(fid) => {
                    th.stack.push(GmValue::Func(fid));
                }
                Instr::Call(argc) => {
                    let n = usize::from(argc);
                    let split = th.stack.len().saturating_sub(n);
                    let args: Vec<GmValue> = th.stack.drain(split..).collect();
                    let callee = th.stack.pop().unwrap_or(GmValue::Null);
                    if let Some(sleep_ms) =
                        self.exec_call(th, callee, GmValue::Null, &args, now_ms, cmds)?
                    {
                        th.wake_ms = now_ms.saturating_add(sleep_ms);
                        return Ok(());
                    }
                }
                Instr::CallMethod(cidx, argc) => {
                    let n = usize::from(argc);
                    let split = th.stack.len().saturating_sub(n);
                    let args: Vec<GmValue> = th.stack.drain(split..).collect();
                    let obj = th.stack.pop().unwrap_or(GmValue::Null);
                    let field = str_const(&self.funcs[func_id], cidx);
                    let callee = match obj {
                        GmValue::Table(tid) => self.heap.get(tid, field),
                        _ => GmValue::Null,
                    };
                    if let Some(sleep_ms) = self.exec_call(th, callee, obj, &args, now_ms, cmds)? {
                        th.wake_ms = now_ms.saturating_add(sleep_ms);
                        return Ok(());
                    }
                }
                Instr::MakeIter => {
                    let val = th.stack.pop().unwrap_or(GmValue::Null);
                    let entries = match val {
                        GmValue::Table(tid) => {
                            let pairs: Vec<(GmValue, GmValue)> = self
                                .heap
                                .tables
                                .get(tid)
                                .map(|t| {
                                    t.entries
                                        .iter()
                                        .map(|(k, v)| {
                                            let key_val = k.parse::<i64>().map_or_else(
                                                |_| GmValue::Str(k.clone()),
                                                GmValue::Int,
                                            );
                                            (key_val, v.clone())
                                        })
                                        .collect()
                                })
                                .unwrap_or_default();
                            self.heap.charge(pairs.len().max(1))?;
                            pairs
                        }
                        _ => Vec::new(),
                    };
                    th.stack.push(GmValue::Iter { entries, cursor: 0 });
                }
                Instr::IterNext {
                    iter_local,
                    key_local,
                    val_local,
                    jump_end,
                } => {
                    if let Some(frame) = th.frames.last_mut() {
                        let next_pair = match frame.locals.get_mut(usize::from(iter_local)) {
                            Some(GmValue::Iter { entries, cursor }) if *cursor < entries.len() => {
                                let pair = entries[*cursor].clone();
                                *cursor += 1;
                                Some(pair)
                            }
                            _ => None,
                        };
                        if let Some((k, v)) = next_pair {
                            if let Some(kl) = key_local
                                && let Some(cell) = frame.locals.get_mut(usize::from(kl))
                            {
                                *cell = k;
                            }
                            if let Some(cell) = frame.locals.get_mut(usize::from(val_local)) {
                                *cell = v;
                            }
                        } else {
                            frame.ip = jump_end;
                        }
                    }
                }
                Instr::Return => {
                    let ret = th.stack.pop().unwrap_or(GmValue::Null);
                    th.frames.pop();
                    if !th.frames.is_empty() {
                        th.stack.push(ret);
                    }
                }
                Instr::Pop => {
                    th.stack.pop();
                }
                Instr::Dup => {
                    let top = th.stack.last().cloned().unwrap_or(GmValue::Null);
                    th.stack.push(top);
                }
            }
        }
        Ok(())
    }

    fn exec_call(
        &mut self,
        th: &mut GmThread,
        callee: GmValue,
        this_val: GmValue,
        args: &[GmValue],
        now_ms: u64,
        cmds: &mut Vec<GmCommand>,
    ) -> Result<Option<u64>, GmError> {
        match callee {
            GmValue::Func(fid) => {
                if th.frames.len() >= MAX_STACK_DEPTH {
                    return Err(GmError::StackOverflow);
                }
                let func = &self.funcs[fid];
                let mut locals = vec![GmValue::Null; func.local_count];
                for (i, arg) in args.iter().take(func.param_count).enumerate() {
                    locals[i] = arg.clone();
                }
                th.frames.push(CallFrame {
                    func_id: fid,
                    ip: 0,
                    locals,
                    this_val,
                });
                Ok(None)
            }
            GmValue::Native(native) => {
                let (ret, sleep_ms) = self.call_native(native, args, now_ms, cmds)?;
                th.stack.push(ret);
                Ok(sleep_ms)
            }
            // Calling null / unknown stub degrades gracefully to null (common in Omni-Bot scripts
            // referencing optional utility helpers).
            _ => {
                th.stack.push(GmValue::Null);
                Ok(None)
            }
        }
    }

    fn eval_binary(&mut self, op: BinOp, lhs: GmValue, rhs: GmValue) -> Result<GmValue, GmError> {
        match op {
            BinOp::Add => match (lhs, rhs) {
                (GmValue::Int(a), GmValue::Int(b)) => Ok(GmValue::Int(a.wrapping_add(b))),
                (GmValue::Str(a), b) => {
                    let joined = format!("{a}{}", b.to_display_string());
                    if joined.len() > MAX_STRING_BYTES {
                        return Err(GmError::MemoryLimitExceeded);
                    }
                    self.heap.charge(1 + joined.len() / 64)?;
                    Ok(GmValue::Str(joined))
                }
                (a, GmValue::Str(b)) => {
                    let joined = format!("{}{b}", a.to_display_string());
                    if joined.len() > MAX_STRING_BYTES {
                        return Err(GmError::MemoryLimitExceeded);
                    }
                    self.heap.charge(1 + joined.len() / 64)?;
                    Ok(GmValue::Str(joined))
                }
                (GmValue::Vec3(a), GmValue::Vec3(b)) => Ok(GmValue::Vec3(a + b)),
                (a, b) => Ok(GmValue::Float(
                    a.as_f64().unwrap_or(0.0) + b.as_f64().unwrap_or(0.0),
                )),
            },
            BinOp::Sub => match (lhs, rhs) {
                (GmValue::Int(a), GmValue::Int(b)) => Ok(GmValue::Int(a.wrapping_sub(b))),
                (GmValue::Vec3(a), GmValue::Vec3(b)) => Ok(GmValue::Vec3(a - b)),
                (a, b) => Ok(GmValue::Float(
                    a.as_f64().unwrap_or(0.0) - b.as_f64().unwrap_or(0.0),
                )),
            },
            BinOp::Mul => match (lhs, rhs) {
                (GmValue::Int(a), GmValue::Int(b)) => Ok(GmValue::Int(a.wrapping_mul(b))),
                (GmValue::Vec3(v), s) | (s, GmValue::Vec3(v)) => {
                    Ok(GmValue::Vec3(v * (s.as_f64().unwrap_or(0.0) as f32)))
                }
                (a, b) => Ok(GmValue::Float(
                    a.as_f64().unwrap_or(0.0) * b.as_f64().unwrap_or(0.0),
                )),
            },
            BinOp::Div => {
                let b = rhs.as_f64().unwrap_or(0.0);
                if b == 0.0 {
                    Ok(GmValue::Int(0))
                } else {
                    Ok(GmValue::Float(lhs.as_f64().unwrap_or(0.0) / b))
                }
            }
            BinOp::Mod => {
                let b = rhs.as_i64().unwrap_or(0);
                if b == 0 {
                    Ok(GmValue::Int(0))
                } else {
                    Ok(GmValue::Int(lhs.as_i64().unwrap_or(0).wrapping_rem(b)))
                }
            }
            BinOp::Shl | BinOp::Shr => {
                let a = lhs.as_i64().unwrap_or(0);
                let n = rhs.as_i64().unwrap_or(0) as u32;
                Ok(GmValue::Int(if matches!(op, BinOp::Shl) {
                    a.wrapping_shl(n)
                } else {
                    a.wrapping_shr(n)
                }))
            }
            BinOp::BitAnd => Ok(GmValue::Int(
                lhs.as_i64().unwrap_or(0) & rhs.as_i64().unwrap_or(0),
            )),
            BinOp::BitOr => Ok(GmValue::Int(
                lhs.as_i64().unwrap_or(0) | rhs.as_i64().unwrap_or(0),
            )),
            BinOp::BitXor => Ok(GmValue::Int(
                lhs.as_i64().unwrap_or(0) ^ rhs.as_i64().unwrap_or(0),
            )),
            BinOp::Eq => Ok(GmValue::Bool(values_equal(&lhs, &rhs))),
            BinOp::Ne => Ok(GmValue::Bool(!values_equal(&lhs, &rhs))),
            BinOp::Lt => Ok(GmValue::Bool(
                lhs.as_f64().unwrap_or(0.0) < rhs.as_f64().unwrap_or(0.0),
            )),
            BinOp::Le => Ok(GmValue::Bool(
                lhs.as_f64().unwrap_or(0.0) <= rhs.as_f64().unwrap_or(0.0),
            )),
            BinOp::Gt => Ok(GmValue::Bool(
                lhs.as_f64().unwrap_or(0.0) > rhs.as_f64().unwrap_or(0.0),
            )),
            BinOp::Ge => Ok(GmValue::Bool(
                lhs.as_f64().unwrap_or(0.0) >= rhs.as_f64().unwrap_or(0.0),
            )),
            BinOp::LogAnd => Ok(GmValue::Bool(lhs.is_truthy() && rhs.is_truthy())),
            BinOp::LogOr => Ok(GmValue::Bool(lhs.is_truthy() || rhs.is_truthy())),
        }
    }

    // -----------------------------------------------------------------------
    // Native Omni-Bot Function Implementations
    // -----------------------------------------------------------------------

    fn push_cmd(cmds: &mut Vec<GmCommand>, cmd: GmCommand) {
        if cmds.len() < MAX_COMMANDS_PER_STEP {
            cmds.push(cmd);
        }
    }

    fn call_native(
        &mut self,
        native: NativeFn,
        args: &[GmValue],
        now_ms: u64,
        cmds: &mut Vec<GmCommand>,
    ) -> Result<(GmValue, Option<u64>), GmError> {
        match native {
            NativeFn::OnTrigger => {
                if let (Some(pat), Some(cb)) = (args.first().and_then(GmValue::as_str), args.get(1))
                    && self.triggers.len() < MAX_TRIGGERS
                {
                    let norm = normalize_match_text(pat);
                    self.triggers.push(RegisteredTrigger {
                        raw_pattern: pat.to_owned(),
                        norm_pattern: norm,
                        callback: cb.clone(),
                    });
                }
                Ok((GmValue::Null, None))
            }
            NativeFn::OnTriggerRegion => {
                if let (Some(GmValue::Aabb { mins, maxs }), Some(cb_arg)) =
                    (args.first(), args.get(1))
                    && self.regions.len() < MAX_TRIGGER_REGIONS
                {
                    let (on_enter, on_exit, trigger_on_entity, trigger_on_class) = match cb_arg {
                        GmValue::Func(_) => (Some(cb_arg.clone()), None, None, None),
                        GmValue::Table(tid) => {
                            let enter = match self.heap.get(*tid, "OnEnter") {
                                f @ GmValue::Func(_) => Some(f),
                                _ => None,
                            };
                            let exit = match self.heap.get(*tid, "OnExit") {
                                f @ GmValue::Func(_) => Some(f),
                                _ => None,
                            };
                            let ent = self
                                .heap
                                .get(*tid, "TriggerOnEntity")
                                .as_str()
                                .map(str::to_owned);
                            let cls = self
                                .heap
                                .get(*tid, "TriggerOnClass")
                                .as_i64()
                                .and_then(omnibot_id_to_class);
                            (enter, exit, ent, cls)
                        }
                        _ => (None, None, None, None),
                    };
                    let id = self.regions.len() as i64;
                    self.regions.push(RegisteredRegion {
                        mins: mins.min(*maxs),
                        maxs: mins.max(*maxs),
                        trigger_on_entity,
                        trigger_on_class,
                        on_enter,
                        on_exit,
                        inside_entities: HashSet::new(),
                    });
                    return Ok((GmValue::Int(id), None));
                }
                Ok((GmValue::Int(-1), None))
            }
            NativeFn::RegionTriggerCreate => Ok((GmValue::Int(0), None)),
            NativeFn::SetAvailableMapGoals => {
                // `SetAvailableMapGoals(team, available, pattern_or_table)`
                let team = args
                    .first()
                    .and_then(GmValue::as_i64)
                    .map_or(GoalTeamMask::Both, omnibot_team_mask);
                let available = args.get(1).is_some_and(GmValue::is_truthy);
                let patterns = self.collect_strings(args.get(2));
                for pattern in patterns {
                    Self::push_cmd(
                        cmds,
                        GmCommand::SetAvailableMapGoals {
                            team,
                            available,
                            pattern,
                        },
                    );
                }
                Ok((GmValue::Null, None))
            }
            NativeFn::SetGoalPriority => {
                // `SetGoalPriority(pattern_or_table, priority, [team], [class])`
                let patterns = self.collect_strings(args.first());
                let priority = args
                    .get(1)
                    .and_then(GmValue::as_f64)
                    .map_or(0.5, |p| (p as f32).clamp(0.0, 2.0));
                let team = args
                    .get(2)
                    .and_then(GmValue::as_i64)
                    .map_or(GoalTeamMask::Both, omnibot_team_mask);
                let class = args
                    .get(3)
                    .and_then(GmValue::as_i64)
                    .and_then(omnibot_id_to_class);
                for pattern in patterns {
                    Self::push_cmd(
                        cmds,
                        GmCommand::SetGoalPriority {
                            pattern,
                            priority,
                            team,
                            class,
                        },
                    );
                }
                Ok((GmValue::Null, None))
            }
            NativeFn::SetMapGoalProperties => {
                let patterns = self.collect_strings(args.first());
                if let Some(GmValue::Table(tid)) = args.get(1) {
                    let stance = self
                        .heap
                        .get(*tid, "Stance")
                        .as_str()
                        .and_then(GoalStance::parse);
                    let min_camp_ms = self
                        .heap
                        .get(*tid, "MinCampTime")
                        .as_f64()
                        .filter(|&v| v >= 0.0)
                        .map(|s| (s * 1_000.0) as u32);
                    let max_camp_ms = self
                        .heap
                        .get(*tid, "MaxCampTime")
                        .as_f64()
                        .filter(|&v| v >= 0.0)
                        .map(|s| (s * 1_000.0) as u32);
                    let radius = self
                        .heap
                        .get(*tid, "Radius")
                        .as_f64()
                        .filter(|&v| v > 0.0)
                        .map(|v| v as f32);
                    let role_priority_bonus = self
                        .heap
                        .get(*tid, "RolePriorityBonus")
                        .as_f64()
                        .map(|v| (v as f32).clamp(0.0, 1.5));
                    let mut aim_vectors = Vec::new();
                    if let GmValue::Table(aim_tid) = self.heap.get(*tid, "AimVectors")
                        && let Some(atbl) = self.heap.tables.get(aim_tid)
                    {
                        for v in atbl.entries.values() {
                            if let GmValue::Vec3(vec) = v
                                && vec.is_finite()
                            {
                                aim_vectors.push(*vec);
                            }
                        }
                    }
                    for pattern in patterns {
                        Self::push_cmd(
                            cmds,
                            GmCommand::SetGoalProperties {
                                pattern,
                                stance,
                                min_camp_ms,
                                max_camp_ms,
                                radius,
                                role_priority_bonus,
                                aim_vectors: aim_vectors.clone(),
                            },
                        );
                    }
                }
                Ok((GmValue::Null, None))
            }
            NativeFn::SetGoalRole | NativeFn::UtilSetRoleForGoals => {
                let patterns = self.collect_strings(args.first());
                let roles = self.collect_role_mask(args.get(1));
                for pattern in patterns {
                    Self::push_cmd(cmds, GmCommand::SetGoalRole { pattern, roles });
                }
                Ok((GmValue::Null, None))
            }
            NativeFn::ClearGoalRole | NativeFn::UtilClearRoleForGoals => {
                let patterns = self.collect_strings(args.first());
                let roles = self.collect_role_mask(args.get(1));
                for pattern in patterns {
                    Self::push_cmd(cmds, GmCommand::ClearGoalRole { pattern, roles });
                }
                Ok((GmValue::Null, None))
            }
            NativeFn::SetGoalGroup | NativeFn::UtilSetGroup => {
                let patterns = self.collect_strings(args.first());
                if let Some(group) = args.get(1).and_then(GmValue::as_str) {
                    for pattern in patterns {
                        Self::push_cmd(
                            cmds,
                            GmCommand::SetGoalGroup {
                                pattern,
                                group: group.to_owned(),
                            },
                        );
                    }
                }
                Ok((GmValue::Null, None))
            }
            NativeFn::UtilEnableGroup | NativeFn::UtilDisableGroup => {
                let enabled = matches!(native, NativeFn::UtilEnableGroup);
                if let Some(group) = args.first().and_then(GmValue::as_str) {
                    let team = args
                        .get(1)
                        .and_then(GmValue::as_i64)
                        .map_or(GoalTeamMask::Both, omnibot_team_mask);
                    Self::push_cmd(
                        cmds,
                        GmCommand::SetGroupEnabled {
                            group: group.to_owned(),
                            team,
                            enabled,
                        },
                    );
                }
                Ok((GmValue::Null, None))
            }
            NativeFn::UtilEnableGoal | NativeFn::UtilDisableGoal => {
                let available = matches!(native, NativeFn::UtilEnableGoal);
                let patterns = self.collect_strings(args.first());
                for pattern in patterns {
                    Self::push_cmd(
                        cmds,
                        GmCommand::SetAvailableMapGoals {
                            team: GoalTeamMask::Both,
                            available,
                            pattern,
                        },
                    );
                }
                Ok((GmValue::Null, None))
            }
            NativeFn::UtilMapDebugPrint | NativeFn::Print => {
                let message = args
                    .first()
                    .map_or_else(String::new, GmValue::to_display_string);
                if self.debug_messages.len() < MAX_DEBUG_MESSAGES {
                    self.debug_messages.push(message.clone());
                }
                Self::push_cmd(cmds, GmCommand::MapDebugPrint { message });
                Ok((GmValue::Null, None))
            }
            NativeFn::UtilChangeSpawn => {
                if let (Some(team_id), Some(spawn_id)) = (
                    args.first().and_then(GmValue::as_i64),
                    args.get(1).and_then(GmValue::as_i64),
                ) && let Some(team) = omnibot_id_to_team(team_id)
                    && (1..=16).contains(&spawn_id)
                {
                    Self::push_cmd(
                        cmds,
                        GmCommand::ChangeSpawn {
                            team,
                            spawn_index: spawn_id as u8,
                            role: None,
                        },
                    );
                }
                Ok((GmValue::Null, None))
            }
            NativeFn::UtilChangeSpawnForRole => {
                if let (Some(team_id), Some(role_val), Some(spawn_id)) = (
                    args.first().and_then(GmValue::as_i64),
                    args.get(1),
                    args.get(2).and_then(GmValue::as_i64),
                ) && let Some(team) = omnibot_id_to_team(team_id)
                    && (1..=16).contains(&spawn_id)
                {
                    let role = self.collect_role_mask(Some(role_val));
                    Self::push_cmd(
                        cmds,
                        GmCommand::ChangeSpawn {
                            team,
                            spawn_index: spawn_id as u8,
                            role: (!role.is_empty()).then_some(role),
                        },
                    );
                }
                Ok((GmValue::Null, None))
            }
            NativeFn::UtilAddUsePoint => {
                let patterns = self.collect_strings(args.first());
                let mut points = Vec::new();
                match args.get(1) {
                    Some(GmValue::Vec3(v)) if v.is_finite() => points.push(*v),
                    Some(GmValue::Table(tid)) => {
                        if let Some(tbl) = self.heap.tables.get(*tid) {
                            for v in tbl.entries.values() {
                                if let GmValue::Vec3(p) = v
                                    && p.is_finite()
                                {
                                    points.push(*p);
                                }
                            }
                        }
                    }
                    _ => {}
                }
                for pattern in patterns {
                    for &point in &points {
                        Self::push_cmd(
                            cmds,
                            GmCommand::AddUsePoint {
                                pattern: pattern.clone(),
                                point,
                            },
                        );
                    }
                }
                Ok((GmValue::Null, None))
            }
            NativeFn::UtilSetMaxUsers
            | NativeFn::UtilSetMaxUsersInProgress
            | NativeFn::UtilSetMaxUsersInUse => {
                let mode = match native {
                    NativeFn::UtilSetMaxUsersInProgress => GmMaxUsersMode::InProgress,
                    NativeFn::UtilSetMaxUsersInUse => GmMaxUsersMode::InUse,
                    _ => GmMaxUsersMode::Both,
                };
                if let Some(cnt) = args.first().and_then(GmValue::as_i64) {
                    let count = cnt.max(0) as usize;
                    for pattern in self.collect_strings(args.get(1)) {
                        Self::push_cmd(
                            cmds,
                            GmCommand::SetMaxUsers {
                                pattern,
                                count,
                                mode,
                            },
                        );
                    }
                }
                Ok((GmValue::Null, None))
            }
            NativeFn::UtilLimitToClass => {
                // `Util.LimitToClass(pattern, team, class1, class2, ...)`
                let patterns = self.collect_strings(args.first());
                let team = args
                    .get(1)
                    .and_then(GmValue::as_i64)
                    .map_or(GoalTeamMask::Both, omnibot_team_mask);
                let mut classes = Vec::new();
                for arg in args.iter().skip(2) {
                    if let Some(id) = arg.as_i64()
                        && let Some(c) = omnibot_id_to_class(id)
                    {
                        classes.push(c);
                    }
                }
                for pattern in patterns {
                    Self::push_cmd(
                        cmds,
                        GmCommand::LimitToClass {
                            pattern,
                            team,
                            classes: classes.clone(),
                        },
                    );
                }
                Ok((GmValue::Null, None))
            }
            NativeFn::UtilLimitToWeapon => {
                let patterns = self.collect_strings(args.first());
                let mut weapons = Vec::new();
                for arg in args.iter().skip(1) {
                    if let Some(w) = arg.as_i64() {
                        weapons.push(w as i32);
                    }
                }
                for pattern in patterns {
                    Self::push_cmd(
                        cmds,
                        GmCommand::LimitToWeapon {
                            pattern,
                            weapons: weapons.clone(),
                        },
                    );
                }
                Ok((GmValue::Null, None))
            }
            NativeFn::UtilLimitToTeam => {
                // `Util.LimitToTeam(team, pattern)`: enables for `team`, disables for opposite.
                if let Some(team_id) = args.first().and_then(GmValue::as_i64)
                    && let Some(team) = omnibot_id_to_team(team_id)
                {
                    let other = match team {
                        BotTeam::Axis => GoalTeamMask::AlliesOnly,
                        BotTeam::Allies => GoalTeamMask::AxisOnly,
                        BotTeam::Spectator => GoalTeamMask::Both,
                    };
                    for pattern in self.collect_strings(args.get(1)) {
                        Self::push_cmd(
                            cmds,
                            GmCommand::SetAvailableMapGoals {
                                team: GoalTeamMask::from_team(team),
                                available: true,
                                pattern: pattern.clone(),
                            },
                        );
                        Self::push_cmd(
                            cmds,
                            GmCommand::SetAvailableMapGoals {
                                team: other,
                                available: false,
                                pattern,
                            },
                        );
                    }
                }
                Ok((GmValue::Null, None))
            }
            NativeFn::UtilRoutes => {
                if let Some(GmValue::Table(tid)) = args.first() {
                    self.extract_routes_table(*tid, cmds);
                }
                Ok((GmValue::Null, None))
            }
            NativeFn::UtilSetGoalPosition | NativeFn::UtilSetGoalOffset => {
                let is_offset = matches!(native, NativeFn::UtilSetGoalOffset);
                let (pos_opt, pat_arg) = match args {
                    [GmValue::Vec3(v), pat, ..] => (Some(*v), Some(pat)),
                    [x, y, z, pat, ..] => (
                        Some(Vec3::new(
                            x.as_f64().unwrap_or(0.0) as f32,
                            y.as_f64().unwrap_or(0.0) as f32,
                            z.as_f64().unwrap_or(0.0) as f32,
                        )),
                        Some(pat),
                    ),
                    _ => (None, None),
                };
                if let Some(pos) = pos_opt
                    && pos.is_finite()
                {
                    for pattern in self.collect_strings(pat_arg) {
                        if is_offset {
                            Self::push_cmd(
                                cmds,
                                GmCommand::SetGoalOffset {
                                    pattern,
                                    offset: pos,
                                },
                            );
                        } else {
                            Self::push_cmd(cmds, GmCommand::SetGoalPosition { pattern, pos });
                        }
                    }
                }
                Ok((GmValue::Null, None))
            }
            NativeFn::WeaponSetAvailability => {
                // `WeaponTable.SetWeaponAvailability(class, weapon, available)`
                let class = args
                    .first()
                    .and_then(GmValue::as_i64)
                    .and_then(omnibot_id_to_class);
                if let Some(wep) = args.get(1).and_then(GmValue::as_i64)
                    && (0..=255).contains(&wep)
                {
                    let available = args.get(2).is_some_and(GmValue::is_truthy);
                    Self::push_cmd(
                        cmds,
                        GmCommand::SetWeaponAvailability {
                            team: None,
                            class,
                            weapon_id: wep as u8,
                            available,
                        },
                    );
                }
                Ok((GmValue::Null, None))
            }
            NativeFn::WeaponSetTeamAvailability => {
                // `WeaponTable.SetWeaponTeamAvailability(team, class, weapon, available)`
                let team = args
                    .first()
                    .and_then(GmValue::as_i64)
                    .and_then(omnibot_id_to_team);
                let class = args
                    .get(1)
                    .and_then(GmValue::as_i64)
                    .and_then(omnibot_id_to_class);
                if let Some(wep) = args.get(2).and_then(GmValue::as_i64)
                    && (0..=255).contains(&wep)
                {
                    let available = args.get(3).is_some_and(GmValue::is_truthy);
                    Self::push_cmd(
                        cmds,
                        GmCommand::SetWeaponAvailability {
                            team,
                            class,
                            weapon_id: wep as u8,
                            available,
                        },
                    );
                }
                Ok((GmValue::Null, None))
            }
            NativeFn::WpSetWaypointFlag => {
                // `Wp.SetWaypointFlag(name, "closed", bool)`
                if let (Some(name), Some(flag)) = (
                    args.first().and_then(GmValue::as_str),
                    args.get(1).and_then(GmValue::as_str),
                ) {
                    let state = args.get(2).is_some_and(GmValue::is_truthy);
                    if flag.eq_ignore_ascii_case("closed") {
                        Self::push_cmd(
                            cmds,
                            GmCommand::SetNavGate {
                                name: name.to_owned(),
                                open: !state,
                            },
                        );
                    }
                }
                Ok((GmValue::Null, None))
            }
            NativeFn::DynamicPathsUpdated => {
                Self::push_cmd(cmds, GmCommand::DynamicPathsUpdated);
                Ok((GmValue::Null, None))
            }
            NativeFn::Aabb => {
                if args.len() >= 6 {
                    let a = Vec3::new(
                        args[0].as_f64().unwrap_or(0.0) as f32,
                        args[1].as_f64().unwrap_or(0.0) as f32,
                        args[2].as_f64().unwrap_or(0.0) as f32,
                    );
                    let b = Vec3::new(
                        args[3].as_f64().unwrap_or(0.0) as f32,
                        args[4].as_f64().unwrap_or(0.0) as f32,
                        args[5].as_f64().unwrap_or(0.0) as f32,
                    );
                    if a.is_finite() && b.is_finite() {
                        return Ok((
                            GmValue::Aabb {
                                mins: a.min(b),
                                maxs: a.max(b),
                            },
                            None,
                        ));
                    }
                }
                Ok((GmValue::Null, None))
            }
            NativeFn::Vec3Ctor => {
                let x = args.first().and_then(GmValue::as_f64).unwrap_or(0.0) as f32;
                let y = args.get(1).and_then(GmValue::as_f64).unwrap_or(0.0) as f32;
                let z = args.get(2).and_then(GmValue::as_f64).unwrap_or(0.0) as f32;
                let v = if x.is_finite() && y.is_finite() && z.is_finite() {
                    Vec3::new(x, y, z)
                } else {
                    Vec3::ZERO
                };
                Ok((GmValue::Vec3(v), None))
            }
            NativeFn::Sleep => {
                let secs = args
                    .first()
                    .and_then(GmValue::as_f64)
                    .unwrap_or(0.0)
                    .clamp(0.0, 3_600.0);
                let ms = (secs * 1_000.0).round() as u64;
                Ok((GmValue::Null, Some(ms.max(1))))
            }
            NativeFn::Yield => Ok((GmValue::Null, Some(1))),
            NativeFn::Thread => {
                if let Some(GmValue::Func(fid)) = args.first() {
                    if self.threads.len() >= MAX_THREADS {
                        return Err(GmError::ThreadLimitExceeded);
                    }
                    let map_this = self.globals.get("Map").cloned().unwrap_or(GmValue::Null);
                    let mut th = self.make_thread(*fid, map_this, &args[1..])?;
                    th.wake_ms = now_ms;
                    let tid = self.threads.len() as i64;
                    self.threads.push(th);
                    return Ok((GmValue::Int(tid), None));
                }
                Ok((GmValue::Int(-1), None))
            }
            NativeFn::TableCount => {
                let cnt = match args.first() {
                    Some(GmValue::Table(tid)) => {
                        self.heap.tables.get(*tid).map_or(0, |t| t.entries.len()) as i64
                    }
                    _ => 0,
                };
                Ok((GmValue::Int(cnt), None))
            }
            NativeFn::GetEntName => {
                let v = match args.first() {
                    Some(GmValue::Table(tid)) => self.heap.get(*tid, "_name"),
                    _ => GmValue::Str(String::new()),
                };
                Ok((v, None))
            }
            NativeFn::GetEntTeam => {
                let v = match args.first() {
                    Some(GmValue::Table(tid)) => self.heap.get(*tid, "_team"),
                    _ => GmValue::Int(0),
                };
                Ok((v, None))
            }
            NativeFn::GetEntClass => {
                let v = match args.first() {
                    Some(GmValue::Table(tid)) => self.heap.get(*tid, "_class"),
                    _ => GmValue::Int(0),
                };
                Ok((v, None))
            }
            NativeFn::GetEntPosition => {
                let v = match args.first() {
                    Some(GmValue::Table(tid)) => self.heap.get(*tid, "_pos"),
                    _ => GmValue::Vec3(Vec3::ZERO),
                };
                Ok((v, None))
            }
            NativeFn::EntityIsValid => Ok((
                GmValue::Bool(matches!(
                    args.first(),
                    Some(GmValue::Table(_) | GmValue::Int(_))
                )),
                None,
            )),
            NativeFn::UtilNoOp => Ok((GmValue::Null, None)),
        }
    }

    fn collect_strings(&self, val: Option<&GmValue>) -> Vec<String> {
        match val {
            Some(GmValue::Str(s)) => vec![s.clone()],
            Some(GmValue::Table(tid)) => self
                .heap
                .tables
                .get(*tid)
                .map(|t| {
                    t.entries
                        .values()
                        .filter_map(|v| v.as_str().map(str::to_owned))
                        .collect()
                })
                .unwrap_or_default(),
            _ => Vec::new(),
        }
    }

    fn collect_role_mask(&self, val: Option<&GmValue>) -> BotRoleMask {
        match val {
            Some(GmValue::Int(bits)) => BotRoleMask::from_bits(*bits as u32),
            Some(GmValue::Str(s)) => BotRoleMask::parse(s).unwrap_or(BotRoleMask::NONE),
            Some(GmValue::Table(tid)) => {
                let mut mask = BotRoleMask::NONE;
                if let Some(tbl) = self.heap.tables.get(*tid) {
                    for v in tbl.entries.values() {
                        if let Some(bits) = v.as_i64() {
                            mask.insert(BotRoleMask::from_bits(bits as u32));
                        } else if let Some(s) = v.as_str()
                            && let Some(r) = BotRoleMask::parse(s)
                        {
                            mask.insert(r);
                        }
                    }
                }
                mask
            }
            _ => BotRoleMask::NONE,
        }
    }

    fn sync_min_class_counts(&mut self, cmds: &mut Vec<GmCommand>) {
        let teams = [(0usize, BotTeam::Axis), (1usize, BotTeam::Allies)];
        let classes = [
            (0usize, "1", BotClass::Soldier),
            (1usize, "2", BotClass::Medic),
            (2usize, "3", BotClass::Engineer),
            (3usize, "4", BotClass::FieldOps),
            (4usize, "5", BotClass::CovertOps),
        ];
        for (ti, team) in teams {
            let tid = self.server_min_class_tables[ti];
            for (ci, key, class) in classes {
                let val = self.heap.get(tid, key);
                if let Some(n) = val.as_i64() {
                    let count = n.max(0) as usize;
                    if self.last_min_class[ti][ci] != Some(count) {
                        self.last_min_class[ti][ci] = Some(count);
                        Self::push_cmd(
                            cmds,
                            GmCommand::SetMinClassCount {
                                team,
                                class,
                                min: count,
                            },
                        );
                    }
                }
            }
        }
    }

    fn extract_routes_table(&self, root_tid: usize, cmds: &mut Vec<GmCommand>) {
        let Some(root) = self.heap.tables.get(root_tid) else {
            return;
        };
        let mut emitted = 0usize;
        for (goal_pat, goal_val) in &root.entries {
            if let GmValue::Table(goal_tid) = goal_val {
                self.walk_route_entries(goal_pat, None, *goal_tid, 0, &mut emitted, cmds);
            }
        }
    }

    fn walk_route_entries(
        &self,
        goal_pat: &str,
        parent_node: Option<&str>,
        tid: usize,
        depth: usize,
        emitted: &mut usize,
        cmds: &mut Vec<GmCommand>,
    ) {
        if depth >= MAX_ROUTE_DEPTH || *emitted >= MAX_ROUTE_NODES {
            return;
        }
        let Some(tbl) = self.heap.tables.get(tid) else {
            return;
        };
        for (key, val) in &tbl.entries {
            if key.eq_ignore_ascii_case("weight") {
                continue;
            }
            if *emitted >= MAX_ROUTE_NODES {
                break;
            }
            let weight = match val {
                GmValue::Table(sub_tid) => self
                    .heap
                    .get(*sub_tid, "Weight")
                    .as_f64()
                    .or_else(|| self.heap.get(*sub_tid, "weight").as_f64())
                    .map_or(1.0, |w| (w as f32).max(0.0)),
                GmValue::Int(n) => (*n as f32).max(0.0),
                GmValue::Float(f) => (*f as f32).max(0.0),
                _ => 1.0,
            };
            Self::push_cmd(
                cmds,
                GmCommand::RegisterRouteBranch {
                    goal_pattern: goal_pat.to_owned(),
                    parent_node: parent_node.map(str::to_owned),
                    target_node: key.clone(),
                    weight,
                },
            );
            *emitted += 1;
            if let GmValue::Table(sub_tid) = val {
                self.walk_route_entries(
                    goal_pat,
                    Some(key.as_str()),
                    *sub_tid,
                    depth + 1,
                    emitted,
                    cmds,
                );
            }
        }
    }

    fn extract_roles_table(&self, roles_tid: usize, cmds: &mut Vec<GmCommand>) {
        let Some(root) = self.heap.tables.get(roles_tid) else {
            return;
        };
        for (team_key, team_val) in &root.entries {
            let team = match team_key.to_ascii_uppercase().as_str() {
                "AXIS" => BotTeam::Axis,
                "ALLIES" => BotTeam::Allies,
                _ => continue,
            };
            let GmValue::Table(team_tid) = team_val else {
                continue;
            };
            let Some(team_tbl) = self.heap.tables.get(*team_tid) else {
                continue;
            };
            let mut quotas = Vec::new();
            for (role_key, role_val) in &team_tbl.entries {
                let Some(role_mask) = BotRoleMask::parse(role_key) else {
                    continue;
                };
                if role_mask.is_empty() {
                    continue;
                }
                let GmValue::Table(rtid) = role_val else {
                    continue;
                };
                let numbots = self
                    .heap
                    .get(*rtid, "numbots")
                    .as_f64()
                    .map_or(1.0, |n| (n as f32).max(0.1));
                let mut quota = RoleQuota::new(role_mask, numbots);
                if let Some(min_b) = self.heap.get(*rtid, "minbots").as_i64() {
                    quota = quota.with_min_bots(min_b.max(0) as usize);
                }
                if let Some(cls_id) = self.heap.get(*rtid, "crucialClass").as_i64()
                    && let Some(cls) = omnibot_id_to_class(cls_id)
                {
                    quota = quota.with_preferred_class(cls);
                }
                if let Some(spawn_id) = self.heap.get(*rtid, "spawnpt").as_i64()
                    && (1..=16).contains(&spawn_id)
                {
                    Self::push_cmd(
                        cmds,
                        GmCommand::ChangeSpawn {
                            team,
                            spawn_index: spawn_id as u8,
                            role: Some(role_mask),
                        },
                    );
                }
                quotas.push(quota);
            }
            if !quotas.is_empty() {
                Self::push_cmd(cmds, GmCommand::SetRoleQuotas { team, quotas });
            }
        }
    }
}

trait TablePeekExt {
    fn copied_table(&self) -> Option<GmValue>;
}

impl TablePeekExt for Option<&GmValue> {
    fn copied_table(&self) -> Option<GmValue> {
        match self {
            Some(GmValue::Table(tid)) => Some(GmValue::Table(*tid)),
            _ => None,
        }
    }
}

fn str_const(func: &CompiledFunc, idx: u16) -> &str {
    match func.consts.get(usize::from(idx)) {
        Some(ConstVal::Str(s)) => s.as_str(),
        _ => "",
    }
}

fn values_equal(a: &GmValue, b: &GmValue) -> bool {
    match (a, b) {
        (GmValue::Null, GmValue::Null) => true,
        (GmValue::Bool(x), GmValue::Bool(y)) => x == y,
        (GmValue::Int(x), GmValue::Int(y)) => x == y,
        (GmValue::Float(x), GmValue::Float(y)) => (x - y).abs() < 1e-9,
        (GmValue::Int(x), GmValue::Float(y)) | (GmValue::Float(y), GmValue::Int(x)) => {
            ((*x as f64) - y).abs() < 1e-9
        }
        (GmValue::Str(x), GmValue::Str(y)) => x == y,
        (GmValue::Table(x), GmValue::Table(y)) => x == y,
        (GmValue::Func(x), GmValue::Func(y)) => x == y,
        _ => false,
    }
}

fn point_in_aabb(pos: Vec3, mins: Vec3, maxs: Vec3) -> bool {
    (mins.x..=maxs.x).contains(&pos.x)
        && (mins.y..=maxs.y).contains(&pos.y)
        && (mins.z..=maxs.z).contains(&pos.z)
}

fn omnibot_team_mask(team_id: i64) -> GoalTeamMask {
    match team_id {
        1 => GoalTeamMask::AxisOnly,
        2 => GoalTeamMask::AlliesOnly,
        _ => GoalTeamMask::Both,
    }
}

fn omnibot_id_to_team(team_id: i64) -> Option<BotTeam> {
    match team_id {
        1 => Some(BotTeam::Axis),
        2 => Some(BotTeam::Allies),
        _ => None,
    }
}

const fn team_to_omnibot_id(team: BotTeam) -> i64 {
    match team {
        BotTeam::Axis => 1,
        BotTeam::Allies => 2,
        BotTeam::Spectator => 0,
    }
}

fn omnibot_id_to_class(class_id: i64) -> Option<BotClass> {
    match class_id {
        1 => Some(BotClass::Soldier),
        2 => Some(BotClass::Medic),
        3 => Some(BotClass::Engineer),
        4 => Some(BotClass::FieldOps),
        5 => Some(BotClass::CovertOps),
        _ => None,
    }
}

const fn class_to_omnibot_id(class: BotClass) -> i64 {
    match class {
        BotClass::Soldier => 1,
        BotClass::Medic => 2,
        BotClass::Engineer => 3,
        BotClass::FieldOps => 4,
        BotClass::CovertOps => 5,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE_OASIS_GM: &str = r#"
// Realistic Omni-Bot ET map script subset (Oasis-like)
global Map =
{
    Debug = 1,
    Wall_Destroyed = false,

    Roles =
    {
        AXIS =
        {
            DEFENDER1 = { numbots = 4, minbots = 1, spawnpt = 3 },
            DEFENDER2 = { numbots = 4, minbots = 1, crucialClass = CLASS.ENGINEER },
        },
    },

    Old_City_Wall_Destroyed = function( trigger )
    {
        this.Wall_Destroyed = true;
        SetAvailableMapGoals( TEAM.ALLIES, false, { "PLANT_Old_City_Wall", "ATTACK_wall_.*" } );
        SetAvailableMapGoals( TEAM.ALLIES, true, { "PLANT_North_Pak", "PLANT_South_Pak" } );
        SetGoalPriority( "PLANT_North_Pak", 0.95, TEAM.ALLIES, CLASS.ENGINEER );
        ClearGoalRole( "DEFEND_wall_.*", ROLE.DEFENDER1 );
        SetGoalRole( "DEFEND_north_.*", ROLE.DEFENDER1 );
        Util.ChangeSpawn( TEAM.ALLIES, 2 );
        Util.EnableGroup( "stage2_defense", TEAM.AXIS );
        Util.DisableGroup( "stage1_defense", TEAM.AXIS );
        Wp.SetWaypointFlag( "old_city_wall_wp", "closed", false );
        DynamicPathsUpdated( TEAM.ALLIES, TEAM.AXIS );
        Server.MinClassCount[TEAM.ALLIES][CLASS.ENGINEER] = 3;
        thread( Map.Delayed_Flank_Shift );
        Util.MapDebugPrint( "Old_City_Wall_Destroyed" );
    },

    Delayed_Flank_Shift = function()
    {
        sleep( 2.0 );
        SetAvailableMapGoals( TEAM.AXIS, true, "SNIPE_garrison_1" );
        Util.MapDebugPrint( "Delayed_Flank_Shift_Done" );
    },

    Tank_Past_Barrier =
    {
        Name = "Tank_Past_Barrier",
        TriggerOnEntity = "tank",
        OnEnter = function( ent )
        {
            SetAvailableMapGoals( TEAM.ALLIES, true, "ATTACK_bank_.*" );
            Util.MapDebugPrint( "Entered:" + GetEntName( ent ) );
        },
    },
};

global OnMapLoad = function()
{
    Util.DisableGoal( ".*", true );
    SetAvailableMapGoals( TEAM.ALLIES, true, { "PLANT_Old_City_Wall", "ATTACK_wall_.*" } );
    SetMapGoalProperties( "DEFEND_.*", { MinCampTime = 15, MaxCampTime = 45, Stance = "crouch" } );
    Util.AddUsePoint( "PLANT_Old_City_Wall", Vec3( 256, -128, 32 ) );
    Util.SetMaxUsers( 2, "PLANT_Old_City_Wall" );
    Util.LimitToClass( "SNIPE_.*", TEAM.AXIS, CLASS.COVERTOPS );
    SetGoalGroup( { "DEFEND_north_1", "DEFEND_north_2" }, "stage2_defense" );
    WeaponTable.SetWeaponAvailability( CLASS.SOLDIER, WEAPON.FLAMETHROWER, false );
    Server.MinClassCount[TEAM.AXIS][CLASS.MEDIC] = 2;

    OnTrigger( "Allies have breached the Old City wall!", Map.Old_City_Wall_Destroyed );
    OnTriggerRegion( AABB( 100, -200, 0, 400, 200, 128 ), Map.Tank_Past_Barrier );

    Util.MapDebugPrint( "OnMapLoad_Complete" );
};

global InitializeRoutes = function()
{
    MapRoutes =
    {
        PLANT_South_Pak =
        {
            ROUTE_AlliedSpawn =
            {
                ROUTE_old_city_wall = { Weight = 4 },
                ROUTE_tunnel = { Weight = 1 },
            },
        },
    };
    Util.Routes( MapRoutes );
};
"#;

    #[test]
    fn executes_realistic_omnibot_gm_script_goals_routes_roles_spawns_regions_and_sleep_threads() {
        let mut rt = GmRuntime::load_script(SAMPLE_OASIS_GM).expect("load sample .gm");
        let load_cmds = rt.run_on_map_load(1_000).expect("OnMapLoad");
        assert!(rt.is_map_loaded());
        assert_eq!(rt.trigger_count(), 1);
        assert_eq!(rt.region_count(), 1);

        // Verify OnMapLoad emitted properties, use point, max users, class limit, weapon toggle,
        // Server.MinClassCount, roles, and InitializeRoutes branches.
        assert!(load_cmds.iter().any(|c| matches!(
            c,
            GmCommand::AddUsePoint { pattern, point }
                if pattern == "PLANT_Old_City_Wall" && *point == Vec3::new(256.0, -128.0, 32.0)
        )));
        assert!(load_cmds.iter().any(|c| matches!(
            c,
            GmCommand::SetMaxUsers { pattern, count: 2, mode: GmMaxUsersMode::Both }
                if pattern == "PLANT_Old_City_Wall"
        )));
        assert!(load_cmds.iter().any(|c| matches!(
            c,
            GmCommand::SetWeaponAvailability {
                class: Some(BotClass::Soldier),
                weapon_id,
                available: false,
                ..
            } if *weapon_id == WP_FLAMETHROWER as u8
        )));
        assert!(load_cmds.iter().any(|c| matches!(
            c,
            GmCommand::SetMinClassCount {
                team: BotTeam::Axis,
                class: BotClass::Medic,
                min: 2,
            }
        )));
        assert!(load_cmds.iter().any(|c| matches!(
            c,
            GmCommand::RegisterRouteBranch {
                goal_pattern,
                parent_node: Some(parent),
                target_node,
                weight,
            } if goal_pattern == "PLANT_South_Pak"
                && parent == "ROUTE_AlliedSpawn"
                && target_node == "ROUTE_old_city_wall"
                && (*weight - 4.0).abs() < 1e-4
        )));
        assert!(load_cmds.iter().any(|c| matches!(
            c,
            GmCommand::SetRoleQuotas { team: BotTeam::Axis, quotas } if quotas.len() == 2
        )));

        // Dispatch wall breach trigger: spawns a delayed `sleep(2.0)` thread!
        let trig_cmds = rt
            .dispatch_trigger("Allies have breached the Old City wall!", None, 10_000)
            .expect("dispatch trigger");
        assert!(trig_cmds.iter().any(|c| matches!(
            c,
            GmCommand::ChangeSpawn {
                team: BotTeam::Allies,
                spawn_index: 2,
                role: None,
            }
        )));
        assert!(trig_cmds.iter().any(|c| matches!(
            c,
            GmCommand::SetMinClassCount {
                team: BotTeam::Allies,
                class: BotClass::Engineer,
                min: 3,
            }
        )));
        assert!(trig_cmds.iter().any(|c| matches!(
            c,
            GmCommand::SetNavGate { name, open: true } if name == "old_city_wall_wp"
        )));
        assert_eq!(rt.active_thread_count(), 1);

        // Before 2 seconds elapse, thread stays asleep.
        let early = rt.tick(11_500).expect("early tick");
        assert!(early.is_empty());
        assert_eq!(rt.active_thread_count(), 1);

        // At t = 12_000ms, `sleep(2.0)` wakes and enables SNIPE_garrison_1!
        let woken = rt.tick(12_000).expect("wake tick");
        assert!(woken.iter().any(|c| matches!(
            c,
            GmCommand::SetAvailableMapGoals {
                team: GoalTeamMask::AxisOnly,
                available: true,
                pattern,
            } if pattern == "SNIPE_garrison_1"
        )));
        assert_eq!(rt.active_thread_count(), 0);

        // Trigger region entry fires `OnEnter` with entity metadata.
        let tank_ent = GmRegionEntity {
            entity_num: 42,
            name: "tank_mover".to_owned(),
            team: BotTeam::Allies,
            class: None,
            pos: Vec3::new(250.0, 0.0, 32.0),
        };
        let reg_cmds = rt
            .observe_region_entity(&tank_ent, 13_000)
            .expect("region enter");
        assert!(reg_cmds.iter().any(|c| matches!(
            c,
            GmCommand::SetAvailableMapGoals {
                team: GoalTeamMask::AlliesOnly,
                available: true,
                pattern,
            } if pattern == "ATTACK_bank_.*"
        )));
        assert!(
            rt.debug_messages()
                .iter()
                .any(|m| m == "Entered:tank_mover")
        );
    }

    #[test]
    fn sandbox_rejects_infinite_loops_deep_recursion_and_memory_bombs() {
        // 1. Infinite loop must terminate with StepLimitExceeded.
        let inf_loop = "global OnMapLoad = function() { while (true) { x = 1; } };";
        let mut rt_loop = GmRuntime::load_script(inf_loop).expect("parse infinite loop");
        assert_eq!(rt_loop.run_on_map_load(0), Err(GmError::StepLimitExceeded));

        // 2. Infinite recursion must terminate with StackOverflow.
        let rec = "global boom = function() { boom(); }; \
                   global OnMapLoad = function() { boom(); };";
        let mut rt_rec = GmRuntime::load_script(rec).expect("parse recursion");
        assert_eq!(rt_rec.run_on_map_load(0), Err(GmError::StackOverflow));

        // 3. String doubling bomb must terminate with MemoryLimitExceeded in < 20 iterations.
        let str_bomb = r#"
            global OnMapLoad = function() {
                local s = "aaaaaaaaaaaaaaaa";
                for (local i = 0; i < 30; i += 1) {
                    s = s + s;
                }
            };
        "#;
        let mut rt_str = GmRuntime::load_script(str_bomb).expect("parse str bomb");
        assert_eq!(rt_str.run_on_map_load(0), Err(GmError::MemoryLimitExceeded));

        // 4. Table allocation bomb must terminate with MemoryLimitExceeded.
        let tbl_bomb = r#"
            global OnMapLoad = function() {
                local big = {};
                for (local i = 0; i < 30000; i += 1) {
                    big[i] = {};
                }
            };
        "#;
        let mut rt_tbl = GmRuntime::load_script(tbl_bomb).expect("parse tbl bomb");
        let tbl_res = rt_tbl.run_on_map_load(0);
        assert!(matches!(
            tbl_res,
            Err(GmError::MemoryLimitExceeded | GmError::StepLimitExceeded)
        ));

        // 5. Deeply nested parens must fail parsing with AstDepthExceeded (no Rust stack overflow).
        let deep = format!("{}{}{}", "(".repeat(120), "1", ")".repeat(120));
        assert!(matches!(
            GmRuntime::load_script(&deep),
            Err(GmError::AstDepthExceeded)
        ));
    }
}
