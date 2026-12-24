//! What each pass of LLVM did to a function.

pub mod dump;
pub mod history;
mod ir;
mod mir;

use std::borrow::Cow;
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

/// The raw names of the functions in a dump that read as `shown`, sorted, each once. `shown` can also be a raw name of
/// another build, which differs in a hash only.
#[must_use]
pub fn named(dump: &str, shown: &str) -> Vec<String> {
    let all: BTreeSet<Cow<'_, str>> = dump.lines().filter_map(function_of).collect();
    let read = names::display(shown);
    let reads_so = |name: &Cow<'_, str>| {
        let name = names::display(name);
        name == shown || name == read
    };
    all.into_iter().filter(reads_so).map(Cow::into_owned).collect()
}

/// The name of the function whose code starts on this line.
fn function_of(line: &str) -> Option<Cow<'_, str>> {
    if let Some(rest) = line.strip_prefix("# Machine code for function ") {
        return rest.rsplit_once(':').map(|(name, _)| Cow::Borrowed(name));
    }
    dump::defined(line)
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

    #[test]
    fn the_name_of_a_build_with_another_crate_hash() {
        let here = "_RNvCs1F21stXub8a_6kernel3mix";
        let dump = format!("define void @{here}() {{\n}}\n");
        assert_eq!(named(&dump, "_RNvCsdbz2WYz3TuL_6kernel3mix"), [here]);
    }

    #[test]
    fn a_quoted_name_is_one_function_in_ir_and_machine_code() {
        // `\01` before a name is how LLVM keeps it from being mangled: the quoted form escapes it, machine code does not.
        let dump = "define void @\"\\01_f\"() {\n}\n# Machine code for function \u{1}_f: IsSSA\n";
        assert_eq!(named(dump, "\u{1}_f"), ["\u{1}_f"]);
    }
}
