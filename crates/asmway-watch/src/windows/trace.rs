//! Runs one function instruction by instruction, as a debugger.

use crate::{Program, Traced, WatchError};

pub(crate) fn trace(program: &Program, module: &str, offset: u64, limit: usize) -> Result<Traced, WatchError> {
    let _ = (program, module, offset, limit);
    Err(WatchError::System)
}
