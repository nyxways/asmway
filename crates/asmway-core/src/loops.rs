//! The loops of a function.

use crate::model::{Cfg, Loop};

/// Sorted by header, an outer loop before its inner ones.
#[must_use]
pub fn find(cfg: &Cfg) -> Vec<Loop> {
    let _ = cfg;
    Vec::new()
}
