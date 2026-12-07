//! Load preparation samples these inputs only when computing fused tails.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct FusionInputs {
    pub(crate) no_fusion: bool,
    pub(crate) no_typed_fusion: bool,
    pub(crate) fusion_debug: bool,
}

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
