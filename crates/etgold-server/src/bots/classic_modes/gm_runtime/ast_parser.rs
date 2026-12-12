use super::lexer::Tok;
use super::{GmError, MAX_GM_AST_DEPTH, MAX_GM_AST_NODES};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum VarScope {
    Global,
    Local,
    Member,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum UnaryOp {
    Neg,
    Not,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum BinOp {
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
pub(super) enum AssignOp {
    Set,
    Add,
    Sub,
    Mul,
    Div,
}

#[derive(Debug, Clone)]
pub(super) enum TableEntry {
    Indexed(Expr),
    Named(String, Expr),
    Computed(Expr, Expr),
}

#[derive(Debug, Clone)]
pub(super) enum Expr {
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
pub(super) enum Stmt {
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

pub(super) struct Parser<'a> {
    tokens: &'a [Tok],
    pos: usize,
    depth: usize,
    nodes: usize,
}

impl<'a> Parser<'a> {
    pub(super) fn new(tokens: &'a [Tok]) -> Self {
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

    pub(super) fn parse_program(&mut self) -> Result<Vec<Stmt>, GmError> {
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
        self.advance();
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
        self.advance();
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
        self.advance();
        self.expect(&Tok::LParen, "'(' after while")?;
        let cond = self.parse_expr()?;
        self.expect(&Tok::RParen, "')' after while condition")?;
        let body = Box::new(self.parse_stmt()?);
        Ok(Stmt::While { cond, body })
    }

    fn parse_for(&mut self) -> Result<Stmt, GmError> {
        self.advance();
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
        self.advance();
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
