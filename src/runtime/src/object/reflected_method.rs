use super::{
    identity::AssemblyId,
    tokens::{FnId, TypeId},
    ReflectedTypeKey,
};
use std::{
    hash::{Hash, Hasher},
    sync::Arc,
};

/// A method declaration in this VM, including declarations that have no executable body.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) enum MethodDeclarationKey {
    Function(FnId),
    Interface(TypeId, usize),
    AssemblyFunction(usize),
    Symbol(Arc<str>),
}

/// Immutable MethodInfo identity. Managed Type references live in the object's slots.
#[derive(Debug, Clone, PartialEq)]
pub enum ReflectedMethodIdentity {
    Function(FnId),
    Projection(Arc<ReflectedMethodProjection>),
}

#[derive(Debug)]
pub struct ReflectedMethodProjection {
    declaration: MethodDeclarationKey,
    declaring_type: Option<ReflectedTypeKey>,
    method_arguments: Box<[ReflectedTypeKey]>,
    assembly: AssemblyId,
    hash: i32,
}

impl ReflectedMethodIdentity {
    pub(crate) fn new(
        declaration: MethodDeclarationKey,
        declaring_type: Option<ReflectedTypeKey>,
        assembly: AssemblyId,
    ) -> Self {
        if declaring_type.is_none() {
            if let MethodDeclarationKey::Function(id) = declaration {
                debug_assert_eq!(assembly, AssemblyId::ROOT);
                return Self::Function(id);
            }
        }
        Self::projection(declaration, declaring_type, Box::new([]), assembly)
    }

    fn projection(
        declaration: MethodDeclarationKey,
        declaring_type: Option<ReflectedTypeKey>,
        method_arguments: Box<[ReflectedTypeKey]>,
        assembly: AssemblyId,
    ) -> Self {
        let mut hasher = rustc_hash::FxHasher::default();
        assembly.hash(&mut hasher);
        declaration.hash(&mut hasher);
        declaring_type.hash(&mut hasher);
        method_arguments.hash(&mut hasher);
        Self::Projection(Arc::new(ReflectedMethodProjection {
            declaration,
            declaring_type,
            method_arguments,
            assembly,
            hash: hasher.finish() as i32,
        }))
    }

    pub(crate) fn bind(&self, arguments: Box<[ReflectedTypeKey]>) -> Self {
        match self {
            Self::Function(id) => Self::projection(
                MethodDeclarationKey::Function(*id),
                None,
                arguments,
                AssemblyId::ROOT,
            ),
            Self::Projection(key) => Self::projection(
                key.declaration.clone(),
                key.declaring_type.clone(),
                arguments,
                key.assembly,
            ),
        }
    }

    pub(crate) fn assembly(&self) -> AssemblyId {
        match self {
            Self::Function(_) => AssemblyId::ROOT,
            Self::Projection(key) => key.assembly,
        }
    }

    pub(crate) fn hash_code(&self) -> i32 {
        match self {
            Self::Function(id) => id.0 as i32,
            Self::Projection(key) => key.hash,
        }
    }
}

impl PartialEq for ReflectedMethodProjection {
    fn eq(&self, other: &Self) -> bool {
        self.hash == other.hash
            && self.assembly == other.assembly
            && self.declaration == other.declaration
            && self.declaring_type == other.declaring_type
            && self.method_arguments == other.method_arguments
    }
}
