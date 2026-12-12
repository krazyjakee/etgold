use super::GmError;
use super::parser::{AssignOp, BinOp, Expr, Stmt, TableEntry, UnaryOp, VarScope};

#[derive(Debug, Clone)]
pub(super) enum ConstVal {
    Int(i64),
    Float(f64),
    Str(String),
}

#[derive(Debug, Clone)]
pub(super) enum Instr {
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
pub(super) struct CompiledFunc {
    pub(super) param_count: usize,
    pub(super) local_count: usize,
    pub(super) code: Vec<Instr>,
    pub(super) consts: Vec<ConstVal>,
}

struct LoopCtx {
    break_jumps: Vec<usize>,
    continue_jumps: Vec<usize>,
    continue_target: Option<usize>,
}

pub(super) struct Compiler {
    funcs: Vec<CompiledFunc>,
}

impl Compiler {
    pub(super) fn compile_program(stmts: &[Stmt]) -> Result<Vec<CompiledFunc>, GmError> {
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
