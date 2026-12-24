//! Blocks of a decoded function.

use crate::model::{Cfg, Insn};

/// `entry` is the address the function starts at. `insns` are sorted by address.
#[must_use]
pub fn build(entry: u64, insns: Vec<Insn>) -> Cfg {
    let _ = entry;
    Cfg { insns, blocks: Vec::new() }
}
