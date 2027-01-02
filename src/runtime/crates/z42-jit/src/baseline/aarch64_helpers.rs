//! Helper-backed VM instruction emitters for the AArch64 Tier 0 baseline JIT.
//!
//! Covers calls, builtins, native module calls, closures, arrays, objects, fields,
//! virtual calls, type checks, static fields, structs, generics, and pointer ops.

use z42_rs::engine::ir::{IrAuxSite, IrInsn};

use super::aarch64_asm::{Cond, Reg};
use super::aarch64_emit::Emitter;
use z42_rs::engine::native::frame::JIT_STATUS_SUSPEND;

/// AAPCS64 integer argument registers (arguments 1..8; args 9..12 go to `[sp + 0, 8, 16, 24]`).
const ARG_REGS: [Reg; 8] = [
    Reg::X0,
    Reg::X1,
    Reg::X2,
    Reg::X3,
    Reg::X4,
    Reg::X5,
    Reg::X6,
    Reg::X7,
];

impl<'a> Emitter<'a> {
    /// Call a C helper whose first two arguments are `(frame: X19, ctx: X20)`, followed
    /// by `extra` integer/pointer arguments (up to 10 extra args = 12 total).
    ///
    /// Note: all spilled arguments (positions 9..12) across z42's helper table land on
    /// 8-byte-aligned stack slots `[sp + 0, 8, 16, 24]` under both Linux AAPCS64 and
    /// Apple ARM64 natural-alignment rules.
    pub(super) fn call_frame_helper(&mut self, addr: usize, extra: &[u64]) {
        debug_assert!(extra.len() <= 10, "AArch64 frame supports up to 12 args");
        for (idx, &val) in extra.iter().enumerate() {
            let arg_pos = idx + 2;
            if arg_pos >= 8 {
                let stack_off = ((arg_pos - 8) * 8) as i32;
                self.asm.mov_imm64(Reg::X9, val);
                self.asm.str_x(Reg::X9, Reg::Sp, stack_off);
            }
        }
        self.asm.mov_rr(Reg::X0, Reg::X19);
        self.asm.mov_rr(Reg::X1, Reg::X20);
        for (idx, &val) in extra.iter().take(6).enumerate() {
            self.asm.mov_imm64(ARG_REGS[idx + 2], val);
        }
        self.asm.call_abs(addr);
    }

    #[inline]
    pub(super) fn call_helper_0(&mut self, addr: usize) {
        self.asm.mov_rr(Reg::X0, Reg::X19);
        self.asm.mov_rr(Reg::X1, Reg::X20);
        self.asm.call_abs(addr);
    }

    #[inline]
    pub(super) fn call_helper_1u32(&mut self, addr: usize, a: u32) {
        self.asm.mov_rr(Reg::X0, Reg::X19);
        self.asm.mov_rr(Reg::X1, Reg::X20);
        self.asm.mov_imm32(Reg::X2, a);
        self.asm.call_abs(addr);
    }

    #[inline]
    pub(super) fn call_helper_2u32(&mut self, addr: usize, a: u32, b: u32) {
        self.asm.mov_rr(Reg::X0, Reg::X19);
        self.asm.mov_rr(Reg::X1, Reg::X20);
        self.asm.mov_imm32(Reg::X2, a);
        self.asm.mov_imm32(Reg::X3, b);
        self.asm.call_abs(addr);
    }

    #[inline]
    pub(super) fn call_helper_3u32(&mut self, addr: usize, a: u32, b: u32, c: u32) {
        self.asm.mov_rr(Reg::X0, Reg::X19);
        self.asm.mov_rr(Reg::X1, Reg::X20);
        self.asm.mov_imm32(Reg::X2, a);
        self.asm.mov_imm32(Reg::X3, b);
        self.asm.mov_imm32(Reg::X4, c);
        self.asm.call_abs(addr);
    }

    /// Check `u8` helper return code in `w0`: if nonzero, branch to the block's cold
    /// catch landing pad (if covered by any `try` region) or directly to `epilogue_lbl`.
    #[inline]
    pub(super) fn check_rc(&mut self) {
        let target = self.catch_or_epilogue_label();
        self.asm.uxtb(Reg::X0, Reg::X0);
        self.asm.cmp_w_imm12(Reg::X0, 0);
        self.asm.b_cond(Cond::Ne, target);
    }

    /// Check `i32` helper return code in `w0` (used by `jit_static_get`/`jit_static_set`).
    fn check_i32_rc(&mut self) {
        if self.cur_block_has_handlers {
            let target = self.catch_or_epilogue_label();
            self.asm.cmp_w_imm12(Reg::X0, 0);
            self.asm.b_cond(Cond::Ne, target);
        } else {
            let ok_lbl = self.asm.new_label();
            self.asm.cmp_w_imm12(Reg::X0, 0);
            self.asm.b_cond(Cond::Eq, ok_lbl);
            self.asm.mov_imm32(Reg::X0, 1);
            self.asm.b(self.epilogue_lbl);
            self.asm.bind(ok_lbl);
        }
    }

    /// Check `u8` return code from a call site (`Call`, `VCall`, `CallIndirect`, `Builtin`,
    /// `CallNative`). If `w0 == JIT_STATUS_SUSPEND` (`2`), capture the direct suspend frame
    /// before returning; otherwise branch to the block's cold catch pad (or `epilogue_lbl`).
    fn check_call_site_rc(&mut self, dst: u32) {
        let ok_lbl = self.asm.new_label();
        let non_suspend_target = self.catch_or_epilogue_label();
        self.asm.uxtb(Reg::X0, Reg::X0);
        self.asm.cmp_w_imm12(Reg::X0, 0);
        self.asm.b_cond(Cond::Eq, ok_lbl);
        self.asm.cmp_w_imm12(Reg::X0, u16::from(JIT_STATUS_SUSPEND));
        self.asm.b_cond(Cond::Ne, non_suspend_target);
        self.call_helper_3u32(
            self.helpers.capture_direct_suspend,
            self.block_idx as u32,
            self.local_i as u32,
            dst,
        );
        self.asm.b(self.epilogue_lbl);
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
