//! LLVM IR.

use super::Measure;

pub(super) fn measure(text: &str) -> Measure {
    let _ = text;
    Measure::default()
}
