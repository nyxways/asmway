//! Which stack accesses are spills.

use crate::model::{Cfg, Spills};

#[must_use]
pub fn spills(cfg: &Cfg) -> Spills {
    let _ = cfg;
    Spills::default()
}
