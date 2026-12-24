//! Command lines.

use std::collections::BTreeMap;

#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Args {
    pub(crate) plain: Vec<String>,
    /// By name, with the dashes. A switch has an empty text.
    options: BTreeMap<String, String>,
    /// What follows `--`.
    pub(crate) after: Vec<String>,
}

impl Args {
    pub(crate) fn has(&self, name: &str) -> bool {
        self.options.contains_key(name)
    }

    pub(crate) fn value(&self, name: &str) -> Option<&str> {
        self.options.get(name).map(String::as_str)
    }
}

/// `switches` stand alone, and the argument after one of `valued` belongs to it.
pub(crate) fn parse(args: &[String], switches: &[&str], valued: &[&str]) -> Result<Args, String> {
    let mut parsed = Args::default();
    let mut rest = args.iter();
    while let Some(arg) = rest.next() {
        if arg == "--" {
            parsed.after = rest.cloned().collect();
            break;
        }
        if switches.contains(&arg.as_str()) {
            parsed.options.insert(arg.clone(), String::new());
        } else if valued.contains(&arg.as_str()) {
            let value = rest.next().ok_or_else(|| format!("{arg} needs a value"))?;
            parsed.options.insert(arg.clone(), value.clone());
        } else if arg.starts_with("--") {
            return Err(format!("unknown option {arg}"));
        } else {
            parsed.plain.push(arg.clone());
        }
    }
    Ok(parsed)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(text: &str) -> Vec<String> {
        text.split(' ').map(str::to_owned).collect()
    }

    #[test]
    fn options_and_the_rest() {
        let args = parse(&words("a --all --runs 5 b -- --all c"), &["--all"], &["--runs"]).unwrap();
        assert_eq!(args.plain, ["a", "b"]);
        assert!(args.has("--all"));
        assert_eq!(args.value("--runs"), Some("5"));
        assert_eq!(args.after, ["--all", "c"]);
    }

    #[test]
    fn mistakes() {
        assert_eq!(parse(&words("--no"), &[], &[]), Err("unknown option --no".to_owned()));
        assert_eq!(parse(&words("--runs"), &[], &["--runs"]), Err("--runs needs a value".to_owned()));
    }
}
