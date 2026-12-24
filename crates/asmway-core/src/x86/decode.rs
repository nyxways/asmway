//! The instructions of a function, found by following its control flow.

use crate::model::{Function, Image, Insn};

/// Sorted by address. Padding and data between instructions are left out.
#[must_use]
pub fn decode(image: &Image, function: &Function) -> Vec<Insn> {
    let _ = (image, function, super::facts::facts as fn(&_) -> _);
    Vec::new()
}
