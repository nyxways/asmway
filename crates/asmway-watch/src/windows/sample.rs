//! Stops the threads of a program at intervals.

use std::time::Duration;

use crate::{Program, Sampled, WatchError};

pub(crate) fn sample(program: &Program, interval: Duration) -> Result<Sampled, WatchError> {
    let _ = (program, interval);
    Err(WatchError::System)
}
