//! What each pass of LLVM did to a function.

pub mod dump;
pub mod history;
mod ir;
mod mir;

use std::collections::BTreeMap;

/// What the code of one function has after a pass, counted in the text that LLVM prints.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Measure {
    pub instructions: u32,
    pub blocks: u32,
    /// Back edges.
    pub loops: u32,
    /// The widest vector that is worked on, in bytes. 0: none.
    pub vector: u32,
    pub divisions: u32,
    /// Calls by raw name, without intrinsics that make no code. Checks are in here: a panic function is called.
    pub calls: BTreeMap<String, u32>,
    pub loads: u32,
    pub stores: u32,
    /// Loads and stores of stack slots that the register allocator made. Only in machine code.
    pub spills: u32,
}

/// `text` is one function, as LLVM IR or as machine IR.
#[must_use]
pub fn measure(text: &str) -> Measure {
    if mir::is_machine(text) { mir::measure(text) } else { ir::measure(text) }
}
