//! Deduplicating `.rodata` constant pool and runtime-bound global slot emitter
//! for offline AOT `ObjectModule` compilation.

use std::collections::HashMap;

use cranelift_codegen::ir::{Function, GlobalValue};
use cranelift_module::{DataDescription, DataId, Linkage, Module as CraneliftModule};
use z42_rs::engine::layout::VmLayout;

/// Abstract `.rodata` / `.data` symbol supplier threaded into `TxCtx` during offline AOT compilation.
/// When `TxCtx::rodata` is `None` (online JIT), `TxCtx` emits direct `iconst` immediate pointers;
/// when `Some`, `TxCtx` emits relocatable `symbol_value` references with zero baked host addresses.
pub trait RodataEmitter {
    fn intern_bytes(&mut self, func: &mut Function, bytes: &[u8]) -> Result<GlobalValue, String>;
    fn intern_u16_slice(
        &mut self,
        func: &mut Function,
        slice: &[u16],
    ) -> Result<GlobalValue, String>;
    fn intern_u32_slice(
        &mut self,
        func: &mut Function,
        slice: &[u32],
    ) -> Result<GlobalValue, String>;
    fn kind_to_value_tag_gv(&mut self, func: &mut Function) -> GlobalValue;
    fn prim_kind_to_value_tag_gv(&mut self, func: &mut Function) -> GlobalValue;
    fn value_tag_to_kind_gv(&mut self, func: &mut Function) -> GlobalValue;
    fn satb_marking_slot_gv(&mut self, func: &mut Function) -> GlobalValue;
}

/// Persistent per-object-file constant pool owned across all functions compiled into one `.o`.
pub struct AotRodataPool {
    bytes_map: HashMap<Vec<u8>, DataId>,
    u16_map: HashMap<Vec<u16>, DataId>,
    u32_map: HashMap<Vec<u32>, DataId>,
    next_id: u32,
    pub kind_to_value_tag_data: DataId,
    pub prim_kind_to_value_tag_data: DataId,
    pub value_tag_to_kind_data: DataId,
    pub satb_marking_slot_data: DataId,
}

impl AotRodataPool {
    /// Initialize the shared `.rodata` tag-conversion tables and `.data` SATB marking pointer slot
    /// inside `module`.
    ///
    /// # Safety
    /// Non-null lookup-table pointers in `layout` (`kind_to_value_tag_ptr`, `prim_kind_to_value_tag_ptr`,
    /// `value_tag_to_kind_ptr`) must point to static 8-, 16-, and 32-byte lookup tables respectively.
    pub unsafe fn new<M: CraneliftModule>(
        module: &mut M,
        layout: &VmLayout,
    ) -> Result<Self, String> {
        let ptr_bytes = module.target_config().pointer_type().bytes() as usize;

        let kind_bytes: [u8; 8] = if layout.kind_to_value_tag_ptr.is_null() {
            [0; 8]
        } else {
            unsafe { *layout.kind_to_value_tag_ptr.cast::<[u8; 8]>() }
        };
        let prim_bytes: [u8; 16] = if layout.prim_kind_to_value_tag_ptr.is_null() {
            [0; 16]
        } else {
            unsafe { *layout.prim_kind_to_value_tag_ptr.cast::<[u8; 16]>() }
        };
        let vtag_bytes: [u8; 32] = if layout.value_tag_to_kind_ptr.is_null() {
            [0; 32]
        } else {
            unsafe { *layout.value_tag_to_kind_ptr.cast::<[u8; 32]>() }
        };

        let kind_to_value_tag_data =
            define_rodata(module, "__z42_aot_kind_to_tag", &kind_bytes, 1)?;
        let prim_kind_to_value_tag_data =
            define_rodata(module, "__z42_aot_prim_to_tag", &prim_bytes, 1)?;
        let value_tag_to_kind_data =
            define_rodata(module, "__z42_aot_tag_to_kind", &vtag_bytes, 1)?;

        let satb_marking_slot_data = module
            .declare_data("__z42_aot_satb_marking_ptr", Linkage::Local, true, false)
            .map_err(|e| format!("declare __z42_aot_satb_marking_ptr: {e}"))?;
        let mut desc = DataDescription::new();
        desc.define_zeroinit(ptr_bytes);
        desc.set_align(ptr_bytes as u64);
        module
            .define_data(satb_marking_slot_data, &desc)
            .map_err(|e| format!("define __z42_aot_satb_marking_ptr: {e}"))?;

        Ok(Self {
            bytes_map: HashMap::new(),
            u16_map: HashMap::new(),
            u32_map: HashMap::new(),
            next_id: 0,
            kind_to_value_tag_data,
            prim_kind_to_value_tag_data,
            value_tag_to_kind_data,
            satb_marking_slot_data,
        })
    }

