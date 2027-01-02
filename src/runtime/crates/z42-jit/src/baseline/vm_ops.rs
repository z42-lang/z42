//! Architecture-independent helper-backed VM instruction dispatch for Tier 0 baseline JIT.
//!
//! Both the x86_64 and AArch64 Tier 0 emitters implement [`BaselineVmBackend`] and share
//! [`emit_vm_insn`], eliminating duplicate opcode-to-helper marshaling across architectures.

use z42_rs::engine::ir::{AbiStr, IrAuxSite, IrCallSite, IrInsn, IrVCallSite};

use super::BaselineHelpers;

/// Minimal backend contract required by [`emit_vm_insn`] to emit C helper calls and
/// status checks for any target architecture.
pub(super) trait BaselineVmBackend {
    fn func_name(&self) -> &str;
    fn call_sites(&self) -> &[IrCallSite];
    fn vcall_sites(&self) -> &[IrVCallSite];
    fn aux_sites(&self) -> &[IrAuxSite];
    fn strs(&self) -> &[AbiStr];
    fn helpers(&self) -> &BaselineHelpers;
    fn current_linear_offset(&self) -> u32;

    fn call_frame_helper(&mut self, addr: usize, extra: &[u64]);
    fn call_helper_2u32(&mut self, addr: usize, a: u32, b: u32);
    fn call_helper_3u32(&mut self, addr: usize, a: u32, b: u32, c: u32);

    fn check_rc(&mut self);
    fn check_i32_rc(&mut self);
    fn check_call_site_rc(&mut self, dst: u32);
}

