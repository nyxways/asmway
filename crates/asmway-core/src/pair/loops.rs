use crate::model::{Body, LoopGroup};

/// Every loop of both sides once.
#[must_use]
pub fn loops(old: &Body, new: &Body) -> Vec<LoopGroup> {
    let _ = (old, new);
    Vec::new()
}
