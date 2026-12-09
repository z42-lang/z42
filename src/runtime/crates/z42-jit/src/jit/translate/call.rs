//! Call/Builtin/closure (LoadFn/MkClos/CallIndirect) translation.
//!
//! Split out of `translate/mod.rs` by refactor-jit-translate-split (H2).
//! Each `tr_*` is dispatched from the driver's per-block instruction loop.

use super::*;
use super::ctx::TxCtx;

impl<'a, 'b> TxCtx<'a, 'b> {
    pub(super) fn tr_call(&mut self, instr: &Instruction) -> Result<()> {
        match instr {
                Instruction::Call(insn) => {
                    // perf-str-jit-intrinsics: `string.CharAt` / `s[i]` (and any other
                    // static call that forwards to `__str_length` / `__str_char_at`)
                    // inline, with this helper sequence as the slow path.
                    match self.str_intrinsic_of_call(insn) {
                        Some(k) => self.emit_str_intrinsic(k, insn.dst, &insn.args, true,
                            |cx| cx.emit_call_helper(insn)),
                        None => self.emit_direct_field_read(insn),
                    }
                }
                Instruction::Builtin(insn) => {
                    let BuiltinInsn { dst, name, args } = &**insn;
                    if (name == "__async_suspend" || name == "__sync_await") && args.len() == 1 {
                        let src = args[0];
                        if *dst != src {
                            if is_drop_free_primitive(self.func, *dst)
                                && is_drop_free_primitive(self.func, src)
                            {
                                emit_primitive_copy(self.builder, self.regs_base, *dst, src);
                            } else {
                                let d = self.ri(*dst);
                                let s = self.ri(src);
                                self.builder.ins().call(self.hr_copy, &[self.frame_val, self.ctx_val, d, s]);
                            }
                        }
                        return Ok(());
                    }
                    // formalize-jit-method-token Phase 2 : emit the
                    // pre-resolved BuiltinId as an i32 const for zero-hash dispatch.
                    // fix-jit-builtin-ext-fallback: also emit the name pointer so an
                    // UNRESOLVED id resolves by name at call time. `resolved` may now be
                    // UNRESOLVED at this site (native-ext facade unresolvable at compile
                    // time — see `resolver`) OR absent (resolver hadn't run: direct
                    // compile_module test callers / lazy JIT-first compile). In BOTH cases
                    // fall through to a runtime name lookup in `jit_builtin` instead of
                    // panicking; static builtins still resolve to their id here.
                    let d = self.ri(*dst);
                    let (np, nl) = self.str_val(name);
                    let (ap, al) = self.regs_val(args);
                    let builtin_id = self.func.resolved.get()
                        .and_then(|r| {
                            let site = *r.site_index.get(self.block_idx)?.get(self.instr_idx)?;
                            r.builtin_tokens.get(site as usize).copied()
                        })
                        .filter(|&id| id != crate::object::tokens::UNRESOLVED)
                        .or_else(|| self.callees.builtins().id_of(name).map(|b| b.0))
                        .unwrap_or(crate::object::tokens::UNRESOLVED);
                    let bid = self.builder.ins().iconst(types::I32, builtin_id as i64);
                    let inst = self.builder.ins().call(self.hr_builtin, &[self.frame_val, self.ctx_val, d, bid, np, nl, ap, al]);
                    let ret  = self.builder.inst_results(inst)[0]; self.check(ret);
                }

                Instruction::CallNative(insn) if insn.type_name.is_empty() => {
                    let d = self.ri(insn.dst);
                    let (mp, ml) = self.str_val(&insn.module);
                    let (np, nl) = self.str_val(&insn.symbol);
                    let (ap, al) = self.regs_val(&insn.args);
                    let inst = self.builder.ins().call(self.hr_native_module,
                        &[self.frame_val, self.ctx_val, d, mp, ml, np, nl, ap, al]);
                    let ret = self.builder.inst_results(inst)[0]; self.check(ret);
                    emit_safepoint_check(self.builder, self.ctx_val, self.frame_val, self.hr_check_safepoint_slow);
                }

                // Arrays
                // P1-2 PR 8: a function reference's target is its site's `FnId` token. Bound
                // at translate time (load-time pre-fill or an earlier execution) ⇒ baked: a
                // `LoadFn` is then a plain native store of `Value::FuncRef(id)`. Otherwise the
                // helper binds it on first execution (and stores the token for later ones).
                Instruction::LoadFn(insn) => {
                    let LoadFnInsn { dst, func } = &**insn;
                    let tok = fn_ref_token_at(self.func, self.block_idx, self.instr_idx);
                    let baked = tok.map_or(crate::object::tokens::UNRESOLVED,
                        |t| t.load(std::sync::atomic::Ordering::Relaxed));
                    if baked != crate::object::tokens::UNRESOLVED {
                        let addr = reg_addr(self.builder, self.regs_base, *dst);
                        let v = self.builder.ins().iconst(types::I64, baked as i64);
                        store_const_tag(self.builder, addr, TAG_FUNCREF, v);
                    } else {
                        let d = self.ri(*dst);
                        let (np, nl) = self.str_val(func);
                        let tp = self.builder.ins().iconst(self.ptr,
                            tok.map_or(std::ptr::null(), |t| t as *const _) as i64);
                        let inst = self.builder.ins().call(self.hr_load_fn, &[self.frame_val, self.ctx_val, d, np, nl, tp]);
                        let ret  = self.builder.inst_results(inst)[0]; self.check(ret);
                    }
                }
                Instruction::MkClos(insn) => {
                    let MkClosInsn { dst, fn_name, captures } = &**insn;
                    let d = self.ri(*dst);
                    let tok = fn_ref_token_at(self.func, self.block_idx, self.instr_idx);
                    let baked = tok.map_or(crate::object::tokens::UNRESOLVED,
                        |t| t.load(std::sync::atomic::Ordering::Relaxed));
                    let bv = self.builder.ins().iconst(types::I32, baked as i64);
                    let (np, nl) = self.str_val(fn_name);
                    let tp = self.builder.ins().iconst(self.ptr,
                        tok.map_or(std::ptr::null(), |t| t as *const _) as i64);
                    let (cp, cl) = self.regs_val(captures);
                    let inst = self.builder.ins().call(self.hr_mk_clos,
                        &[self.frame_val, self.ctx_val, d, bv, np, nl, tp, cp, cl]);
                    let ret  = self.builder.inst_results(inst)[0]; self.check(ret);
                }
                Instruction::CallIndirect { dst, callee, args } => {
                    let d = self.ri(*dst);
                    let c = self.ri(*callee);
                    let (ap, al) = self.regs_val(args);
                    // jit-stack-trace: call-site code offset.
                    let off_val = self.builder.ins().iconst(types::I32, self.func.linear_offset(self.block_idx as u32, self.instr_idx as u32) as i64);
                    let inst = self.builder.ins().call(self.hr_call_indirect,
                        &[self.frame_val, self.ctx_val, d, c, ap, al, off_val]);
                    let ret  = self.builder.inst_results(inst)[0]; self.check(ret);
                    // add-gc-safepoint-jit : post-CallIndirect
                    // safepoint, see Instruction::Call for rationale.
                    emit_safepoint_check(self.builder, self.ctx_val, self.frame_val, self.hr_check_safepoint_slow);
                }
            _ => anyhow::bail!("tr_call: unexpected opcode in category dispatch"),
        }
        Ok(())
    }

