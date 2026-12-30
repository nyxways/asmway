//! The commands, and the help that is made from the same table as the reading of their options.

use crate::args::Args;
use crate::{Answer, compile, note, read, refer, skill, symbols, watch};

pub(crate) struct Command {
    pub(crate) name: &'static str,
    group: &'static str,
    /// What it shows, in a few words.
    what: &'static str,
    /// What follows the name, in each of its forms.
    forms: &'static [&'static str],
    /// An option with `<` in it takes a value.
    pub(crate) options: &'static [(&'static str, &'static str)],
    /// A title and its rows.
    more: Option<(&'static str, &'static [(&'static str, &'static str)])>,
    example: &'static str,
    pub(crate) run: fn(&Args) -> Result<Answer, String>,
}

const READ: &str = "Read a build:";
const COMPARE: &str = "Compare two builds:";
const RUN: &str = "Run a program:";
const COMPILE: &str = "Watch the compiler:";
const AGENTS: &str = "For coding agents:";

const ALL: (&str, &str) = ("--all", "all of them");
const JSON: (&str, &str) = ("--json", "for programs");
const CORES: (&str, &str) = ("--cores <list>", "only on these logical processors, such as 4-7,12");

pub(crate) const COMMANDS: [Command; 17] = [
    Command {
        name: "find",
        group: READ,
        what: "the functions and variables with a text in their name",
        forms: &["<file>... <text> [options]"],
        options: &[ALL, JSON],
        more: None,
        example: "find app.exe \"parse*\"",
        run: |args| refer::find(args).map(Answer::from),
    },
    Command {
        name: "show",
        group: READ,
        what: "one function, as loops and branches, or the sizes of all",
        forms: &["<file> <function> [options]", "<file> [--all]"],
        options: &[
            ("--all", "without a function: all of them"),
            ("--full", "with the instructions"),
            ("--chart", "as a Mermaid flowchart"),
            ("--profile <file>", "the share of the time, from a file of profile --save"),
            ("--hot", "with --profile, only the loops and branches that take the time"),
        ],
        more: None,
        example: "show app.exe parse_header --full",
        run: |args| read::show(args).map(Answer::from),
    },
    Command {
        name: "why",
        group: READ,
        what: "where the values that an instruction reads come from",
        forms: &["<file> <function> <offset>"],
        options: &[],
        more: Some(("arguments:", &[("<offset>", "as show --full writes it, such as @1f")])),
        example: "why app.exe parse_header @1f",
        run: |args| read::why(args).map(Answer::from),
    },
    Command {
        name: "def",
        group: READ,
        what: "where a function or variable is defined",
        forms: &["<file>... <name> [options]"],
        options: &[JSON],
        more: None,
        example: "def app.exe parse_header",
        run: |args| refer::def(args).map(Answer::from),
    },
    Command {
        name: "refs",
        group: READ,
        what: "who calls a function, or reads and writes a variable or a field",
        forms: &["<file>... <name> [options]"],
        options: &[ALL, JSON],
        more: Some((
            "names:",
            &[
                ("parse_header", "a function"),
                ("token_count+0x18", "a variable, or a place in it"),
                ("app::Store.items", "a field of a type"),
            ],
        )),
        example: "refs app.exe token_count",
        run: |args| refer::refs(args).map(Answer::from),
    },
    Command {
        name: "calls",
        group: READ,
        what: "the callers and callees of a function",
        forms: &["<file>... <function> [options]"],
        options: &[
            ("--up <steps>", "callers of callers, so many steps"),
            ("--down <steps>", "callees of callees, so many steps"),
            ("--to <function>", "a way from the function to this one"),
            ("--chart", "as a Mermaid flowchart"),
            JSON,
        ],
        more: None,
        example: "calls app.exe parse_header --up 3",
        run: |args| refer::calls(args).map(Answer::from),
    },
    Command {
        name: "unused",
        group: READ,
        what: "variables and fields that are only written, and results that no caller uses",
        forms: &["<file> [options]"],
        options: &[
            ("--profile <file>", "the results with the most time first, from a file of profile --save"),
            ("--all", "all of them, also in libraries"),
            JSON,
        ],
        more: None,
        example: "unused app.exe",
        run: |args| read::unused(args).map(Answer::from),
    },
    Command {
        name: "name",
        group: READ,
        what: "give a place a name or a note, or list them",
        forms: &["<file>", "<file> <place> [<name>] [options]", "<new file> --from <old file>"],
        options: &[
            ("--note <text>", "a note for the place"),
            ("--remove", "take the name and the note away"),
            ("--from <old file>", "carry the names and notes of an older build to this one"),
        ],
        more: Some((
            "places:",
            &[
                ("0x140001320", "an address"),
                ("token_count+0x8", "in a variable"),
                ("parse_header@50", "an instruction"),
                ("\"parse_header[rsp+0x28]\"", "a stack slot"),
            ],
        )),
        example: "name app.exe 0x140001320 hash_block --note \"FNV over one block\"",
        run: |args| note::name(args).map(Answer::from),
    },
    Command {
        name: "export",
        group: READ,
        what: "the whole build as a folder of text files",
        forms: &["<file> <new folder> [options]"],
        options: &[("--all", "with the functions and types of libraries")],
        more: None,
        example: "export app.exe app-asm",
        run: |args| read::export(args).map(Answer::from),
    },
    Command {
        name: "symbols",
        group: READ,
        what: "get the names that a file of Windows or a Linux library was built without",
        forms: &["<file>"],
        options: &[],
        more: None,
        example: "symbols C:/Windows/System32/ntdll.dll",
        run: |args| symbols::symbols(args).map(Answer::from),
    },
    Command {
        name: "diff",
        group: COMPARE,
        what: "what a change did to the machine code",
        forms: &["<old file> <new file> [options]"],
        options: &[
            ("--function <text>", "only functions with this in their name"),
            ("--old-remarks <file>", "what the compiler said about the old build"),
            ("--new-remarks <file>", "the same for the new build"),
            ("--profile <file>", "the share of the old build's time, from a file of profile --save"),
            ALL,
            JSON,
        ],
        more: Some((
            "exit code:",
            &[
                ("0", "no findings"),
                ("1", "findings"),
                ("2", "the command failed"),
                ("3", "most functions have no name to compare by"),
            ],
        )),
        example: "diff old/app.exe new/app.exe",
        run: read::diff,
    },
    Command {
        name: "cycles",
        group: COMPARE,
        what: "which of two programs runs faster",
        forms: &["<old program> <new program> [options] [-- <arguments>]"],
        options: &[("--runs <number>", "how often each runs, 15 times without it"), CORES],
        more: None,
        example: "cycles old/app.exe new/app.exe -- input.bin",
        run: |args| watch::cycles(args).map(Answer::from),
    },
    Command {
        name: "profile",
        group: RUN,
        what: "which functions and loops take the time",
        forms: &[
            "<program> [options] [-- <arguments>]",
            "<program> --pid <number> [options]",
            "<jar or class> [options] -- java <arguments>",
            "<assembly> [options] -- dotnet <arguments>",
            "<module> [options] -- wasmtime run <module> <arguments>",
            "<saved file> --callers <function>",
            "<old saved file> <new saved file>",
        ],
        options: &[
            ("--runs <number>", "how often it runs, once without it"),
            ("--pid <number>", "watch this process, which already runs the program, in place of starting it"),
            ("--seconds <number>", "how long --pid watches, 10 without it"),
            ("--callers <function>", "who called it, who called those, and so on"),
            ("--save <file>", "keep the times, for show and diff or to compare them with those of another build"),
            ("--counters", "with cache misses and branch mispredictions"),
            ("--allocations", "what Java and .NET programs allocate, by method, type and line, in place of the time"),
            (
                "--no-inline",
                "have the .NET runtime inline nothing, so that each method has its own time; it runs slower",
            ),
            CORES,
        ],
        more: Some((
            "exit code with two files:",
            &[
                ("0", "nothing slower"),
                ("1", "something slower"),
                ("2", "the command failed"),
                ("3", "too few runs to tell"),
            ],
        )),
        example: "profile app.exe -- input.bin",
        run: watch::profile,
    },
    Command {
        name: "cache",
        group: RUN,
        what: "the path of one call, and its simulated cache misses",
        forms: &["<program> <function> [options] [-- <arguments>]"],
        options: &[("--call <number>", "which call of the function, the first without it")],
        more: None,
        example: "cache app.exe parse_header -- input.bin",
        run: |args| watch::cache(args).map(Answer::from),
    },
    Command {
        name: "waste",
        group: RUN,
        what: "heap memory that one call fills and nothing reads",
        forms: &["<program> <function> [options] [-- <arguments>]"],
        options: &[
            ("--call <number>", "which call of the function, the first without it"),
            ("--steps <number>", "how many instructions to follow at most, 5000000 without it"),
            ("--threads", "follows the other threads too, which is slower"),
            ("--alloc <function>", "allocates too, :2 after the name when the size is the second argument"),
            ("--free <function>", "frees too, :2 after the name when the block is the second argument"),
            ALL,
        ],
        more: None,
        example: "waste app.exe parse_file -- input.bin",
        run: |args| watch::waste(args).map(Answer::from),
    },
    Command {
        name: "passes",
        group: COMPILE,
        what: "what each LLVM pass did to a function",
        forms: &["<function> [options] -- <compile command>"],
        options: &[("--save <file>", "keep what the compiler printed"), ("--old <file>", "compare with what was kept")],
        more: None,
        example: "passes kernel -- clang -O3 -c kernel.c",
        run: |args| compile::passes(args).map(Answer::from),
    },
    Command {
        name: "skill",
        group: AGENTS,
        what: "a skill that says how to use asmway",
        forms: &["install [options]", "uninstall [options]", "list [--user]"],
        options: &[
            ("--user", "in your home folder, for all repositories"),
            ("--agent <names>", "for these agents, such as claude,codex, not for those that are found"),
            ("--force", "also a file that was changed"),
        ],
        more: None,
        example: "skill install --user",
        run: |args| skill::skill(args).map(Answer::from),
    },
];

