//! The cycles of a run.

use crate::{Program, WatchError};

pub(crate) fn cycles(program: &Program) -> Result<u64, WatchError> {
    let _ = program;
    Err(WatchError::System)
}