/// Emit a helper-backed VM instruction (`Call`, `Builtin`, `CallNative`, closures, arrays,
/// objects, fields, virtual calls, type checks, statics, structs, generics, pointers).
pub(super) fn emit_vm_insn<B: BaselineVmBackend>(b: &mut B, insn: &IrInsn) -> Result<(), String> {
    match *insn {
        // ── Calls, Builtins, Native, Closures ─────────────────────────────
        IrInsn::Call { dst, site } => {
            let cs = *b
                .call_sites()
                .get(site as usize)
                .ok_or_else(|| format!("Tier0: invalid Call site {site}"))?;
            if cs.mta.len == 0 {
                let addr = b.helpers().call;
                b.call_frame_helper(
                    addr,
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
                let addr = b.helpers().call_mta;
                b.call_frame_helper(
                    addr,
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
            b.check_call_site_rc(dst);
            Ok(())
        }
        IrInsn::Builtin { dst, site } => {
            let IrAuxSite::Builtin {
                name,
                args,
                builtin_id,
            } = *b
                .aux_sites()
                .get(site as usize)
                .ok_or_else(|| format!("Tier0: invalid Builtin site {site}"))?
            else {
                return Err(format!("Tier0: malformed Builtin site {site}"));
            };
            let addr = b.helpers().builtin;
            b.call_frame_helper(
                addr,
                &[
                    u64::from(dst),
                    u64::from(builtin_id),
                    name.ptr as u64,
                    name.len as u64,
                    args.ptr as u64,
                    args.len as u64,
                ],
            );
            b.check_call_site_rc(dst);
            Ok(())
        }
        IrInsn::CallNative { dst, site } => {
            let IrAuxSite::CallNative {
                module,
                symbol,
                args,
                linear_offset,
                ..
            } = *b
                .aux_sites()
                .get(site as usize)
                .ok_or_else(|| format!("Tier0: invalid CallNative site {site}"))?
            else {
                return Err(format!("Tier0: malformed CallNative site {site}"));
            };
            let addr = b.helpers().native_module;
            b.call_frame_helper(
                addr,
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
            b.check_call_site_rc(dst);
            Ok(())
        }
        IrInsn::LoadFn { dst, site } => {
            let IrAuxSite::LoadFn {
                func,
                token_ptr,
                ..
            } = *b
                .aux_sites()
                .get(site as usize)
                .ok_or_else(|| format!("Tier0: invalid LoadFn site {site}"))?
            else {
                return Err(format!("Tier0: malformed LoadFn site {site}"));
            };
            let addr = b.helpers().load_fn;
            b.call_frame_helper(
                addr,
                &[
                    u64::from(dst),
                    func.ptr as u64,
                    func.len as u64,
                    token_ptr as u64,
                ],
            );
            b.check_rc();
            Ok(())
        }
        IrInsn::MkClos { dst, site } => {
            let IrAuxSite::MkClos {
                baked_id,
                fn_name,
                token_ptr,
                captures,
            } = *b
                .aux_sites()
                .get(site as usize)
                .ok_or_else(|| format!("Tier0: invalid MkClos site {site}"))?
            else {
                return Err(format!("Tier0: malformed MkClos site {site}"));
            };
            let addr = b.helpers().mk_clos;
            b.call_frame_helper(
                addr,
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
            b.check_rc();
            Ok(())
        }
        IrInsn::CallIndirect { dst, callee, site } => {
            let IrAuxSite::CallIndirect {
                args,
                linear_offset,
            } = *b
                .aux_sites()
                .get(site as usize)
                .ok_or_else(|| format!("Tier0: invalid CallIndirect site {site}"))?
            else {
                return Err(format!("Tier0: malformed CallIndirect site {site}"));
            };
            let addr = b.helpers().call_indirect;
            b.call_frame_helper(
                addr,
                &[
                    u64::from(dst),
                    u64::from(callee),
                    args.ptr as u64,
                    args.len as u64,
                    u64::from(linear_offset),
                ],
            );
            b.check_call_site_rc(dst);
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
            } = *b
                .aux_sites()
                .get(site as usize)
                .ok_or_else(|| format!("Tier0: invalid ArrayNew site {site}"))?
            else {
                return Err(format!("Tier0: malformed ArrayNew site {site}"));
            };
            let (owner_ptr, owner_len) = if type_param_kind == 2 && type_param_index >= 0 {
                let s = owner_type(b.func_name()).unwrap_or("");
                (s.as_ptr() as u64, s.len() as u64)
            } else {
                ("".as_ptr() as u64, 0u64)
            };
            let addr = b.helpers().array_new;
            b.call_frame_helper(
                addr,
                &[
                    u64::from(dst),
                    u64::from(size),
                    u64::from(elem_tag),
                    array_type_raw as u64,
                    (type_param_index as u32) as u64,
                    u64::from(type_param_kind),
                    owner_ptr,
                    owner_len,
                ],
            );
            b.check_rc();
            Ok(())
        }
        IrInsn::ArrayNewLit { dst, site } => {
            let IrAuxSite::ArrayNewLit {
                elems,
                array_type_raw,
                ..
            } = *b
                .aux_sites()
                .get(site as usize)
                .ok_or_else(|| format!("Tier0: invalid ArrayNewLit site {site}"))?
            else {
                return Err(format!("Tier0: malformed ArrayNewLit site {site}"));
            };
            let addr = b.helpers().array_new_lit;
            b.call_frame_helper(
                addr,
                &[
                    u64::from(dst),
                    elems.ptr as u64,
                    elems.len as u64,
                    array_type_raw as u64,
                ],
            );
            b.check_rc();
            Ok(())
        }
        IrInsn::ArrayGet {
            dst,
            arr,
            idx,
            erased,
        } => {
            let addr = b.helpers().array_get;
            b.call_frame_helper(
                addr,
                &[
                    u64::from(dst),
                    u64::from(arr),
                    u64::from(idx),
                    u64::from(erased),
                ],
            );
            b.check_rc();
            Ok(())
        }
        IrInsn::ArraySet { arr, idx, val } => {
            let addr = b.helpers().array_set;
            b.call_helper_3u32(addr, arr, idx, val);
            b.check_rc();
            Ok(())
        }
        IrInsn::ArrayLen { dst, arr } => {
            let addr = b.helpers().array_len;
            b.call_helper_2u32(addr, dst, arr);
            b.check_rc();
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
            } = *b
                .aux_sites()
                .get(site as usize)
                .ok_or_else(|| format!("Tier0: invalid ObjNew site {site}"))?
            else {
                return Err(format!("Tier0: malformed ObjNew site {site}"));
            };
            let addr = b.helpers().obj_new;
            b.call_frame_helper(
                addr,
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
            b.check_rc();
            Ok(())
        }
        IrInsn::Typeof { dst, site } => {
            let IrAuxSite::Typeof {
                type_name,
                type_args,
            } = *b
                .aux_sites()
                .get(site as usize)
                .ok_or_else(|| format!("Tier0: invalid Typeof site {site}"))?
            else {
                return Err(format!("Tier0: malformed Typeof site {site}"));
            };
            let addr = b.helpers().typeof_op;
            b.call_frame_helper(
                addr,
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
            let name = *b
                .strs()
                .get(name_idx as usize)
                .ok_or_else(|| format!("Tier0: invalid FieldGet name_idx {name_idx}"))?;
            let addr = b.helpers().field_get;
            b.call_frame_helper(
                addr,
                &[
                    u64::from(dst),
                    u64::from(obj),
                    name.ptr as u64,
                    name.len as u64,
                    ic_ptr as u64,
                ],
            );
            b.check_rc();
            Ok(())
        }
        IrInsn::FieldSet {
            obj,
            val,
            ic_ptr,
            name_idx,
        } => {
            let name = *b
                .strs()
                .get(name_idx as usize)
                .ok_or_else(|| format!("Tier0: invalid FieldSet name_idx {name_idx}"))?;
            let addr = b.helpers().field_set;
            b.call_frame_helper(
                addr,
                &[
                    u64::from(obj),
                    name.ptr as u64,
                    name.len as u64,
                    u64::from(val),
                    ic_ptr as u64,
                ],
            );
            b.check_rc();
            Ok(())
        }
        IrInsn::VCall { dst, obj, site } => {
            let vs = *b
                .vcall_sites()
                .get(site as usize)
                .ok_or_else(|| format!("Tier0: invalid VCall site {site}"))?;
            if vs.mta.len == 0 {
                let addr = b.helpers().vcall;
                b.call_frame_helper(
                    addr,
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
                let addr = b.helpers().vcall_mta;
                b.call_frame_helper(
                    addr,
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
            b.check_call_site_rc(dst);
            Ok(())
        }
        IrInsn::IsInstance { dst, obj, site } => {
            let IrAuxSite::TypeCheck {
                class_name,
                type_key_ptr,
            } = *b
                .aux_sites()
                .get(site as usize)
                .ok_or_else(|| format!("Tier0: invalid IsInstance site {site}"))?
            else {
                return Err(format!("Tier0: malformed IsInstance site {site}"));
            };
            let addr = b.helpers().is_instance;
            b.call_frame_helper(
                addr,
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
            } = *b
                .aux_sites()
                .get(site as usize)
                .ok_or_else(|| format!("Tier0: invalid AsCast site {site}"))?
            else {
                return Err(format!("Tier0: malformed AsCast site {site}"));
            };
            let addr = b.helpers().as_cast;
            b.call_frame_helper(
                addr,
                &[
                    u64::from(dst),
                    u64::from(obj),
                    class_name.ptr as u64,
                    class_name.len as u64,
                    type_key_ptr as u64,
                ],
            );
            b.check_rc();
            Ok(())
        }
        IrInsn::StaticGet { dst, site, .. } => {
            let IrAuxSite::StaticField {
                field, field_id, ..
            } = *b
                .aux_sites()
                .get(site as usize)
                .ok_or_else(|| format!("Tier0: invalid StaticGet site {site}"))?
            else {
                return Err(format!("Tier0: malformed StaticGet site {site}"));
            };
            let addr = b.helpers().static_get;
            b.call_frame_helper(
                addr,
                &[
                    u64::from(dst),
                    u64::from(field_id),
                    field.ptr as u64,
                    field.len as u64,
                ],
            );
            b.check_i32_rc();
            Ok(())
        }
        IrInsn::StaticSet { val, site, .. } => {
            let IrAuxSite::StaticField {
                field, field_id, ..
            } = *b
                .aux_sites()
                .get(site as usize)
                .ok_or_else(|| format!("Tier0: invalid StaticSet site {site}"))?
            else {
                return Err(format!("Tier0: malformed StaticSet site {site}"));
            };
            let addr = b.helpers().static_set;
            b.call_frame_helper(
                addr,
                &[
                    u64::from(field_id),
                    u64::from(val),
                    field.ptr as u64,
                    field.len as u64,
                ],
            );
            b.check_i32_rc();
            Ok(())
        }

        // ── Structs, Generics, Pointers ───────────────────────────────────
        IrInsn::StructAlloc { dst, site } => {
            let IrAuxSite::StructAlloc {
                type_name,
                size,
                site_ptr,
            } = *b
                .aux_sites()
                .get(site as usize)
                .ok_or_else(|| format!("Tier0: invalid StructAlloc site {site}"))?
            else {
                return Err(format!("Tier0: malformed StructAlloc site {site}"));
            };
            let addr = b.helpers().struct_alloc;
            b.call_frame_helper(
                addr,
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
            let addr = b.helpers().struct_copy;
            b.call_helper_3u32(addr, dst, src, size);
            b.check_rc();
            Ok(())
        }
        IrInsn::StructCopyDynamic { dst, src } => {
            let addr = b.helpers().struct_copy_dynamic;
            b.call_helper_2u32(addr, dst, src);
            b.check_rc();
            Ok(())
        }
        IrInsn::StructFieldGetPrim { dst, base, site } => {
            let IrAuxSite::StructFieldPrim {
                root_type,
                path,
                cache_ptr,
                kind,
            } = *b
                .aux_sites()
                .get(site as usize)
                .ok_or_else(|| format!("Tier0: invalid StructFieldGetPrim site {site}"))?
            else {
                return Err(format!("Tier0: malformed StructFieldGetPrim site {site}"));
            };
            let addr = b.helpers().struct_field_get_prim;
            b.call_frame_helper(
                addr,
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
            b.check_rc();
            Ok(())
        }
        IrInsn::StructFieldSetPrim { base, val, site } => {
            let IrAuxSite::StructFieldPrim {
                root_type,
                path,
                cache_ptr,
                kind,
            } = *b
                .aux_sites()
                .get(site as usize)
                .ok_or_else(|| format!("Tier0: invalid StructFieldSetPrim site {site}"))?
            else {
                return Err(format!("Tier0: malformed StructFieldSetPrim site {site}"));
            };
            let addr = b.helpers().struct_field_set_prim;
            b.call_frame_helper(
                addr,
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
            b.check_rc();
            Ok(())
        }
        IrInsn::DefaultOf { dst, param_index } => {
            let addr = b.helpers().default_of;
            b.call_helper_2u32(addr, dst, u32::from(param_index));
            b.check_rc();
            Ok(())
        }
        IrInsn::MethodTypeArg { dst, param_index } => {
            let addr = b.helpers().method_type_arg;
            b.call_helper_2u32(addr, dst, u32::from(param_index));
            Ok(())
        }
        IrInsn::LoadMethodWitness { dst, slot } => {
            let addr = b.helpers().load_method_witness;
            b.call_helper_2u32(addr, dst, u32::from(slot));
            b.check_rc();
            Ok(())
        }
        IrInsn::MethodStructAlloc { dst, param_index } => {
            let addr = b.helpers().method_struct_alloc;
            b.call_helper_2u32(addr, dst, u32::from(param_index));
            b.check_rc();
            Ok(())
        }
        IrInsn::MethodDefault { dst, param_index } => {
            let addr = b.helpers().method_default;
            b.call_helper_2u32(addr, dst, u32::from(param_index));
            Ok(())
        }
        IrInsn::LoadLocalAddr { dst, slot } => {
            let addr = b.helpers().load_local_addr;
            b.call_helper_2u32(addr, dst, slot);
            b.check_rc();
            Ok(())
        }
        IrInsn::LoadElemAddr { dst, arr, idx } => {
            let off = b.current_linear_offset();
            let addr = b.helpers().load_elem_addr;
            b.call_frame_helper(
                addr,
                &[
                    u64::from(dst),
                    u64::from(arr),
                    u64::from(idx),
                    u64::from(off),
                ],
            );
            b.check_rc();
            Ok(())
        }
        IrInsn::LoadFieldAddr { dst, obj, name_idx } => {
            let name = *b
                .strs()
                .get(name_idx as usize)
                .ok_or_else(|| format!("Tier0: invalid LoadFieldAddr name_idx {name_idx}"))?;
            let off = b.current_linear_offset();
            let addr = b.helpers().load_field_addr;
            b.call_frame_helper(
                addr,
                &[
                    u64::from(dst),
                    u64::from(obj),
                    name.ptr as u64,
                    name.len as u64,
                    u64::from(off),
                ],
            );
            b.check_rc();
            Ok(())
        }
        IrInsn::PinPtr { dst, src } => {
            let off = b.current_linear_offset();
            let addr = b.helpers().pin_ptr;
            b.call_helper_3u32(addr, dst, src, off);
            b.check_rc();
            Ok(())
        }
        IrInsn::UnpinPtr { view } => {
            let off = b.current_linear_offset();
            let addr = b.helpers().unpin_ptr;
            b.call_helper_2u32(addr, view, off);
            b.check_rc();
            Ok(())
        }
        _ => Err(format!("Tier0: unsupported opcode in `{}`", b.func_name())),
    }
}

/// Extract owning type name from a method name like `Foo.bar` (matches `translate::owner_type`).
fn owner_type(func_name: &str) -> Option<&str> {
    let dot = func_name.rfind('.')?;
    (dot > 0).then_some(&func_name[..dot])
}
