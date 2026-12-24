//! A model of the caches, run over a trace.

use super::trace::Access;
use crate::model::Body;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Level {
    pub bytes: u64,
    pub ways: u32,
}

/// L1 data, L2 and L3. All have the same line size.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Caches {
    pub line: u64,
    pub levels: Vec<Level>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Tally {
    /// Of the instruction.
    pub at: u64,
    pub accesses: u64,
    /// One for each level: accesses that got as far as the level and did not find the line there.
    pub misses: Vec<u64>,
    /// The step between one access and the next of this instruction that is there most often, in bytes.
    pub stride: Option<i64>,
}

/// One for each instruction, sorted by address. The caches are empty at the start.
#[must_use]
pub fn simulate(caches: &Caches, accesses: &[Access]) -> Vec<Tally> {
    let _ = (caches, accesses);
    Vec::new()
}

/// Says that it is simulated, then the working set and the instructions with the most misses, with their loop.
#[must_use]
pub fn text(caches: &Caches, body: &Body, accesses: &[Access]) -> String {
    let _ = (caches, body, accesses);
    String::new()
}
