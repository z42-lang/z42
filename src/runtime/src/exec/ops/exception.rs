//! Typed catch selection shared by the interpreter and native exception edges.
use crate::exec::type_param_env::TypeParamEnv;
use crate::object::{tokens::TypeKeyCell, TypeDesc, Value};
use crate::vm::VmContext;
use crate::zpkg::index::type_param_markers::has_markers;

/// Only managed objects can match a typed clause. The caller retains the exception
/// until it selects a handler, including across several failed matches.
pub(crate) fn matches_typed_catch(
    ctx: &VmContext,
    registry: &rustc_hash::FxHashMap<String, std::sync::Arc<TypeDesc>>,
    thrown: &Value,
    declared: &str,
    site: &TypeKeyCell,
    env: TypeParamEnv<'_, '_>,
) -> bool {
    let Value::Object(obj) = thrown else { return false };
    let td = obj.type_desc();
    let args = obj.type_args_handle();
    if site.is_dynamic(|| has_markers(declared)) {
        // The same clause can see different method or receiver arguments on each call.
        let target = env.test_target(ctx, declared);
        super::cast::isa_object(ctx, registry, td, args, &target, &TypeKeyCell::new())
    } else {
        super::cast::isa_object(ctx, registry, td, args, declared, site)
    }
}
