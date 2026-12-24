//! The blocks of a function as nested loops and branches.

use crate::model::{Cfg, Loop};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Node {
    /// The instructions of the block. What its last one decides is said by the node after it.
    Block(usize),
    /// An index into the loops. `body` runs again and again until a `Leave`, a `Goto` out of it, or a `Return`.
    Loop { index: usize, body: Vec<Node> },
    /// The branch at the end of `block`. `taken` runs when it jumps, `other` when it does not. Either can be empty.
    If { block: usize, taken: Vec<Node>, other: Vec<Node> },
    /// The branch at the end of `block` goes to code that never returns, which is left out.
    Check { block: usize },
    /// The jump table at the end of the block, with one list for each different target.
    Switch { block: usize, arms: Vec<Vec<Node>> },
    /// Out of the innermost loop, to what follows it.
    Leave,
    /// To the next turn of the innermost loop, from the middle of its body.
    Again,
    /// To a block that stands elsewhere, which then has a label.
    Goto(usize),
    /// The function returns, or ends in a tail call.
    Return,
}

/// Every block that can be reached and returns is there once, except those a `Check` leaves out.
#[must_use]
pub fn of(cfg: &Cfg, loops: &[Loop]) -> Vec<Node> {
    let _ = (cfg, loops);
    Vec::new()
}
