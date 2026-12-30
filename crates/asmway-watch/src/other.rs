//! Systems without a way to watch a program.

use std::time::Duration;

use crate::{CacheLevel, Counts, Go, Halt, Program, Sampled, Seen, WatchError};

pub(crate) fn sample(_: &Program, _: Duration, _: &mut dyn FnMut(Seen<'_>)) -> Result<Sampled, WatchError> {
    Err(WatchError::System)
}

pub(crate) fn sample_running(
    _: u32,
    _: Duration,
    _: Duration,
    _: &mut dyn FnMut(Seen<'_>),
) -> Result<Sampled, WatchError> {
    Err(WatchError::System)
}

pub(crate) fn sample_counted(
    _: &Program,
    _: Duration,
    _: &mut dyn FnMut(Seen<'_>),
) -> Result<(Sampled, Result<Counts, WatchError>), WatchError> {
    Err(WatchError::System)
}

pub(crate) fn cycles(_: &Program) -> Result<u64, WatchError> {
    Err(WatchError::System)
}

pub(crate) fn caches() -> Result<Vec<CacheLevel>, WatchError> {
    Err(WatchError::System)
}

pub(crate) fn follow(
    _: &Program,
    _: &str,
    _: u64,
    _: u64,
    _: bool,
    _: &mut dyn FnMut(&Halt<'_>) -> Go,
) -> Result<(), WatchError> {
    Err(WatchError::System)
}
