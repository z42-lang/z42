//! Helper-backed VM instruction emitters for the x86_64 Tier 0 baseline JIT.
//!
//! Covers calls, builtins, native module calls, closures, arrays, objects, fields,
//! virtual calls, type checks, static fields, structs, generics, and pointer ops.

use z42_rs::engine::ir::{IrAuxSite, IrInsn};

use super::x86_64_asm::{Cond, Reg};
use super::x86_64_emit::Emitter;
use z42_rs::engine::native::frame::JIT_STATUS_SUSPEND;

/// Integer argument registers for C helper calls (`SysV AMD64` vs `Windows x64`).
#[cfg(not(windows))]
pub(super) const ARG_REGS: [Reg; 6] = [Reg::Rdi, Reg::Rsi, Reg::Rdx, Reg::Rcx, Reg::R8, Reg::R9];
#[cfg(windows)]
pub(super) const ARG_REGS: [Reg; 4] = [Reg::Rcx, Reg::Rdx, Reg::R8, Reg::R9];

/// Stack offset of the first spilled helper argument (`0` on SysV, `32` after Win64 shadow space).
#[cfg(not(windows))]
const STACK_ARG_BASE: i32 = 0;
#[cfg(windows)]
const STACK_ARG_BASE: i32 = 32;

impl<'a> Emitter<'a> {
    /// Call a C helper whose first two arguments are `(frame: Rbx, ctx: R12)`, followed
    /// by `extra` integer/pointer arguments (up to 10 extra args = 12 total).
    pub(super) fn call_frame_helper(&mut self, addr: usize, extra: &[u64]) {
        debug_assert!(extra.len() <= 10, "stack scratch supports up to 12 args");
        let reg_cap = ARG_REGS.len();
        // Write spilled stack args first (using Rax as scratch).
        for (idx, &val) in extra.iter().enumerate() {
            let arg_pos = idx + 2;
            if arg_pos >= reg_cap {
                let stack_off = STACK_ARG_BASE + ((arg_pos - reg_cap) * 8) as i32;
                if (val as i64) >= i32::MIN as i64 && (val as i64) <= i32::MAX as i64 {
                    self.asm.mov_mem64_imm32(Reg::Rsp, stack_off, val as i32);
                } else {
                    self.asm.mov_r64_imm(Reg::Rax, val);
                    self.asm.mov_mem_r64(Reg::Rsp, stack_off, Reg::Rax);
                }
            }
        }
        // Load register args (`frame`, `ctx`, then `extra[0..reg_cap-2]`).
        self.asm.mov_rr(ARG_REGS[0], Reg::Rbx);
        self.asm.mov_rr(ARG_REGS[1], Reg::R12);
        for (idx, &val) in extra.iter().take(reg_cap - 2).enumerate() {
            self.asm.mov_r64_imm(ARG_REGS[idx + 2], val);
        }
        self.asm.call_abs(addr);
    }

    #[inline]
    pub(super) fn call_helper_0(&mut self, addr: usize) {
        self.asm.mov_rr(ARG_REGS[0], Reg::Rbx);
        self.asm.mov_rr(ARG_REGS[1], Reg::R12);
        self.asm.call_abs(addr);
    }

    #[inline]
    pub(super) fn call_helper_1u32(&mut self, addr: usize, a: u32) {
        self.asm.mov_rr(ARG_REGS[0], Reg::Rbx);
        self.asm.mov_rr(ARG_REGS[1], Reg::R12);
        self.asm.mov_r32_imm(ARG_REGS[2], a);
        self.asm.call_abs(addr);
    }

    #[inline]
    pub(super) fn call_helper_2u32(&mut self, addr: usize, a: u32, b: u32) {
        self.asm.mov_rr(ARG_REGS[0], Reg::Rbx);
        self.asm.mov_rr(ARG_REGS[1], Reg::R12);
        self.asm.mov_r32_imm(ARG_REGS[2], a);
        self.asm.mov_r32_imm(ARG_REGS[3], b);
        self.asm.call_abs(addr);
    }

