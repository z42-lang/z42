// 各子模块都自带 `pub mod typed`（typed-builtin 惯例）：glob 再导出必然同名，
// 消费方一律走完整路径（如 `reflection::accessors::typed`），不在此消歧。
#![allow(ambiguous_glob_reexports)]
//! Reflection builtins — read-only type introspection backing `Std.Type` and
//! `Std.Reflection.{FieldInfo,MethodInfo,ParameterInfo}` (add-reflection-mvp).
//!
//!
//! Design (see 变更 add-reflection-mvp/design.md):
//!   - `Std.Type` objects carry a stable declaration handle. Published identities
//!     resolve through their owning TypeTable on each metadata query; isolated
//!     declarations retain their own metadata owner.
//!   - Member/Type objects are populated EAGERLY: each builtin allocates the
//!     real z42 class (`Std.Reflection.FieldInfo`, …) via `try_lookup_type` and
//!     fills slots by name through `field_index`.
//!   - All builtins take the reflected object as `args[0]` and are LENIENT:
//!     a synthetic Type (primitive/array, no handle) yields empty arrays / null,
//!     never `bail!` (mirrors C# returning empty results).
//!   - Method signatures (params/return/static) are read on demand from the
//!     method's `Function` via `ctx.try_lookup_function` — no persisted
//!     per-type method table, no wire-format change.
//! Split into concern submodules (refactor-reflection-split): the single
//! `reflection.rs` (2840 lines) exceeded the 500-line hard cap. mod.rs is a
//! thin hub — imports + shared consts + a private re-glob of each concern
//! module (so siblings see each other via `use super::*`) + `pub use` to keep
//! the public API (`reflection::builtin_*` / `make_type_*` / `read_obj_slot`).
//!

use crate::exec::builtin_abi::BuiltinError;
use crate::exec::{self, call::args::CallArgs};
use crate::exec::outcome::ExecOutcome;
use crate::metadata::{reflection::MemberKey, Function, Module};
use crate::object::{
    identity::AssemblyId, MethodDeclarationKey, MethodProjectionKey, NativeData,
    ReflectedTypeKey, TypeDesc, Value,
};
use crate::zpkg::index::well_known_names;
use crate::vm::VmContext;
use anyhow::{bail, Result};
use std::collections::{HashSet, VecDeque};
use std::sync::Arc;

const STD_OBJECT: &str = "Std.Object";
const STD_REFLECTION_FIELDINFO: &str = "Std.Reflection.FieldInfo";
const STD_REFLECTION_METHODINFO: &str = "Std.Reflection.MethodInfo";
const STD_REFLECTION_CONSTRUCTORINFO: &str = "Std.Reflection.ConstructorInfo";
const STD_REFLECTION_PARAMINFO: &str = "Std.Reflection.ParameterInfo";
const STD_REFLECTION_PROPERTYINFO: &str = "Std.Reflection.PropertyInfo";

mod type_object;
mod member_types;
pub(crate) mod enums;
pub(crate) mod type_query;
pub(crate) mod fields;
pub(crate) mod methods;
pub(crate) mod properties;
pub(crate) mod attributes;
pub(crate) mod generics;
pub(crate) mod methodof;
pub(crate) mod invoke;
// accept-boxed-struct-field-get: `field_get` 的 BoxedStruct 臂复用 `boxed_struct_field_get`
// （按名取装箱 struct 的叶子）⇒ 模块对 crate 内可见，函数仍是 `pub(crate)`。
pub(crate) mod accessors;
pub(crate) mod module_load;

pub use self::type_object::*;
use self::member_types::*;
pub use self::fields::*;
pub use self::attributes::*;
pub use self::methods::*;
pub use self::properties::*;
pub use self::generics::*;
pub use self::enums::*;
pub use self::type_query::*;
pub use self::invoke::*;
pub use self::accessors::*;
pub use self::module_load::*;
pub use self::methodof::*;

#[cfg(test)]
#[path = "reflection_tests.rs"]
mod reflection_tests;

#[cfg(test)]
mod reflection_cache_tests;

mod static_value;
pub use static_value::member_names_of_static_value;
pub(crate) use static_value::typed as static_value_builtins;
