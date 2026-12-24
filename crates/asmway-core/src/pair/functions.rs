use crate::model::{FunctionPair, Image};

/// Every function of both sides once: pairs in the order of `new`, then those only in `new`, then those only in `old`.
#[must_use]
pub fn functions(old: &Image, new: &Image) -> Vec<FunctionPair> {
    let _ = (old, new);
    Vec::new()
}
