use super::{
    identity::AssemblyId,
    tokens::{FnId, TypeId},
    ReflectedTypeKey,
};
use std::sync::Arc;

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
