//! Command lines.

use std::collections::BTreeMap;

use asmway_core::names;

use crate::commands::Command;

pub(crate) struct Args {
    pub(crate) plain: Vec<String>,
    /// By name, with the dashes. A switch has an empty text.
    options: BTreeMap<String, String>,
    /// What follows `--`.
    pub(crate) after: Vec<String>,
    command: &'static Command,
}

impl Args {
    pub(crate) fn has(&self, name: &str) -> bool {
        self.options.contains_key(name)
    }

    pub(crate) fn value(&self, name: &str) -> Option<&str> {
        self.options.get(name).map(String::as_str)
    }

    /// The error for a command line that lacks something, with one that does not.
    pub(crate) fn needs(&self, what: &str) -> String {
        format!("asmway {} needs {what}, such as\n{}", self.command.name, self.command.example())
    }
}

pub(crate) fn parse(args: &[String], command: &'static Command) -> Result<Args, String> {
    let mut parsed = Args { plain: Vec::new(), options: BTreeMap::new(), after: Vec::new(), command };
    let mut rest = args.iter();
    while let Some(arg) = rest.next() {
        if arg == "--" {
            parsed.after = rest.cloned().collect();
            break;
        }
        if !arg.starts_with("--") {
            parsed.plain.push(arg.clone());
            continue;
        }
        let known = command.options.iter().map(|(option, _)| option.split_once(' ').unwrap_or((option, "")));
        let Some((_, value)) = known.clone().find(|(name, _)| name == arg) else {
            let close = names::similar(arg, known.map(|(name, _)| name));
            let meant = close.first().map_or_else(String::new, |close| format!(", did you mean {close}?"));
            return Err(format!("no option {arg}{meant}\nasmway help {} lists the options", command.name));
        };
        let value = match value {
            "" => String::new(),
            _ => rest.next().ok_or_else(|| format!("{arg} needs a value: {arg} {value}"))?.clone(),
        };
        parsed.options.insert(arg.clone(), value);
    }
    Ok(parsed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::command;

    fn parsed(name: &str, text: &str) -> Result<Args, String> {
        parse(&text.split(' ').map(str::to_owned).collect::<Vec<_>>(), command(name).unwrap())
    }

    #[test]
    fn options_and_the_rest() {
        let args = parsed("profile", "a --counters --runs 5 b -- --all c").unwrap();
        assert_eq!(args.plain, ["a", "b"]);
        assert!(args.has("--counters"));
        assert_eq!(args.value("--runs"), Some("5"));
        assert_eq!(args.after, ["--all", "c"]);
    }

    #[test]
    fn mistakes() {
        let error = |name, text| parsed(name, text).err().unwrap();
        assert_eq!(error("show", "--ful"), "no option --ful, did you mean --full?\nasmway help show lists the options");
        assert_eq!(error("def", "--runs"), "no option --runs\nasmway help def lists the options");
        assert_eq!(error("profile", "--runs"), "--runs needs a value: --runs <number>");
        let needs = parsed("diff", "a").unwrap().needs("two files");
        assert_eq!(needs, "asmway diff needs two files, such as\n  asmway diff old/app.exe new/app.exe");
    }
}