    /// The `jit_call` helper sequence for a `Call` site (call + exception check +
    /// post-call safepoint). Also the slow path of an inlined string intrinsic.
    pub(super) fn emit_call_helper(&mut self, insn: &CallInsn) {
        let CallInsn { dst, func: fname, args, method_type_args } = insn;
        let d = self.ri(*dst);
        let (np, nl) = self.str_val(fname);
        let (ap, al) = self.regs_val(args);
        let mid = method_id_at(self.func, self.block_idx, self.instr_idx);
        let mid_val = self.builder.ins().iconst(types::I32, mid as i64);
        // The site's `method_tokens` cell: a callee bound after this
        // translation (first dispatch, by either backend) is read from
        // here, so the name is resolved once per site.
        let ic_ptr = method_token_ptr_at(self.func, self.block_idx, self.instr_idx);
        let ic_val = self.builder.ins().iconst(self.ptr, ic_ptr as i64);
        // jit-stack-trace: pass this site's code offset so jit_call can
        // stamp the caller's frame before descending into the callee.
        let off_val = self.builder.ins().iconst(types::I32, self.func.linear_offset(self.block_idx as u32, self.instr_idx as u32) as i64);
        // A method-level generic site (jit-generic-call-sites): the site's type args are a
        // constant of the instruction — bake their address like `Typeof`'s type_args (the
        // Module owns the instruction for as long as this code can run). The helper
        // binds any forwarding markers against the caller activation.
        let inst = if method_type_args.is_empty() {
            self.builder.ins().call(self.hr_call, &[self.frame_val, self.ctx_val, d, mid_val, np, nl, ap, al, ic_val, off_val])
        } else {
            let tap = self.builder.ins().iconst(self.ptr, method_type_args.as_ptr() as i64);
            let tal = self.builder.ins().iconst(types::I64, method_type_args.len() as i64);
            self.builder.ins().call(self.hr_call_mta, &[self.frame_val, self.ctx_val, d, mid_val, np, nl, ap, al, ic_val, off_val, tap, tal])
        };
        let ret  = self.builder.inst_results(inst)[0]; self.check(ret);
        // add-gc-safepoint-jit : post-Call safepoint
        // — long callees may yield to a GC request that arrived
        // partway through; the caller catches it on return.
        emit_safepoint_check(self.builder, self.ctx_val, self.frame_val, self.hr_check_safepoint_slow);
    }
}