    /// Intern a raw byte slice in `.rodata` (`align = 1`) and return its [`DataId`].
    pub fn intern_bytes_data<M: CraneliftModule>(
        &mut self,
        module: &mut M,
        bytes: &[u8],
    ) -> Result<DataId, String> {
        if let Some(&id) = self.bytes_map.get(bytes) {
            return Ok(id);
        }
        let sym = format!("__z42_aot_ro_b{}", self.next_id);
        self.next_id += 1;
        let id = define_rodata(module, &sym, bytes, 1)?;
        self.bytes_map.insert(bytes.to_vec(), id);
        Ok(id)
    }

    /// Pair `self` with `module` as a [`RodataEmitter`] for one `translate_function` invocation.
    pub fn bind<'a, M: CraneliftModule>(
        &'a mut self,
        module: &'a mut M,
    ) -> BoundRodataPool<'a, M> {
        BoundRodataPool { pool: self, module }
    }
}

pub struct BoundRodataPool<'a, M: CraneliftModule> {
    pool: &'a mut AotRodataPool,
    module: &'a mut M,
}

impl<M: CraneliftModule> RodataEmitter for BoundRodataPool<'_, M> {
    fn intern_bytes(&mut self, func: &mut Function, bytes: &[u8]) -> Result<GlobalValue, String> {
        let id = self.pool.intern_bytes_data(self.module, bytes)?;
        Ok(self.module.declare_data_in_func(id, func))
    }

    fn intern_u16_slice(
        &mut self,
        func: &mut Function,
        slice: &[u16],
    ) -> Result<GlobalValue, String> {
        if let Some(&id) = self.pool.u16_map.get(slice) {
            return Ok(self.module.declare_data_in_func(id, func));
        }
        let sym = format!("__z42_aot_ro_u16_{}", self.pool.next_id);
        self.pool.next_id += 1;
        let mut raw = Vec::with_capacity(slice.len() * 2);
        for &v in slice {
            raw.extend_from_slice(&v.to_le_bytes());
        }
        let id = define_rodata(self.module, &sym, &raw, 2)?;
        self.pool.u16_map.insert(slice.to_vec(), id);
        Ok(self.module.declare_data_in_func(id, func))
    }

    fn intern_u32_slice(
        &mut self,
        func: &mut Function,
        slice: &[u32],
    ) -> Result<GlobalValue, String> {
        if let Some(&id) = self.pool.u32_map.get(slice) {
            return Ok(self.module.declare_data_in_func(id, func));
        }
        let sym = format!("__z42_aot_ro_u32_{}", self.pool.next_id);
        self.pool.next_id += 1;
        let mut raw = Vec::with_capacity(slice.len() * 4);
        for &v in slice {
            raw.extend_from_slice(&v.to_le_bytes());
        }
        let id = define_rodata(self.module, &sym, &raw, 4)?;
        self.pool.u32_map.insert(slice.to_vec(), id);
        Ok(self.module.declare_data_in_func(id, func))
    }

    fn kind_to_value_tag_gv(&mut self, func: &mut Function) -> GlobalValue {
        self.module
            .declare_data_in_func(self.pool.kind_to_value_tag_data, func)
    }

    fn prim_kind_to_value_tag_gv(&mut self, func: &mut Function) -> GlobalValue {
        self.module
            .declare_data_in_func(self.pool.prim_kind_to_value_tag_data, func)
    }

    fn value_tag_to_kind_gv(&mut self, func: &mut Function) -> GlobalValue {
        self.module
            .declare_data_in_func(self.pool.value_tag_to_kind_data, func)
    }

    fn satb_marking_slot_gv(&mut self, func: &mut Function) -> GlobalValue {
        self.module
            .declare_data_in_func(self.pool.satb_marking_slot_data, func)
    }
}

fn define_rodata<M: CraneliftModule>(
    module: &mut M,
    sym: &str,
    bytes: &[u8],
    align: u64,
) -> Result<DataId, String> {
    let id = module
        .declare_data(sym, Linkage::Local, false, false)
        .map_err(|e| format!("declare {sym}: {e}"))?;
    let mut desc = DataDescription::new();
    let payload = if bytes.is_empty() {
        vec![0u8].into_boxed_slice()
    } else {
        bytes.to_vec().into_boxed_slice()
    };
    desc.define(payload);
    desc.set_align(align);
    module
        .define_data(id, &desc)
        .map_err(|e| format!("define {sym}: {e}"))?;
    Ok(id)
}
