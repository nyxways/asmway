//! What changed between two bodies of one function.

use crate::model::{Body, Finding, LoopGroup};

/// Sorted by place, then change.
#[must_use]
pub fn findings(old: &Body, new: &Body, groups: &[LoopGroup]) -> Vec<Finding> {
    let _ = (old, new, groups);
    Vec::new()
}
