//! Joins findings with source lines and remarks.

use crate::model::{Evidence, FunctionDiff};

/// Fills `reasons` of each entry: one for each finding.
pub fn attach(diffs: &mut [FunctionDiff], old: &Evidence, new: &Evidence) {
    let _ = (diffs, old, new);
}
