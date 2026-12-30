//! Constructor-site ownership, type arguments and module-local descriptor facts.
use crate::zpkg::ClassDesc;
use crate::object::{tokens::TypeId, TypeDesc, FieldSlot};
use crate::metadata::{Module, ids::func_table::FuncTable};
use crate::metadata::dispatch::ic::ObjNewSite;

/// The site cache to use for `module`: `site` when `module` is the VM's entry module (the
/// id space `ctor` is stored in), else `None` (resolve by name, cache nothing).
#[inline]
pub fn site_for<'s>(
    funcs: &FuncTable, module: &Module, site: Option<&'s ObjNewSite>,
) -> Option<&'s ObjNewSite> {
    site.filter(|_| funcs.is_entry(module))
}

/// The new instance's generic type-arguments: the site's own (`ObjNewInsn::type_args`),
/// else — complete-generic-class-identity P1: an instantiation's class name already carries
/// its arguments (`Demo.Box<int>`), so the compiler ships no second copy on the instruction —
/// the ones the registry parsed off the name. Both are interned handles (decode / registration
/// time), so this is a pointer pick: every instance of an instantiation shares one entry.
/// Both engines hand the result to `ScriptObject::install_type_args` before the ctor runs.
#[inline]
pub fn instance_type_args(
    site_args: crate::object::TypeArgs, class: &TypeDesc,
) -> crate::object::TypeArgs {
    if site_args.is_empty() { class.type_args_handle() } else { site_args }
}

/// Build a minimal TypeDesc from the ClassDesc chain — used when the registry
/// is absent (merged stdlib modules arrive without pre-built TypeDesc).
pub(crate) fn make_fallback_type_desc(module: &Module, class_name: &str) -> TypeDesc {
    let mut fields: Vec<FieldSlot> = Vec::new();
    let mut cur = class_name;
    let mut chain: Vec<&ClassDesc> = Vec::new();
    while let Some(desc) = module.classes.iter().find(|c| c.name == cur) {
        // As in registry construction, visit each declaration at most once.
        if chain.iter().any(|seen| std::ptr::eq(*seen, desc)) { break; }
        chain.push(desc);
        let Some(base) = desc.base_class.as_deref() else { break };
        cur = base;
    }
    // Only storage is flattened. Nominal ancestry starts at the direct parent.
    let base_name = chain.first().and_then(|desc| desc.base_class.clone());
    let interfaces = chain.first().into_iter().flat_map(|desc| &desc.interfaces)
        .map(|name| name.as_str().into()).collect();
    for desc in chain.iter().rev() {
        for f in &desc.fields {
            if !fields.iter().any(|s: &FieldSlot| &*s.name == f.name.as_str()) {
                fields.push(FieldSlot {
                    name: crate::zpkg::index::intern_symbol(&f.name),
                    type_tag: crate::zpkg::index::intern_symbol(&f.type_tag),
                    visibility: f.visibility,
                });
            }
        }
    }
    let field_index = crate::zpkg::NameIndex::from_arc_iter(
        fields
            .iter()
            .enumerate()
            .map(|(i, f)| (std::sync::Arc::clone(&f.name), i)),
    );
    // Fallback type — there's no separate "own vs inherited" split because
    // `chain` walked the inheritance chain by-name within this module. Mark
    // all fields as own (cross-zpkg fixup won't re-process this entry since
    // base resolution above is already complete).
    let own_fields = fields.clone();
    // Like the loader's fallback for a class without an object block: a synthesized layout
    // (references in type-parameter cells), so field access and GC walks read a stored layout
    // instead of synthesizing one per access.
    let composed = (!fields.is_empty())
        .then(|| std::sync::Arc::new(crate::object::synthesize_object_layout(&fields)));
    TypeDesc {
        name: class_name.to_string(),
        base_name,
        class_flags: 0,  // fallback TypeDesc — no class-shape info
        visibility: 0,
        fields,
        field_index,
        vtable: Vec::new(),
        owner_assembly: Default::default(), vtable_index: crate::zpkg::NameIndex::new(),
        cold: Some(Box::new(crate::object::TypeDescCold {
            interfaces,
            composed_object_layout: composed,
            own_fields: own_fields.into(),
            ..Default::default()
        })),
        id: TypeId::UNRESOLVED,
    }
}
