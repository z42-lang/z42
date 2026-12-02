//! Load preparation samples these inputs only when computing fused tails.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FusionInputs {
    pub no_fusion: bool,
    pub no_typed_fusion: bool,
    pub fusion_debug: bool,
}

#[derive(Clone, Copy)]
pub enum FusionInputSource {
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
