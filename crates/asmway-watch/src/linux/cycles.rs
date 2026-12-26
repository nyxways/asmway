//! The cycles of a run.

use std::arch::x86_64::_rdtsc;
use std::time::Instant;

use super::process::Process;
use crate::{Program, WatchError};

/// Of the clock that goes at one pace, as on Windows: the processor time of the program, at the pace of that clock while
/// it ran.
pub(crate) fn cycles(program: &Program) -> Result<u64, WatchError> {
    // SAFETY: every x86-64 processor has the instruction.
    let started = (Instant::now(), unsafe { _rdtsc() });
    let time = Process::start(program)?.finish()?;
    // SAFETY: as above.
    let clock = unsafe { _rdtsc() }.saturating_sub(started.1);
    let passed = started.0.elapsed().as_nanos().max(1);
    Ok(u64::try_from(time.as_nanos() * u128::from(clock) / passed).unwrap_or(u64::MAX))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::system::process::tests::{busy, program};

    #[test]
    fn a_run_takes_cycles() {
        let little = cycles(&program("/bin/true", &[])).unwrap();
        assert!(little > 0);
        assert!(cycles(&busy()).unwrap() > little);
    }
}
