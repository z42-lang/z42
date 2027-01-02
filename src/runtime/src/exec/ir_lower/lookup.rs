//! Read-only linkage facts used while lowering a function for optimizing codegen.
//! Queries neither load packages nor execute type initializers.

use crate::exec::forward::{builtin_forward, chained_forward};
use crate::metadata::statics::StaticCell;
use crate::metadata::{Function, Module};
use crate::object::tokens::FnId;
use crate::vm::VmContext;

/// A string builtin eligible for inline codegen at a call site.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum StrIntrinsic {
    /// `__str_length` — `string.Length` (receiver only).
    Length,
    /// `__str_char_at` — `string.CharAt(i)` and the indexer `s[i]` (receiver + index).
    CharAt,
    /// `__str_byte_length` — `string.ByteLength` (receiver only, valid for all UTF-8).
    ByteLength,
    /// `__str_index_of` — `string.IndexOf(string)` (receiver + needle).
    IndexOf,
    /// `__str_byte_at` — `string.ByteAt(i)` (receiver + byte index, valid for all UTF-8).
    ByteAt,
    /// `__str_from_utf8` — `String.FromUtf8(byte[], int, int)` (static 3-arg factory).
    FromUtf8,
}

impl StrIntrinsic {
    pub(crate) fn of_builtin(
        id: u32,
        builtins: &crate::metadata::builtin_catalog::BuiltinCatalog,
    ) -> Option<Self> {
        let is = |name| builtins.id_of(name).is_some_and(|b| b.0 == id);
        if is("__str_length") {
            Some(Self::Length)
        } else if is("__str_char_at") {
            Some(Self::CharAt)
        } else if is("__str_byte_length") {
            Some(Self::ByteLength)
        } else if is("__str_index_of") {
            Some(Self::IndexOf)
        } else if is("__str_byte_at") {
            Some(Self::ByteAt)
        } else if is("__str_from_utf8") {
            Some(Self::FromUtf8)
        } else {
            None
        }
    }

    pub(crate) fn argc(self) -> usize {
        match self {
            Self::Length | Self::ByteLength => 1,
            Self::CharAt | Self::IndexOf | Self::ByteAt => 2,
            Self::FromUtf8 => 3,
        }
    }
}

/// Stable VM linkage addresses used by a caller's native direct field-reader guard.
pub(crate) struct DirectFieldReader {
    pub entry: *const crate::metadata::dispatch::FieldIcEntry,
    pub ready: *const std::sync::atomic::AtomicU32,
    pub epoch: *const std::sync::atomic::AtomicU32,
    pub ambiguous: *const std::sync::atomic::AtomicBool,
}

pub(crate) trait ForwardLookup {
    fn direct_field_reader(&self, _id: u32) -> Option<DirectFieldReader> {
        None
    }

    fn builtins(&self) -> &crate::metadata::builtin_catalog::BuiltinCatalog;

    fn barrier_bytes(
        &self,
    ) -> Option<(
        *const std::sync::atomic::AtomicU8,
        *const std::sync::atomic::AtomicU8,
    )> {
        None
    }

    fn static_cell(
        &self,
        _id: u32,
    ) -> Option<(*const StaticCell, *const std::sync::atomic::AtomicU32)> {
        None
    }

    fn forward_of_id(&self, id: u32) -> Option<u32>;
    fn forward_of_name(&self, name: &str) -> Option<u32>;

    fn guarded_exclude(&self, _id: u32, _name: &str) -> u8 {
        0
    }
}

/// Lock-free lookup of a `Function` by `FnId` relative to `module`.
#[inline]
pub(crate) fn fn_of<'a>(vm: &'a VmContext, module: &'a Module, id: usize) -> Option<&'a Function> {
    if let Some(f) = module.functions.get(id) {
        return Some(f);
    }
    let funcs = &vm.core().runtime().funcs;
    if !funcs.is_entry(module) {
        return None;
    }
    funcs.get(FnId(u32::try_from(id).ok()?))
}

/// Lock-free lookup of a `Function`'s `FnId` relative to `module`.
#[inline]
pub(crate) fn id_of_func(vm: &VmContext, module: &Module, f: &Function) -> Option<usize> {
    let fns = &module.functions;
    let base = fns.as_ptr();
    let p = f as *const Function;
    if p >= base && p < base.wrapping_add(fns.len()) {
        // SAFETY: `p` lies inside `fns`.
        return Some(unsafe { p.offset_from(base) } as usize);
    }
    let id = f.id.get()?.0 as usize;
    std::ptr::eq(fn_of(vm, module, id)?, f).then_some(id)
}

/// Engine-neutral read-only compile-time linkage view of the VM for one function lowering.
pub(crate) struct CompileLookup<'a> {
    pub(crate) vm: &'a VmContext,
    pub(crate) module: &'a Module,
}

impl CompileLookup<'_> {
    fn barrier_free_forward(&self, func: &Function) -> Option<u32> {
        if !self.vm.initialization().callee_owner_init_free(&func.name) {
            return None;
        }
        builtin_forward(func, self.vm.core().runtime().builtins).or_else(|| {
            chained_forward(func, |name| {
                self.probe_fn(name, |f| builtin_forward(f, self.vm.core().runtime().builtins))
            })
        })
    }

    fn probe_fn<R>(&self, name: &str, f: impl FnOnce(&Function) -> Option<R>) -> Option<R> {
        if let Some((_, func)) = self.module.function_row(name) {
            return f(func);
        }
        let func = self.vm.loader().probe_loaded_function(name)?;
        f(&func)
    }
}