/// For one who has not used it before.
pub(crate) const START: &str = "\
Shows what the machine code of a program does, and what a change did to it.

Start with:
  asmway find app.exe parse         names with parse in them
  asmway show app.exe parse_header  one function, as loops and branches
  asmway diff old.exe new.exe       what differs between two builds

All commands: asmway help
One command:  asmway help show
";

pub(crate) fn command(name: &str) -> Result<&'static Command, String> {
    COMMANDS.iter().find(|command| command.name == name).ok_or_else(|| {
        let close = asmway_core::names::similar(name, COMMANDS.iter().map(|command| command.name));
        let meant = close.first().map_or_else(String::new, |close| format!(", did you mean {close}?"));
        format!("no command {name}{meant}\nasmway help lists the commands")
    })
}

pub(crate) fn overview() -> String {
    let mut text = String::new();
    let mut group = "";
    for command in &COMMANDS {
        if command.group != group {
            group = command.group;
            text.push_str(&format!("{group}\n"));
        }
        text.push_str(&format!("  {:<8} {}\n", command.name, command.what));
    }
    text + "\nOne command, with its options and an example: asmway help <command>\n"
}

impl Command {
    pub(crate) fn example(&self) -> String {
        format!("  asmway {}", self.example)
    }

    pub(crate) fn help(&self) -> String {
        let mut text = format!("{}\n\nusage:\n", self.what);
        for form in self.forms {
            text.push_str(&format!("  asmway {} {form}\n", self.name));
        }
        if !self.options.is_empty() {
            text.push_str(&rows("options:", self.options));
        }
        if let Some((title, list)) = self.more {
            text.push_str(&rows(title, list));
        }
        text + "\nexample:\n" + &self.example() + "\n"
    }
}