    #[inline]
    pub(super) fn call_helper_3u32(&mut self, addr: usize, a: u32, b: u32, c: u32) {
        #[cfg(windows)]
        {
            // Zero-extend `c` into stack slot 5 (`[rsp + 32]`).
            self.asm.mov_r32_imm(Reg::Rax, c);
            self.asm.mov_mem_r64(Reg::Rsp, STACK_ARG_BASE, Reg::Rax);
        }
        self.asm.mov_rr(ARG_REGS[0], Reg::Rbx);
        self.asm.mov_rr(ARG_REGS[1], Reg::R12);
        self.asm.mov_r32_imm(ARG_REGS[2], a);
        self.asm.mov_r32_imm(ARG_REGS[3], b);
        #[cfg(not(windows))]
        self.asm.mov_r32_imm(ARG_REGS[4], c);
        self.asm.call_abs(addr);
    }

    /// Check `u8` helper return code in `al`: if nonzero, branch to the block's cold
    /// catch landing pad (if covered by any `try` region) or directly to `epilogue_lbl`.
    #[inline]
    pub(super) fn check_rc(&mut self) {
        let target = self.catch_or_epilogue_label();
        self.asm.test_al();
        self.asm.jcc(Cond::Ne, target);
    }

    /// Check `i32` helper return code in `eax` (used by `jit_static_get`/`jit_static_set`):
    /// if nonzero, branch to the block's cold catch landing pad (or unwind with status `1`).
    fn check_i32_rc(&mut self) {
        if self.cur_block_has_handlers {
            let target = self.catch_or_epilogue_label();
            self.asm.test_r32(Reg::Rax);
            self.asm.jcc(Cond::Ne, target);
        } else {
            let ok_lbl = self.asm.new_label();
            self.asm.test_r32(Reg::Rax);
            self.asm.jcc(Cond::E, ok_lbl);
            self.asm.mov_r32_imm(Reg::Rax, 1);
            self.asm.jmp(self.epilogue_lbl);
            self.asm.bind(ok_lbl);
        }
    }

    /// Check `u8` return code from a call site (`Call`, `VCall`, `CallIndirect`, `Builtin`,
    /// `CallNative`). If `al == JIT_STATUS_SUSPEND` (`2`), capture the direct suspend frame
    /// via `jit_capture_direct_suspend(frame, ctx, block_idx, local_i, dst)` before returning;
    /// otherwise branch to the block's cold catch landing pad (or `epilogue_lbl`).
    fn check_call_site_rc(&mut self, dst: u32) {
        let ok_lbl = self.asm.new_label();
        let non_suspend_target = self.catch_or_epilogue_label();
        self.asm.test_al();
        self.asm.jcc(Cond::E, ok_lbl);
        self.asm.cmp_al_imm8(JIT_STATUS_SUSPEND);
        self.asm.jcc(Cond::Ne, non_suspend_target);
        self.call_helper_3u32(
            self.helpers.capture_direct_suspend,
            self.block_idx as u32,
            self.local_i as u32,
            dst,
        );
        self.asm.jmp(self.epilogue_lbl);
        self.asm.bind(ok_lbl);
    }

