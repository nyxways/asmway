//! `asmway`: what the machine code of a program does, and what a source change did to it.

mod args;
mod compile;
mod files;
mod note;
mod read;
mod refer;
mod watch;

use std::io::{self, Write as _};
use std::process::ExitCode;

const USAGE: &str = "\
usage:
  asmway diff <old> <new> [--function <text>] [--old-remarks <file>] [--new-remarks <file>] [--all] [--json]
  asmway show <file> <function> [--full | --chart]
  asmway why <file> <function> <offset>
  asmway find <file>... <text> [--all] [--json]
  asmway def <file>... <name> [--json]
  asmway refs <file>... <name> [--all] [--json]
  asmway calls <file>... <function> [--up <steps>] [--down <steps>] [--to <function>] [--chart | --json]
  asmway name <file> [<place> [<name>] [--note <text>] [--remove]]
  asmway export <file> <folder> [--all]
  asmway passes <symbol> [--save <file>] [--old <file>] -- <compile command>
  asmway profile <program> [--runs <number>] [--save <file>] [--counters] [--cores <list>] [-- <arguments>]
  asmway profile <old saved file> <new saved file>
  asmway cycles <old program> <new program> [--runs <number>] [--cores <list>] [-- <arguments>]
  asmway cache <program> <function> [--call <number>] [-- <arguments>]

exit code of diff: 0 no findings, 1 findings, 3 most functions have no name to compare by; 2 when a command fails
exit code of profile with two files: 0 nothing slower, 1 something slower, 3 too few runs to tell
";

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
    let Some((command, rest)) = args.split_first() else {
        eprint!("{USAGE}");
        return ExitCode::from(2);
    };
    let answer = match command.as_str() {
        "diff" => read::diff(rest),
        "show" => read::show(rest).map(Answer::from),
        "why" => read::why(rest).map(Answer::from),
        "find" => refer::find(rest).map(Answer::from),
        "def" => refer::def(rest).map(Answer::from),
        "refs" => refer::refs(rest).map(Answer::from),
        "calls" => refer::calls(rest).map(Answer::from),
        "name" => note::name(rest).map(Answer::from),
        "export" => read::export(rest).map(Answer::from),
        "passes" => compile::passes(rest).map(Answer::from),
        "profile" => watch::profile(rest),
        "cycles" => watch::cycles(rest).map(Answer::from),
        "cache" => watch::cache(rest).map(Answer::from),
        "help" | "--help" | "-h" => Ok(USAGE.to_owned().into()),
        _ => Err(format!("unknown command {command}\n{}", USAGE.trim_end())),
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
