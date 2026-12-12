use super::ast_parser::{BinOp, UnaryOp};
use super::compiler::{CompiledFunc, ConstVal, Instr};
use super::heap::{CallFrame, GmThread, GmValue};
use super::{
    GmCommand, GmError, GmRuntime, MAX_STACK_DEPTH, MAX_STRING_BYTES, MAX_THREADS, MAX_VM_STEPS,
};

impl GmRuntime {
    pub(super) fn make_thread(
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

    pub(super) fn invoke_callback(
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

    pub(super) fn step_threads(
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

    pub(super) fn run_thread(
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
                    if let Some(&GmValue::Table(tid)) = th.stack.last() {
                        self.heap.set(tid, key, val)?;
                    }
                }
                Instr::InitTableIndex => {
                    let val = th.stack.pop().unwrap_or(GmValue::Null);
                    let key = th.stack.pop().unwrap_or(GmValue::Null).to_key_string();
                    if let Some(&GmValue::Table(tid)) = th.stack.last() {
                        self.heap.set(tid, key, val)?;
                    }
                }
                Instr::InitTablePush => {
                    let val = th.stack.pop().unwrap_or(GmValue::Null);
                    if let Some(&GmValue::Table(tid)) = th.stack.last() {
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