    pub(super) fn emit_vm_insn(&mut self, insn: &IrInsn) -> Result<(), String> {
        match *insn {
            // ── Calls, Builtins, Native, Closures ─────────────────────────────
            IrInsn::Call { dst, site } => {
                let cs = *self
                    .call_sites
                    .get(site as usize)
                    .ok_or_else(|| format!("Tier0: invalid Call site {site}"))?;
                if cs.mta.len == 0 {
                    self.call_frame_helper(
                        self.helpers.call,
                        &[
                            u64::from(dst),
                            u64::from(cs.method_id),
                            cs.func.ptr as u64,
                            cs.func.len as u64,
                            cs.args.ptr as u64,
                            cs.args.len as u64,
                            cs.token_ptr as u64,
                            u64::from(cs.linear_offset),
                        ],
                    );
                } else {
                    self.call_frame_helper(
                        self.helpers.call_mta,
                        &[
                            u64::from(dst),
                            u64::from(cs.method_id),
                            cs.func.ptr as u64,
                            cs.func.len as u64,
                            cs.args.ptr as u64,
                            cs.args.len as u64,
                            cs.token_ptr as u64,
                            u64::from(cs.linear_offset),
                            cs.mta.ptr as u64,
                            cs.mta.len as u64,
                        ],
                    );
                }
                self.check_call_site_rc(dst);
                Ok(())
            }
            IrInsn::Builtin { dst, site } => {
                let IrAuxSite::Builtin {
                    name,
                    args,
                    builtin_id,
                } = *self
                    .aux_sites
                    .get(site as usize)
                    .ok_or_else(|| format!("Tier0: invalid Builtin site {site}"))?
                else {
                    return Err(format!("Tier0: malformed Builtin site {site}"));
                };
                self.call_frame_helper(
                    self.helpers.builtin,
                    &[
                        u64::from(dst),
                        u64::from(builtin_id),
                        name.ptr as u64,
                        name.len as u64,
                        args.ptr as u64,
                        args.len as u64,
                    ],
                );
                self.check_call_site_rc(dst);
                Ok(())
            }
            IrInsn::CallNative { dst, site } => {
                let IrAuxSite::CallNative {
                    module,
                    symbol,
                    args,
                    linear_offset,
                    ..
                } = *self
                    .aux_sites
                    .get(site as usize)
                    .ok_or_else(|| format!("Tier0: invalid CallNative site {site}"))?
                else {
                    return Err(format!("Tier0: malformed CallNative site {site}"));
                };
                self.call_frame_helper(
                    self.helpers.native_module,
                    &[
                        u64::from(dst),
                        module.ptr as u64,
                        module.len as u64,
                        symbol.ptr as u64,
                        symbol.len as u64,
                        args.ptr as u64,
                        args.len as u64,
                        u64::from(linear_offset),
                    ],
                );
                self.check_call_site_rc(dst);
                Ok(())
            }
            IrInsn::LoadFn { dst, site } => {
                let IrAuxSite::LoadFn {
                    func,
                    token_ptr,
                    ..
                } = *self
                    .aux_sites
                    .get(site as usize)
                    .ok_or_else(|| format!("Tier0: invalid LoadFn site {site}"))?
                else {
                    return Err(format!("Tier0: malformed LoadFn site {site}"));
                };
                self.call_frame_helper(
                    self.helpers.load_fn,
                    &[
                        u64::from(dst),
                        func.ptr as u64,
                        func.len as u64,
                        token_ptr as u64,
                    ],
                );
                self.check_rc();
                Ok(())
            }
            IrInsn::MkClos { dst, site } => {
                let IrAuxSite::MkClos {
                    baked_id,
                    fn_name,
                    token_ptr,
                    captures,
                } = *self
                    .aux_sites
                    .get(site as usize)
                    .ok_or_else(|| format!("Tier0: invalid MkClos site {site}"))?
                else {
                    return Err(format!("Tier0: malformed MkClos site {site}"));
                };
                self.call_frame_helper(
                    self.helpers.mk_clos,
                    &[
                        u64::from(dst),
                        u64::from(baked_id),
                        fn_name.ptr as u64,
                        fn_name.len as u64,
                        token_ptr as u64,
                        captures.ptr as u64,
                        captures.len as u64,
                    ],
                );
                self.check_rc();
                Ok(())
            }
            IrInsn::CallIndirect { dst, callee, site } => {
                let IrAuxSite::CallIndirect {
                    args,
                    linear_offset,
                } = *self
                    .aux_sites
                    .get(site as usize)
                    .ok_or_else(|| format!("Tier0: invalid CallIndirect site {site}"))?
                else {
                    return Err(format!("Tier0: malformed CallIndirect site {site}"));
                };
                self.call_frame_helper(
                    self.helpers.call_indirect,
                    &[
                        u64::from(dst),
                        u64::from(callee),
                        args.ptr as u64,
                        args.len as u64,
                        u64::from(linear_offset),
                    ],
                );
                self.check_call_site_rc(dst);
                Ok(())
            }

            // ── Arrays ────────────────────────────────────────────────────────
            IrInsn::ArrayNew { dst, size, site } => {
                let IrAuxSite::ArrayNew {
                    elem_tag,
                    type_param_kind,
                    type_param_index,
                    array_type_raw,
                    ..
                } = *self
                    .aux_sites
                    .get(site as usize)
                    .ok_or_else(|| format!("Tier0: invalid ArrayNew site {site}"))?
                else {
                    return Err(format!("Tier0: malformed ArrayNew site {site}"));
                };
                let owner = if type_param_kind == 2 && type_param_index >= 0 {
                    owner_type(self.func_name).unwrap_or("")
                } else {
                    ""
                };
                self.call_frame_helper(
                    self.helpers.array_new,
                    &[
                        u64::from(dst),
                        u64::from(size),
                        u64::from(elem_tag),
                        array_type_raw as u64,
                        (type_param_index as u32) as u64,
                        u64::from(type_param_kind),
                        owner.as_ptr() as u64,
                        owner.len() as u64,
                    ],
                );
                self.check_rc();
                Ok(())
            }
            IrInsn::ArrayNewLit { dst, site } => {
                let IrAuxSite::ArrayNewLit {
                    elems,
                    array_type_raw,
                    ..
                } = *self
                    .aux_sites
                    .get(site as usize)
                    .ok_or_else(|| format!("Tier0: invalid ArrayNewLit site {site}"))?
                else {
                    return Err(format!("Tier0: malformed ArrayNewLit site {site}"));
                };
                self.call_frame_helper(
                    self.helpers.array_new_lit,
                    &[
                        u64::from(dst),
                        elems.ptr as u64,
                        elems.len as u64,
                        array_type_raw as u64,
                    ],
                );
                self.check_rc();
                Ok(())
            }
            IrInsn::ArrayGet {
                dst,
                arr,
                idx,
                erased,
            } => {
                self.call_frame_helper(
                    self.helpers.array_get,
                    &[
                        u64::from(dst),
                        u64::from(arr),
                        u64::from(idx),
                        u64::from(erased),
                    ],
                );
                self.check_rc();
                Ok(())
            }
            IrInsn::ArraySet { arr, idx, val } => {
                self.call_helper_3u32(self.helpers.array_set, arr, idx, val);
                self.check_rc();
                Ok(())
            }
            IrInsn::ArrayLen { dst, arr } => {
                self.call_helper_2u32(self.helpers.array_len, dst, arr);
                self.check_rc();
                Ok(())
            }

            // ── Objects, Fields, Virtual Calls, Type Checks, Statics ──────────
            IrInsn::ObjNew { dst, site } => {
                let IrAuxSite::ObjNew {
                    class_name,
                    ctor_name,
                    args,
                    object_args_raw,
                    site_ptr,
                    ctor_known,
                    ..
                } = *self
                    .aux_sites
                    .get(site as usize)
                    .ok_or_else(|| format!("Tier0: invalid ObjNew site {site}"))?
                else {
                    return Err(format!("Tier0: malformed ObjNew site {site}"));
                };
                self.call_frame_helper(
                    self.helpers.obj_new,
                    &[
                        u64::from(dst),
                        class_name.ptr as u64,
                        class_name.len as u64,
                        ctor_name.ptr as u64,
                        ctor_name.len as u64,
                        args.ptr as u64,
                        args.len as u64,
                        object_args_raw as u64,
                        site_ptr as u64,
                        u64::from(ctor_known),
                    ],
                );
                self.check_rc();
                Ok(())
            }
            IrInsn::Typeof { dst, site } => {
                let IrAuxSite::Typeof {
                    type_name,
                    type_args,
                } = *self
                    .aux_sites
                    .get(site as usize)
                    .ok_or_else(|| format!("Tier0: invalid Typeof site {site}"))?
                else {
                    return Err(format!("Tier0: malformed Typeof site {site}"));
                };
                self.call_frame_helper(
                    self.helpers.typeof_op,
                    &[
                        u64::from(dst),
                        type_name.ptr as u64,
                        type_name.len as u64,
                        type_args.ptr as u64,
                        type_args.len as u64,
                    ],
                );
                Ok(())
            }
            IrInsn::FieldGet {
                dst,
                obj,
                ic_ptr,
                name_idx,
            } => {
                let name = *self
                    .strs
                    .get(name_idx as usize)
                    .ok_or_else(|| format!("Tier0: invalid FieldGet name_idx {name_idx}"))?;
                self.call_frame_helper(
                    self.helpers.field_get,
                    &[
                        u64::from(dst),
                        u64::from(obj),
                        name.ptr as u64,
                        name.len as u64,
                        ic_ptr as u64,
                    ],
                );
                self.check_rc();
                Ok(())
            }
            IrInsn::FieldSet {
                obj,
                val,
                ic_ptr,
                name_idx,
            } => {
                let name = *self
                    .strs
                    .get(name_idx as usize)
                    .ok_or_else(|| format!("Tier0: invalid FieldSet name_idx {name_idx}"))?;
                self.call_frame_helper(
                    self.helpers.field_set,
                    &[
                        u64::from(obj),
                        name.ptr as u64,
                        name.len as u64,
                        u64::from(val),
                        ic_ptr as u64,
                    ],
                );
                self.check_rc();
                Ok(())
            }
            IrInsn::VCall { dst, obj, site } => {
                let vs = *self
                    .vcall_sites
                    .get(site as usize)
                    .ok_or_else(|| format!("Tier0: invalid VCall site {site}"))?;
                if vs.mta.len == 0 {
                    self.call_frame_helper(
                        self.helpers.vcall,
                        &[
                            u64::from(dst),
                            u64::from(obj),
                            vs.method.ptr as u64,
                            vs.method.len as u64,
                            vs.args.ptr as u64,
                            vs.args.len as u64,
                            vs.ic_ptr as u64,
                            u64::from(vs.linear_offset),
                        ],
                    );
                } else {
                    self.call_frame_helper(
                        self.helpers.vcall_mta,
                        &[
                            u64::from(dst),
                            u64::from(obj),
                            vs.method.ptr as u64,
                            vs.method.len as u64,
                            vs.args.ptr as u64,
                            vs.args.len as u64,
                            vs.ic_ptr as u64,
                            u64::from(vs.linear_offset),
                            vs.mta.ptr as u64,
                            vs.mta.len as u64,
                        ],
                    );
                }
                self.check_call_site_rc(dst);
                Ok(())
            }
            IrInsn::IsInstance { dst, obj, site } => {
                let IrAuxSite::TypeCheck {
                    class_name,
                    type_key_ptr,
                } = *self
                    .aux_sites
                    .get(site as usize)
                    .ok_or_else(|| format!("Tier0: invalid IsInstance site {site}"))?
                else {
                    return Err(format!("Tier0: malformed IsInstance site {site}"));
                };
                self.call_frame_helper(
                    self.helpers.is_instance,
                    &[
                        u64::from(dst),
                        u64::from(obj),
                        class_name.ptr as u64,
                        class_name.len as u64,
                        type_key_ptr as u64,
                    ],
                );
                Ok(())
            }
            IrInsn::AsCast { dst, obj, site } => {
                let IrAuxSite::TypeCheck {
                    class_name,
                    type_key_ptr,
                } = *self
                    .aux_sites
                    .get(site as usize)
                    .ok_or_else(|| format!("Tier0: invalid AsCast site {site}"))?
                else {
                    return Err(format!("Tier0: malformed AsCast site {site}"));
                };
                self.call_frame_helper(
                    self.helpers.as_cast,
                    &[
                        u64::from(dst),
                        u64::from(obj),
                        class_name.ptr as u64,
                        class_name.len as u64,
                        type_key_ptr as u64,
                    ],
                );
                self.check_rc();
                Ok(())
            }
            IrInsn::StaticGet { dst, site, .. } => {
                let IrAuxSite::StaticField {
                    field, field_id, ..
                } = *self
                    .aux_sites
                    .get(site as usize)
                    .ok_or_else(|| format!("Tier0: invalid StaticGet site {site}"))?
                else {
                    return Err(format!("Tier0: malformed StaticGet site {site}"));
                };
                self.call_frame_helper(
                    self.helpers.static_get,
                    &[
                        u64::from(dst),
                        u64::from(field_id),
                        field.ptr as u64,
                        field.len as u64,
                    ],
                );
                self.check_i32_rc();
                Ok(())
            }
            IrInsn::StaticSet { val, site, .. } => {
                let IrAuxSite::StaticField {
                    field, field_id, ..
                } = *self
                    .aux_sites
                    .get(site as usize)
                    .ok_or_else(|| format!("Tier0: invalid StaticSet site {site}"))?
                else {
                    return Err(format!("Tier0: malformed StaticSet site {site}"));
                };
                self.call_frame_helper(
                    self.helpers.static_set,
                    &[
                        u64::from(field_id),
                        u64::from(val),
                        field.ptr as u64,
                        field.len as u64,
                    ],
                );
                self.check_i32_rc();
                Ok(())
            }

            // ── Structs, Generics, Pointers ───────────────────────────────────
            IrInsn::StructAlloc { dst, site } => {
                let IrAuxSite::StructAlloc {
                    type_name,
                    size,
                    site_ptr,
                } = *self
                    .aux_sites
                    .get(site as usize)
                    .ok_or_else(|| format!("Tier0: invalid StructAlloc site {site}"))?
                else {
                    return Err(format!("Tier0: malformed StructAlloc site {site}"));
                };
                self.call_frame_helper(
                    self.helpers.struct_alloc,
                    &[
                        u64::from(dst),
                        type_name.ptr as u64,
                        type_name.len as u64,
                        u64::from(size),
                        site_ptr as u64,
                    ],
                );
                Ok(())
            }
            IrInsn::StructCopy { dst, src, size } => {
                self.call_helper_3u32(self.helpers.struct_copy, dst, src, size);
                self.check_rc();
                Ok(())
            }
            IrInsn::StructCopyDynamic { dst, src } => {
                self.call_helper_2u32(self.helpers.struct_copy_dynamic, dst, src);
                self.check_rc();
                Ok(())
            }
            IrInsn::StructFieldGetPrim { dst, base, site } => {
                let IrAuxSite::StructFieldPrim {
                    root_type,
                    path,
                    cache_ptr,
                    kind,
                } = *self
                    .aux_sites
                    .get(site as usize)
                    .ok_or_else(|| format!("Tier0: invalid StructFieldGetPrim site {site}"))?
                else {
                    return Err(format!("Tier0: malformed StructFieldGetPrim site {site}"));
                };
                self.call_frame_helper(
                    self.helpers.struct_field_get_prim,
                    &[
                        u64::from(dst),
                        u64::from(base),
                        root_type.ptr as u64,
                        root_type.len as u64,
                        path.ptr as u64,
                        path.len as u64,
                        u64::from(kind),
                        cache_ptr as u64,
                    ],
                );
                self.check_rc();
                Ok(())
            }
            IrInsn::StructFieldSetPrim { base, val, site } => {
                let IrAuxSite::StructFieldPrim {
                    root_type,
                    path,
                    cache_ptr,
                    kind,
                } = *self
                    .aux_sites
                    .get(site as usize)
                    .ok_or_else(|| format!("Tier0: invalid StructFieldSetPrim site {site}"))?
                else {
                    return Err(format!("Tier0: malformed StructFieldSetPrim site {site}"));
                };
                self.call_frame_helper(
                    self.helpers.struct_field_set_prim,
                    &[
                        u64::from(base),
                        root_type.ptr as u64,
                        root_type.len as u64,
                        path.ptr as u64,
                        path.len as u64,
                        u64::from(kind),
                        cache_ptr as u64,
                        u64::from(val),
                    ],
                );
                self.check_rc();
                Ok(())
            }
            IrInsn::DefaultOf { dst, param_index } => {
                self.call_helper_2u32(self.helpers.default_of, dst, u32::from(param_index));
                self.check_rc();
                Ok(())
            }
            IrInsn::MethodTypeArg { dst, param_index } => {
                self.call_helper_2u32(self.helpers.method_type_arg, dst, u32::from(param_index));
                Ok(())
            }
            IrInsn::LoadMethodWitness { dst, slot } => {
                self.call_helper_2u32(self.helpers.load_method_witness, dst, u32::from(slot));
                self.check_rc();
                Ok(())
            }
            IrInsn::MethodStructAlloc { dst, param_index } => {
                self.call_helper_2u32(
                    self.helpers.method_struct_alloc,
                    dst,
                    u32::from(param_index),
                );
                self.check_rc();
                Ok(())
            }
            IrInsn::MethodDefault { dst, param_index } => {
                self.call_helper_2u32(self.helpers.method_default, dst, u32::from(param_index));
                Ok(())
            }
            IrInsn::LoadLocalAddr { dst, slot } => {
                self.call_helper_2u32(self.helpers.load_local_addr, dst, slot);
                self.check_rc();
                Ok(())
            }
            IrInsn::LoadElemAddr { dst, arr, idx } => {
                let off = self.current_linear_offset();
                self.call_frame_helper(
                    self.helpers.load_elem_addr,
                    &[
                        u64::from(dst),
                        u64::from(arr),
                        u64::from(idx),
                        u64::from(off),
                    ],
                );
                self.check_rc();
                Ok(())
            }
            IrInsn::LoadFieldAddr { dst, obj, name_idx } => {
                let name = *self
                    .strs
                    .get(name_idx as usize)
                    .ok_or_else(|| format!("Tier0: invalid LoadFieldAddr name_idx {name_idx}"))?;
                let off = self.current_linear_offset();
                self.call_frame_helper(
                    self.helpers.load_field_addr,
                    &[
                        u64::from(dst),
                        u64::from(obj),
                        name.ptr as u64,
                        name.len as u64,
                        u64::from(off),
                    ],
                );
                self.check_rc();
                Ok(())
            }
            IrInsn::PinPtr { dst, src } => {
                let off = self.current_linear_offset();
                self.call_helper_3u32(self.helpers.pin_ptr, dst, src, off);
                self.check_rc();
                Ok(())
            }
            IrInsn::UnpinPtr { view } => {
                let off = self.current_linear_offset();
                self.call_helper_2u32(self.helpers.unpin_ptr, view, off);
                self.check_rc();
                Ok(())
            }
            _ => Err(format!(
                "Tier0: unsupported opcode in `{}`",
                self.func_name
            )),
        }
    }
}

/// Extract owning type name from a method name like `Foo.bar` (matches `translate::owner_type`).
fn owner_type(func_name: &str) -> Option<&str> {
    let dot = func_name.rfind('.')?;
    (dot > 0).then_some(&func_name[..dot])
}
