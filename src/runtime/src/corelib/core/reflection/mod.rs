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
//! Rust callers use the operations exported here. The core provider registers
//! the reflection builtins through a single, ordered descriptor slice.

use crate::exec::builtin_abi::{self as abi, BuiltinError};
use crate::exec::{self, args::CallArgs};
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

mod accessors;
mod attributes;
mod enums;
mod fields;
mod generics;
mod invoke;
mod member_types;
mod methodof;
mod methods;
mod module_load;
mod properties;
mod static_value;
mod type_object;
mod type_query;

pub(crate) use methods::type_get_method;
pub(crate) use type_object::{make_constructed_type, make_type_from_name, make_type_object, type_full_name};
pub(crate) use type_query::type_members;

#[cfg(test)]
pub(crate) use accessors::{
    field_get_value, field_set_value, property_get_value, property_get_value_indexed,
    property_set_value, property_set_value_indexed,
};
#[cfg(test)]
pub(crate) use attributes::{member_attributes, member_has_attribute};
#[cfg(test)]
pub(crate) use enums::{enum_is_defined, enum_name, enum_names, enum_parse, enum_values, type_enum_underlying};
#[cfg(test)]
pub(crate) use fields::{fieldof, type_fields};
#[cfg(test)]
pub(crate) use generics::{class_default, class_type_arg, type_make_generic};
#[cfg(test)]
pub(crate) use invoke::{
    activator_create, ctor_invoke, invoke_static, method_generic_arguments,
    method_generic_definition, method_invoke, method_make_generic, type_get_type,
};
#[cfg(test)]
pub(crate) use methodof::methodof;
#[cfg(test)]
pub(crate) use methods::{type_constructors, type_methods};
#[cfg(test)]
pub(crate) use module_load::{load_bytecode_in_memory, load_module, run_goldens_isolated};
#[cfg(test)]
pub(crate) use properties::{propertyof, type_properties};
#[cfg(test)]
pub(crate) use static_value::member_names_of_static_value;
#[cfg(test)]
pub(crate) use type_object::type_simple_name;
#[cfg(test)]
pub(crate) use type_query::{
    member_declaring_type, type_base, type_declaring_type, type_element, type_generic_args,
    type_generic_definition, type_interfaces, type_is_abstract, type_is_assignable_from,
    type_is_class, type_is_delegate, type_is_enum, type_is_generic, type_is_generic_definition,
    type_is_interface, type_is_nested, type_is_primitive, type_is_record, type_is_sealed,
    type_is_value_type, type_nested_types, type_visibility,
};

pub(crate) use invoke::reentry;
pub(crate) use methods::{build_free_function_info, build_method_info};
pub(crate) use type_object::{type_value_arg_name, type_value_name};

use invoke::{invoke_function, invoke_property_setter, unbox_reflective_arg};
use member_types::{
    inherited_member_type, member_subst, projected_base_type, projected_member_type, MemberScopes,
    MemberSubst, ProjectionRoots, SignatureScope,
};
use methods::{build_method_info_ex, declaration_name, reflected_method_name, reown_params, MethodOwner};
use properties::property_accessor;
use type_object::{
    alloc_member, alloc_member_with_native, alloc_named, build_constructed_type, canonical_type_name,
    declaration_key, declaration_owner_name, instantiation_desc, intern_member, make_array_type,
    make_constructed_type_from_values, member_assembly_of, member_handle_of,
    primitive_fqn, projected_declaring_type, read_obj_slot, reflected_owner_desc, reflected_type_key,
    resolve_named_type, simple_method_name, split_generic_args, type_handle, type_handle_of,
    write_published_slot,
};

// The core provider assigns builtin IDs in descriptor order.
const PARTS: &[&[abi::BuiltinDesc]] = &[
    enums::typed::DESCS,
    type_query::typed::DESCS,
    fields::typed::DESCS,
    methods::typed::DESCS,
    properties::typed::DESCS,
    attributes::typed::DESCS,
    generics::typed::DESCS,
    methodof::typed::DESCS,
    invoke::typed::DESCS,
    accessors::typed::DESCS,
    module_load::typed::DESCS,
    static_value::typed::DESCS,
];
pub(crate) const DESCS: &[abi::BuiltinDesc] = &abi::concat_descs::<{ abi::descs_len(PARTS) }>(PARTS);

#[cfg(test)]
mod reflection_tests;

#[cfg(test)]
mod reflection_cache_tests;
