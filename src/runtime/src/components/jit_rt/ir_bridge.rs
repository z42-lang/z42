//! Borrow the VM linkage needed by the JIT client during compilation.
use core::{ffi::c_void, ptr};
use std::sync::atomic::{AtomicU8, AtomicU32, Ordering};
use crate::metadata::Function;
use crate::object::tokens::UNRESOLVED;
use super::lookup::{ForwardLookup, StrIntrinsic};
use z42_jit::client::lowering::{self, Linkage, LoweredFunction};
use z42_abi::jit_ir::JitDirectFieldReader;

fn method_token_at(
    func: &Function,
    bi: usize,
    ii: usize,
) -> Option<&std::sync::atomic::AtomicU32> {
    let r = func.resolved.get()?;
    let site = *r.site_index.get(bi)?.get(ii)?;
    r.method_tokens.get(site as usize)
}

#[cfg(test)]
pub(crate) fn method_id_at(func: &Function, bi: usize, ii: usize) -> u32 {
    method_token_at(func, bi, ii).map_or(UNRESOLVED, |a| a.load(Ordering::Relaxed))
}

fn fn_ref_token_at(
    func: &Function,
    bi: usize,
    ii: usize,
) -> Option<&std::sync::atomic::AtomicU32> {
    let r = func.resolved.get()?;
    let site = *r.site_index.get(bi)?.get(ii)?;
    r.fn_ref_tokens.get(site as usize)
}

fn vcall_ic_at(
    func: &Function,
    bi: usize,
    ii: usize,
) -> Option<&crate::metadata::dispatch::VCallIC> {
    let r = func.resolved.get()?;
    let site = *r.site_index.get(bi)?.get(ii)?;
    r.vcall_ic.get(site as usize)
}

fn field_ic_ptr_at(func: &Function, bi: usize, ii: usize) -> *const c_void {
    func.resolved
        .get()
        .and_then(|r| {
            let site = *r.site_index.get(bi)?.get(ii)?;
            r.field_ic.get(site as usize)
        })
        .map_or(ptr::null(), |ic| ptr::from_ref(ic).cast::<c_void>())
}

fn obj_new_site_ptr_at(func: &Function, bi: usize, ii: usize) -> *const c_void {
    func.resolved
        .get()
        .and_then(|r| {
            let site = *r.site_index.get(bi)?.get(ii)?;
            r.obj_new.get(site as usize)
        })
        .map_or(ptr::null(), |s| ptr::from_ref(s).cast::<c_void>())
}

fn static_field_id_at(func: &Function, bi: usize, ii: usize) -> u32 {
    func.resolved
        .get()
        .and_then(|r| {
            let site = *r.site_index.get(bi)?.get(ii)?;
            r.static_field_tokens.get(site as usize)
        })
        .map(|atom| atom.load(Ordering::Relaxed))
        .filter(|&id| id != UNRESOLVED)
        .unwrap_or(UNRESOLVED)
}

type Address = *const c_void;

struct LinkedBody<'a> {
    func: &'a Function,
    lookup: &'a dyn ForwardLookup,
}

pub(super) fn lower_function(
    func: &Function, max_reg: usize, lookup: &dyn ForwardLookup,
) -> anyhow::Result<LoweredFunction> {
    lowering::lower_function(max_reg, &LinkedBody { func, lookup })
}

impl Linkage for LinkedBody<'_> {
    fn body(&self) -> &z42_zpkg::Function { self.func }
    fn block_position(&self, label: &str) -> Option<usize> {
        crate::metadata::block_position(self.func, label)
    }
    fn method(&self, b: usize, i: usize) -> Option<&AtomicU32> { method_token_at(self.func, b, i) }
    fn function_ref(&self, b: usize, i: usize) -> Option<&AtomicU32> { fn_ref_token_at(self.func, b, i) }
    fn builtin(&self, b: usize, i: usize, name: &str) -> Option<u32> {
        self.func.resolved.get().and_then(|r| {
            let site = *r.site_index.get(b)?.get(i)?;
            r.builtin_tokens.get(site as usize).copied()
        }).filter(|&id| id != UNRESOLVED).or_else(|| self.lookup.builtins().id_of(name).map(|b| b.0))
    }
    fn virtual_cache(&self, b: usize, i: usize) -> (Address, Address) {
        let Some(ic) = vcall_ic_at(self.func, b, i) else { return (ptr::null(), ptr::null()) };
        let reader = if ic.is_template_site() { ptr::null() } else { ptr::from_ref(&ic.field_reader).cast() };
        (ptr::from_ref(ic).cast(), reader)
    }
    fn field_cache(&self, b: usize, i: usize) -> Address { field_ic_ptr_at(self.func, b, i) }
    fn allocation_site(&self, b: usize, i: usize) -> Address { obj_new_site_ptr_at(self.func, b, i) }
    fn static_field(&self, b: usize, i: usize) -> u32 { static_field_id_at(self.func, b, i) }
    fn array_type(&self, b: usize, i: usize) -> Address { self.func.array_type(b, i).as_raw().cast() }
    fn erased(&self, dst: u32) -> bool { self.func.array_get_erased(dst) }
    fn object_args(&self, b: usize, i: usize) -> Address { self.func.object_args(b, i).as_raw().cast() }
    fn type_key(&self, b: usize, i: usize) -> Address { ptr::from_ref(self.func.type_key(b, i)).cast() }
    fn struct_site(&self, b: usize, i: usize) -> Address { ptr::from_ref(self.func.struct_type_site(b, i)).cast() }
    fn catch_key(&self, index: usize) -> Address { ptr::from_ref(self.func.catch_key(index)).cast() }
    fn barrier_bytes(&self) -> Option<(*const AtomicU8, *const AtomicU8)> { self.lookup.barrier_bytes() }
    fn static_cell(&self, id: u32) -> Option<(Address, *const AtomicU32)> {
        self.lookup.static_cell(id).map(|(cell, epoch)| (cell.cast(), epoch))
    }
    fn direct_field_reader(&self, id: u32) -> Option<JitDirectFieldReader> {
        self.lookup.direct_field_reader(id).map(|r| JitDirectFieldReader {
            entry: r.entry.cast(), ready: r.ready.cast(), epoch: r.epoch.cast(), ambiguous: r.ambiguous.cast(),
        })
    }
    fn forward_of_id(&self, id: u32) -> Option<u32> { self.lookup.forward_of_id(id) }
    fn forward_of_name(&self, name: &str) -> Option<u32> { self.lookup.forward_of_name(name) }
    fn string_builtin(&self, id: u32) -> Option<StrIntrinsic> {
        super::lookup::string_builtin(id, self.lookup.builtins())
    }
}
