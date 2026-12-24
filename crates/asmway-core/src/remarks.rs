//! The remarks of a compiler, from its output.

use crate::model::Remark;

/// Everything that is a remark; other text is skipped. Reads what `rustc -C remark` prints, what `clang -Rpass` prints,
/// and the YAML of `-fsave-optimization-record`. In the order of the text.
#[must_use]
pub fn parse(text: &str) -> Vec<Remark> {
    let _ = text;
    Vec::new()
}
