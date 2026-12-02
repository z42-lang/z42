use super::*;
use crate::object::{identity::AssemblyId, MethodDeclarationKey, ReflectedMethodIdentity};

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

pub(super) fn method_native_identity(
    declaration: MethodDeclarationKey,
    assembly: AssemblyId,
    declaring_type: &Value,
) -> NativeData {
    let declaring_type = reflected_type_key(declaring_type);
    NativeData::MethodIdentity(ReflectedMethodIdentity::new(
        declaration,
        declaring_type,
        assembly,
    ))
}

pub(super) fn bind_method_identity(
    method: &Value,
    arguments: &[Value],
) -> Result<NativeData, BuiltinError> {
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
        .collect::<Result<Box<[_]>, _>>()?;
    Ok(NativeData::MethodIdentity(identity.bind(arguments)))
}

#[z42_macros::builtins]
pub(crate) mod typed {
    use super::*;

    #[builtin(name = "__method_identity_equals")]
    pub fn equals(a: &Value, b: &Value) -> bool {
        match (a, b) {
            (Value::Null, Value::Null) => true,
            (Value::Object(a), Value::Object(b)) => {
                if crate::object::ObjRef::ptr_eq(a, b) {
                    return true;
                }
                match (a.borrow().native(), b.borrow().native()) {
                    (NativeData::MethodIdentity(a), NativeData::MethodIdentity(b)) => a == b,
                    _ => false,
                }
            }
            _ => false,
        }
    }

    #[builtin(name = "__method_identity_hash")]
    pub fn hash(method: &Value) -> i64 {
        let Value::Object(method) = method else {
            return 0;
        };
        match method.borrow().native() {
            NativeData::MethodIdentity(identity) => i64::from(identity.hash_code()),
            _ => 0,
        }
    }
}
