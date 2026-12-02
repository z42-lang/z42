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

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct MethodProjectionKey {
    pub(crate) declaration: MethodDeclarationKey,
    pub(crate) declaring_type: Option<ReflectedTypeKey>,
    pub(crate) arguments: Option<Arc<[ReflectedTypeKey]>>,
    pub(crate) assembly: AssemblyId,
}

/// Immutable MethodInfo identity. Managed Type references live in the object's slots.
#[derive(Debug, Clone)]
pub enum ReflectedMethodIdentity {
    Function(FnId),
    Projection(Arc<ReflectedMethodProjection>),
}

#[derive(Debug)]
pub struct ReflectedMethodProjection {
    key: MethodProjectionKey,
    id: i64,
    hash: i32,
}

impl ReflectedMethodProjection {
    pub(crate) fn new(key: MethodProjectionKey, id: i64) -> Self {
        let mut hasher = rustc_hash::FxHasher::default();
        key.hash(&mut hasher);
        Self {
            key,
            id,
            hash: hasher.finish() as i32,
        }
    }
}

impl ReflectedMethodIdentity {
    pub(crate) fn binding_key(&self, arguments: Arc<[ReflectedTypeKey]>) -> MethodProjectionKey {
        match self {
            Self::Function(id) => MethodProjectionKey {
                declaration: MethodDeclarationKey::Function(*id),
                declaring_type: None,
                arguments: Some(arguments),
                assembly: AssemblyId::ROOT,
            },
            Self::Projection(projection) => MethodProjectionKey {
                arguments: Some(arguments),
                ..projection.key.clone()
            },
        }
    }

    pub(crate) fn assembly(&self) -> AssemblyId {
        match self {
            Self::Function(_) => AssemblyId::ROOT,
            Self::Projection(projection) => projection.key.assembly,
        }
    }

    pub(crate) fn id(&self) -> i64 {
        match self {
            // 0 is reserved for user-created objects. Projections use negative IDs.
            Self::Function(id) => i64::from(id.0) + 1,
            Self::Projection(projection) => projection.id,
        }
    }

    pub(crate) fn hash_code(&self) -> i32 {
        match self {
            Self::Function(id) => id.0 as i32,
            Self::Projection(projection) => projection.hash,
        }
    }
}
