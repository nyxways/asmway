//! The cycles of a run.

use super::process::Process;
use crate::{Program, WatchError};

pub(crate) fn cycles(program: &Program) -> Result<u64, WatchError> {
    let process = Process::start(program)?;
    process.resume()?;
    process.wait()?;
    process.cycles()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_run_takes_cycles() {
        let program =
            Program { path: "cmd.exe".into(), args: vec!["/c".into(), "exit".into()], env: Vec::new(), cores: None };
        assert!(cycles(&program).is_ok_and(|cycles| cycles > 0));
    }

    #[test]
    fn a_missing_program_is_not_started() {
        let program =
            Program { path: "no-such-program-asmway.exe".into(), args: Vec::new(), env: Vec::new(), cores: None };
        // 2: the file was not found.
        assert_eq!(cycles(&program), Err(WatchError::Failed("start the program", 2)));
    }
}
