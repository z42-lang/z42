//! Stable reflected identities, separate from replaceable metadata descriptors.
use crate::object::{tokens::TypeId, TypeDesc};
use std::sync::{Arc, Weak};

/// Read-only type descriptor lookup backing published reflected type handles.
pub(crate) trait TypeDescriptorTable: std::fmt::Debug + Send + Sync {
    fn contains_type(&self, id: TypeId) -> bool;
    fn get_type_arc(&self, id: TypeId) -> Option<Arc<TypeDesc>>;
}

/// Stable reflection identity. The shape contains no managed object references.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) enum ReflectedTypeKey {
    Definition(crate::object::tokens::TypeId),
    Symbol(Arc<str>),
    Array(Option<Arc<ReflectedTypeKey>>),
    Constructed {
        definition: Arc<ReflectedTypeKey>,
        arguments: Arc<[ReflectedTypeKey]>,
    },
}

impl ReflectedTypeKey {
    pub(crate) fn visit_definitions(&self, visit: &mut impl FnMut(TypeId)) {
        match self {
            Self::Definition(id) => visit(*id),
            Self::Array(Some(element)) => element.visit_definitions(visit),
            Self::Constructed { definition, arguments } => {
                definition.visit_definitions(visit);
                for argument in arguments.iter() {
                    argument.visit_definitions(visit);
                }
            }
            Self::Array(None) | Self::Symbol(_) => {}
        }
    }

    pub(crate) fn depends_on(&self, types: &std::collections::HashSet<TypeId>) -> bool {
        match self {
            Self::Definition(id) => types.contains(id),
            Self::Array(Some(element)) => element.depends_on(types),
            Self::Constructed { definition, arguments } => {
                definition.depends_on(types) || arguments.iter().any(|arg| arg.depends_on(types))
            }
            Self::Symbol(_) | Self::Array(None) => false,
        }
    }
}

#[derive(Debug)]
pub struct ReflectedTypeShape {
    pub(crate) definition: Option<ReflectedTypeHandle>,
    pub(crate) key: ReflectedTypeKey,
}

/// Metadata ownership follows the declaration, never a same-named lookup.
#[derive(Debug, Clone)]
pub struct ReflectedTypeHandle {
    source: DeclarationSource,
}

#[derive(Debug, Clone)]
enum DeclarationSource {
    Published { id: TypeId, owner: Weak<dyn TypeDescriptorTable> },
    // Collectible-context and native declarations are not in the root table.
    Declaration(Arc<TypeDesc>),
}

impl ReflectedTypeHandle {
    pub(crate) fn new<T: TypeDescriptorTable + 'static>(owner: &Arc<T>, declaration: Arc<TypeDesc>) -> Self {
        if owner.contains_type(declaration.id) {
            let weak: Weak<T> = Arc::downgrade(owner);
            let owner: Weak<dyn TypeDescriptorTable> = weak;
            Self {
                source: DeclarationSource::Published {
                    id: declaration.id,
                    owner,
                },
            }
        } else {
            Self::declaration(declaration)
        }
    }

    pub(crate) fn declaration(declaration: Arc<TypeDesc>) -> Self {
        Self {
            source: DeclarationSource::Declaration(declaration),
        }
    }

    pub(crate) fn resolve(&self) -> Option<Arc<TypeDesc>> {
        match &self.source {
            DeclarationSource::Published { id, owner } => owner.upgrade()?.get_type_arc(*id),
            DeclarationSource::Declaration(td) => Some(td.clone()),
        }
    }

    pub(crate) fn key(&self) -> ReflectedTypeKey {
        match &self.source {
            DeclarationSource::Published { id, .. } => ReflectedTypeKey::Definition(*id),
            DeclarationSource::Declaration(td) if td.id == TypeId::UNRESOLVED => {
                ReflectedTypeKey::Symbol(td.name.as_str().into())
            }
            DeclarationSource::Declaration(td) => ReflectedTypeKey::Definition(td.id),
        }
    }
}

mod reflected_method {
    use super::super::{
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
}
pub(crate) use reflected_method::{MethodDeclarationKey, MethodProjectionKey};
