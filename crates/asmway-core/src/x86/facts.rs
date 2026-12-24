//! What one instruction does.

use crate::model::{Class, Facts, RegSet};

pub(super) fn facts(insn: &iced_x86::Instruction) -> Facts {
    let _ = insn;
    Facts {
        class: Class::Other,
        packed: 0,
        mem: None,
        reads: RegSet::default(),
        writes: RegSet::default(),
        step: None,
        takes_stack_address: false,
        sp_change: 0,
    }
}
