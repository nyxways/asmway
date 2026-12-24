//! What each pass of LLVM did to a function.

pub mod dump;
pub mod history;
mod ir;
mod mir;

use std::collections::{BTreeMap, BTreeSet};

use crate::names;

/// What the code of one function has after a pass, counted in the text that LLVM prints.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Measure {
    pub instructions: u32,
    pub blocks: u32,
    /// Back edges.
    pub loops: u32,
    /// The widest vector that is worked on, in bytes. 0: none.
    pub vector: u32,
    pub divisions: u32,
    /// Calls by raw name, without intrinsics that make no code. Checks are in here: a panic function is called.
    pub calls: BTreeMap<String, u32>,
    pub loads: u32,
    pub stores: u32,
    /// Loads and stores of stack slots that the register allocator made. Only in machine code.
    pub spills: u32,
}

/// `text` is one function, as LLVM IR or as machine IR.
#[must_use]
pub fn measure(text: &str) -> Measure {
    if mir::is_machine(text) { mir::measure(text) } else { ir::measure(text) }
}

/// The raw names of the functions in a dump that read as `shown`, sorted, each once.
#[must_use]
pub fn named(dump: &str, shown: &str) -> Vec<String> {
    let all: BTreeSet<&str> = dump.lines().filter_map(function_of).collect();
    all.into_iter().filter(|name| names::display(name) == shown).map(str::to_owned).collect()
}

/// The name of the function whose code starts on this line.
fn function_of(line: &str) -> Option<&str> {
    if let Some(rest) = line.strip_prefix("# Machine code for function ") {
        return rest.rsplit_once(':').map(|(name, _)| name);
    }
    let rest = line.strip_prefix("define ")?;
    // The name of a type before it can be quoted and hold an `@`.
    let mut quoted = false;
    let at = rest.bytes().position(|byte| {
        quoted ^= byte == b'"';
        !quoted && byte == b'@'
    })?;
    let name = rest.get(at.checked_add(1)?..)?;
    match name.strip_prefix('"') {
        Some(name) => name.split_once('"').map(|(name, _)| name),
        None => name.split_once('(').map(|(name, _)| name),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn functions_by_the_name_people_read() {
        let one = "_RNvCs1F21stXub8a_6kernel3mix";
        let other = "_RNvCsdbz2WYz3TuL_6kernel3mix";
        let dump = format!(
            "define void @{other}() {{\n}}\ndefine internal void @\"{one}\"(ptr %0) {{\n}}\n\
             # Machine code for function {one}: IsSSA, TracksLiveness\n"
        );
        assert_eq!(named(&dump, "kernel::mix"), [one, other]);
        assert!(named(&dump, "kernel::other").is_empty());
        assert!(named("define\ndefine @\n# Machine code for function \ndefine void @\"x", "a::b").is_empty());
    }
}
