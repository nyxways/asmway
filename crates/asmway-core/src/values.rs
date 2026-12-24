//! What a loop hands from one turn to the next, and where a value comes from.

use crate::model::{Cfg, Loop, Reg};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Holder {
    General(Reg),
    /// By number.
    Vector(u8),
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LoopValues {
    /// Sorted by holder.
    pub carried: Vec<Carried>,
    /// Read in the loop and never written there.
    pub constant: Vec<Holder>,
}

/// Read in a turn before it is written there, and written in the loop.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Carried {
    pub holder: Holder,
    pub turn: Turn,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Turn {
    /// Each turn adds this and nothing else: a counter or a pointer.
    Step(i64),
    /// The longest chain of instructions, by their index in `Cfg::insns`, that takes the value of one turn to the one of
    /// the next. They cannot run at the same time, so they bound how fast the loop can go.
    Chain(Vec<usize>),
}

/// One for each of `loops`.
#[must_use]
pub fn of_loops(cfg: &Cfg, loops: &[Loop]) -> Vec<LoopValues> {
    let _ = cfg;
    loops.iter().map(|_| LoopValues::default()).collect()
}

/// The instructions that may have written what the instruction `at` reads from `holder`. Sorted. `None` among them: the
/// value is there when the function starts.
#[must_use]
pub fn origins(cfg: &Cfg, at: usize, holder: Holder) -> Vec<Option<usize>> {
    let _ = (cfg, at, holder);
    Vec::new()
}
