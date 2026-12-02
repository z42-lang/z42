use super::*;
use crate::object::{
    identity::AssemblyId, MethodDeclarationKey, MethodProjectionKey, ReflectedMethodIdentity,
};

#[derive(Clone, Copy)]
pub(super) enum MethodOwner {
    Root,
    AssemblyType(AssemblyId),
    FreeFunction(AssemblyId),
}

impl MethodOwner {
    pub(super) fn of_type(ty: &Value) -> Self {
        let assembly = super::super::assemblyloadcontext::type_asm_id(std::slice::from_ref(ty));
        if assembly == AssemblyId::ROOT {
            Self::Root
        } else {
            Self::AssemblyType(assembly)
        }
    }

    pub(super) fn assembly(self) -> AssemblyId {
        match self {
            Self::Root => AssemblyId::ROOT,
            Self::AssemblyType(assembly) | Self::FreeFunction(assembly) => assembly,
        }
    }

    pub(super) fn declaration(
        self,
        ctx: &VmContext,
        name: &str,
        function: Option<&crate::metadata::Function>,
    ) -> MethodDeclarationKey {
        match self {
            Self::Root => function
                .and_then(|f| f.id.get())
                .map(MethodDeclarationKey::Function),
            Self::AssemblyType(assembly) | Self::FreeFunction(assembly) => ctx
                .loader()
                .assembly_function_index(assembly, name)
                .map(MethodDeclarationKey::AssemblyFunction),
        }
        .unwrap_or_else(|| MethodDeclarationKey::Symbol(name.into()))
    }
}

pub(super) fn method_identity(
    ctx: &VmContext,
    declaration: MethodDeclarationKey,
    assembly: AssemblyId,
    declaring_type: &Value,
) -> ReflectedMethodIdentity {
    let declaring_type = reflected_type_key(declaring_type);
    if declaring_type.is_none() {
        if let MethodDeclarationKey::Function(id) = declaration {
            debug_assert_eq!(assembly, AssemblyId::ROOT);
            return ReflectedMethodIdentity::Function(id);
        }
    }
    ctx.core()
        .runtime()
        .reflection_methods
        .intern(MethodProjectionKey {
            declaration,
            declaring_type,
            arguments: None,
            assembly,
        })
}

pub(super) fn bind_method_identity(
    ctx: &VmContext,
    method: &Value,
    arguments: &[Value],
) -> Result<ReflectedMethodIdentity, BuiltinError> {
    let Value::Object(receiver) = method else {
        return Err(BuiltinError::InvalidOperation(
            "MakeGenericMethod: missing method definition".into(),
        ));
    };
    let object = receiver.borrow();
    let NativeData::MethodIdentity(identity) = object.native() else {
        return Err(BuiltinError::InvalidOperation(
            "MakeGenericMethod: missing method definition".into(),
        ));
    };
    let arguments = arguments
        .iter()
        .map(|arg| {
            reflected_type_key(arg).ok_or_else(|| {
                BuiltinError::Argument("MakeGenericMethod: expected a type argument".into())
            })
        })
        .collect::<Result<Arc<[_]>, _>>()?;
    let key = identity.binding_key(arguments);
    Ok(ctx.core().runtime().reflection_methods.intern(key))
}

pub(super) fn alloc_method_info(
    ctx: &VmContext,
    fields: &[(&str, Value)],
    identity: ReflectedMethodIdentity,
) -> Result<Value> {
    let identity_fields = [
        ("__identity", Value::I64(identity.id())),
        (
            "__identityHash",
            Value::I64(i64::from(identity.hash_code())),
        ),
    ];
    alloc_named_native(
        ctx,
        STD_REFLECTION_METHODINFO,
        fields.iter().copied().chain(identity_fields),
        NativeData::MethodIdentity(identity),
    )
}