fn rows(title: &str, rows: &[(&str, &str)]) -> String {
    let width = rows.iter().map(|(name, _)| name.len()).max().unwrap_or(0);
    let mut text = format!("\n{title}\n");
    for (name, meaning) in rows {
        text.push_str(&format!("  {name:<width$}  {meaning}\n"));
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::args::parse;

    /// As a shell takes it apart.
    fn words(line: &str) -> Vec<String> {
        let mut words = Vec::new();
        for (at, part) in line.split('"').enumerate() {
            if at % 2 == 1 {
                words.push(part.to_owned());
            } else {
                words.extend(part.split_whitespace().map(str::to_owned));
            }
        }
        words
    }

    #[test]
    fn each_example_is_one_that_its_command_takes() {
        for command in &COMMANDS {
            let words = words(command.example);
            assert_eq!(words[0], command.name);
            let args = parse(&words[1..], command).unwrap();
            assert!(!args.plain.is_empty(), "{}", command.example);
            assert_eq!(command.options.is_empty(), !command.forms.iter().any(|form| form.contains("[options]")));
            // The files are not there, and nothing else is wrong.
            // The one of `symbols` is there on Windows, and a test does not use the network or the home folder.
            if !matches!(command.name, "passes" | "symbols" | "skill") {
                let error = (command.run)(&args).err().unwrap();
                assert!(error.contains("no such file"), "{}: {error}", command.name);
            }
        }
    }

    #[test]
    fn the_skill_names_what_there_is() {
        let lines = skill::SKILL.lines().filter_map(|line| line.strip_prefix("asmway "));
        let mut named = Vec::new();
        for line in lines {
            let words = words(line.split(" # ").next().unwrap());
            let command = command(&words[0]).unwrap();
            assert!(!parse(&words[1..], command).err().is_some_and(|e| panic!("{line}: {e}")));
            named.push(command.name);
        }
        for command in COMMANDS.iter().filter(|command| !matches!(command.name, "skill" | "symbols")) {
            assert!(named.contains(&command.name), "{}", command.name);
        }
        let json: Vec<String> = COMMANDS
            .iter()
            .filter(|command| command.options.contains(&JSON))
            .map(|command| format!("`{}`", command.name))
            .collect();
        let (last, first) = json.split_last().unwrap();
        let rule = format!("- `--json` works on {} and {last}.", first.join(", "));
        assert!(skill::SKILL.contains(&rule), "{rule}");
    }

    #[test]
    fn the_first_commands_are_real() {
        for line in START.lines().filter_map(|line| line.strip_prefix("  asmway ")) {
            assert!(command(line.split(' ').next().unwrap()).is_ok(), "{line}");
        }
    }

    #[test]
    fn the_help_of_a_command() {
        let help = |name| command(name).unwrap().help();
        assert_eq!(
            help("cache"),
            "the path of one call, and its simulated cache misses\n\n\
             usage:\n  asmway cache <program> <function> [options] [-- <arguments>]\n\n\
             options:\n  --call <number>  which call of the function, the first without it\n\n\
             example:\n  asmway cache app.exe parse_header -- input.bin\n"
        );
        assert!(help("passes").contains("  asmway passes <function> [options] -- <compile command>\n"));
        assert!(help("why").contains("  asmway why <file> <function> <offset>\n"));
        assert!(overview().contains("Compare two builds:\n  diff     what a change did to the machine code\n"));
    }

    #[test]
    fn a_mistyped_command() {
        let error = |name| command(name).err().unwrap();
        assert_eq!(error("shwo"), "no command shwo, did you mean show?\nasmway help lists the commands");
        assert_eq!(error("explode"), "no command explode\nasmway help lists the commands");
    }
}
