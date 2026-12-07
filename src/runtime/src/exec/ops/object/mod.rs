//! 引擎无关的对象操作层（objops）：字段、数组、静态字段、值 struct 叶子的读写语义只在这里实现一次。
//!
//! interp 的 `exec_*` 与 JIT 的 `helpers/*` 都是薄适配层：从寄存器取 `&Value`、调这里、把结果写回寄存器，
//! 再把 [`OpError`] 映射到各自的异常通道（interp：`Ok(Some(exc))` / `Err`；JIT：pending 异常 + 返回 1）。
//! 对象与数组单元格的存储表示（字节布局、引用侧表、打包基元、写屏障）对引擎不可见。存储与插入屏障由 `object` 提供，本模块只适配 IL、类型解析与帧。
//!
//! 机制见 `docs/internals/src/runtime/interp-jit-semantics.md`「对象操作：objops」。

pub(crate) mod array;
pub(crate) mod array_bulk;
pub(crate) mod error;
pub(crate) mod field;
pub(crate) mod statics;
pub(crate) mod static_defaults;
pub(crate) mod struct_leaf;
pub(crate) mod union_field;
pub(crate) mod union_struct;

pub use array::{
    TypeParamElem, array_elem_for_activation, array_get, array_len, array_new, array_new_lit,
    array_set, check_elem_addr, class_type_param_array_args, method_type_param_array_args,
};
pub use error::{OpError, Throw};
pub use field::{check_field_addr, field_get, field_set};
pub use statics::{static_get, static_set};
pub use struct_leaf::{struct_field_get_val, struct_field_set_val, struct_value_eq};

#[cfg(all(test, z42_test_facade))]
#[path = "object_ops_tests.rs"]
mod object_ops_tests;

#[cfg(all(test, z42_test_facade))]
#[path = "write_barrier_tests.rs"]
mod write_barrier_tests;