impl ForwardLookup for CompileLookup<'_> {
    fn direct_field_reader(&self, id: u32) -> Option<DirectFieldReader> {
        let func = fn_of(self.vm, self.module, id as usize)?;
        let entry = crate::exec::forward::direct_reader_site(func)?;
        Some(DirectFieldReader {
            entry,
            ready: &func.call_init_ready,
            epoch: self.vm.core().runtime().cctors.barrier_epoch_ptr(),
            ambiguous: self.vm.funcs().symbol_ambiguity_ptr(),
        })
    }

    fn builtins(&self) -> &crate::metadata::builtin_catalog::BuiltinCatalog {
        self.vm.core().runtime().builtins
    }

    fn forward_of_id(&self, id: u32) -> Option<u32> {
        self.barrier_free_forward(fn_of(self.vm, self.module, id as usize)?)
    }

    fn forward_of_name(&self, name: &str) -> Option<u32> {
        self.probe_fn(name, |f| self.barrier_free_forward(f))
    }

    fn guarded_exclude(&self, id: u32, name: &str) -> u8 {
        if id != crate::object::tokens::UNRESOLVED {
            if let Some(f) = fn_of(self.vm, self.module, id as usize) {
                return super::guarded_filter::callee_guarded_exclude(f);
            }
        }
        self.probe_fn(name, |f| Some(super::guarded_filter::callee_guarded_exclude(f)))
            .unwrap_or(0)
    }

    fn barrier_bytes(
        &self,
    ) -> Option<(
        *const std::sync::atomic::AtomicU8,
        *const std::sync::atomic::AtomicU8,
    )> {
        self.vm.heap().jit_barrier_bytes()
    }

    fn static_cell(
        &self,
        id: u32,
    ) -> Option<(*const StaticCell, *const std::sync::atomic::AtomicU32)> {
        self.vm.statics().jit_cell(id)
    }
}

pub(super) const INLINE_LAYOUT_SUPPORTED: bool =
    cfg!(any(target_pointer_width = "64", all(target_pointer_width = "32", target_endian = "little")));

#[inline]
fn idx_int_ok(func: &Function, reg: u32) -> bool {
    matches!(
        func.reg_types.get(reg as usize).copied(),
        Some(crate::zpkg::IrType::I64 | crate::zpkg::IrType::I32)
    )
}

#[inline]
fn to_jit_str_intrinsic(k: StrIntrinsic) -> z42_rs::engine::ir::IrStrIntrinsic {
    use z42_rs::engine::ir::IrStrIntrinsic;
    match k {
        StrIntrinsic::Length => IrStrIntrinsic::Length,
        StrIntrinsic::CharAt => IrStrIntrinsic::CharAt,
        StrIntrinsic::ByteLength => IrStrIntrinsic::ByteLength,
        StrIntrinsic::IndexOf => IrStrIntrinsic::IndexOf,
        StrIntrinsic::ByteAt => IrStrIntrinsic::ByteAt,
        StrIntrinsic::FromUtf8 => IrStrIntrinsic::FromUtf8,
    }
}

pub(super) fn str_intrinsic_of_call(
    func: &Function,
    callees: &dyn ForwardLookup,
    mid: u32,
    insn: &crate::zpkg::CallInsn,
) -> z42_rs::engine::ir::IrStrIntrinsic {
    use z42_rs::engine::ir::IrStrIntrinsic;
    if !INLINE_LAYOUT_SUPPORTED || !insn.method_type_args.is_empty() {
        return IrStrIntrinsic::None;
    }
    let fwd = if mid != crate::object::tokens::UNRESOLVED {
        callees.forward_of_id(mid)
    } else {
        callees.forward_of_name(&insn.func)
    };
    let Some(fwd) = fwd else {
        return IrStrIntrinsic::None;
    };
    let Some(k) = StrIntrinsic::of_builtin(fwd, callees.builtins()) else {
        return IrStrIntrinsic::None;
    };
    let operands_ok = insn.args.len() == k.argc()
        && (k != StrIntrinsic::CharAt || idx_int_ok(func, insn.args[1]))
        && (k != StrIntrinsic::FromUtf8
            || (idx_int_ok(func, insn.args[1]) && idx_int_ok(func, insn.args[2])));
    if operands_ok {
        to_jit_str_intrinsic(k)
    } else {
        IrStrIntrinsic::None
    }
}

pub(super) fn str_intrinsic_of_vcall(
    func: &Function,
    callees: &dyn ForwardLookup,
    insn: &crate::zpkg::VCallInsn,
) -> z42_rs::engine::ir::IrStrIntrinsic {
    use z42_rs::engine::ir::IrStrIntrinsic;
    if !INLINE_LAYOUT_SUPPORTED
        || !insn.method_type_args.is_empty()
        || func.reg_types.get(insn.obj as usize).copied() != Some(crate::zpkg::IrType::Str)
    {
        return IrStrIntrinsic::None;
    }
    let target = format!(
        "{}.{}",
        crate::zpkg::index::well_known_names::STD_STRING,
        insn.method
    );
    let Some(fwd) = callees.forward_of_name(&target) else {
        return IrStrIntrinsic::None;
    };
    let Some(k) = StrIntrinsic::of_builtin(fwd, callees.builtins()) else {
        return IrStrIntrinsic::None;
    };
    let ok = k != StrIntrinsic::FromUtf8
        && insn.args.len() + 1 == k.argc()
        && (k != StrIntrinsic::CharAt || insn.args.first().is_none_or(|&i| idx_int_ok(func, i)));
    if ok {
        to_jit_str_intrinsic(k)
    } else {
        IrStrIntrinsic::None
    }
}
