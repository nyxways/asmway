//! `asmway`: what the machine code of a program does, and what a source change did to it.

mod args;
mod commands;
mod compile;
mod diagnostics;
mod files;
mod note;
mod read;
mod refer;
mod runtime;
mod skill;
mod symbols;
mod watch;

use std::io::{self, Write as _};
use std::process::ExitCode;

use args::parse;
use commands::command;

/// Text for standard output, and the exit code.
struct Answer {
    text: String,
    code: u8,
}

impl From<String> for Answer {
    fn from(text: String) -> Self {
        Self { text, code: 0 }
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let answer = match args.split_first() {
        Some((command, rest)) => answer(command, rest),
        None => Err(commands::START.trim_end().to_owned()),
    };
    match answer {
        Ok(answer) => match io::stdout().write_all(answer.text.as_bytes()) {
            // A reader that stops early (`| head`) is no failure.
            Err(e) if e.kind() != io::ErrorKind::BrokenPipe => ExitCode::from(2),
            _ => ExitCode::from(answer.code),
        },
        Err(message) => {
            eprintln!("{message}");
            ExitCode::from(2)
        }
    }
}

fn answer(name: &str, rest: &[String]) -> Result<Answer, String> {
    match (name, rest) {
        ("help" | "--help" | "-h", []) => return Ok(commands::overview().into()),
        ("help", [name, ..]) => return Ok(command(name)?.help().into()),
        ("--version" | "-V", _) => return Ok(format!("asmway {}\n", env!("CARGO_PKG_VERSION")).into()),
        _ => {}
    }
    let command = command(name)?;
    // After `--` it is for the other program.
    if rest.iter().take_while(|arg| *arg != "--").any(|arg| arg == "--help" || arg == "-h") {
        return Ok(command.help().into());
    }
    (command.run)(&parse(rest, command)?)
}
