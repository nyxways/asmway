//! The result as text and as JSON.

use crate::model::FunctionDiff;

/// For people. Functions without findings are left out.
#[must_use]
pub fn text(diffs: &[FunctionDiff]) -> String {
    let _ = diffs;
    String::new()
}

/// One document for programs.
#[must_use]
pub fn json(diffs: &[FunctionDiff]) -> String {
    let _ = diffs;
    String::new()
}
