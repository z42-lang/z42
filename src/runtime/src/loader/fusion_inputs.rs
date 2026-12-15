//! The loader snapshots VM options without constructing a backend plan.
pub(crate) use crate::metadata::FusionInputs;

#[derive(Clone, Copy)]
pub(crate) enum FusionInputSource {
    Fixed(FusionInputs),
    Deferred(fn() -> FusionInputs),
}

impl FusionInputSource {
    pub(super) fn get(self) -> FusionInputs {
        match self {
            Self::Fixed(inputs) => inputs,
            Self::Deferred(read) => read(),
        }
    }
}
