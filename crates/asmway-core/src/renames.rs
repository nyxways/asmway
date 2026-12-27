//! The names that a compiler wrote beside a build for symbols that say nothing.
//!
//! A line of the file is a symbol, a space and the name to show, which can hold spaces. Lines that start with `#` are
//! left out, but for `# file` and the hash of a file that the names are of. way writes such a file, `app.names` beside `app.exe`; any language can.

use std::collections::HashMap;

use crate::model::{Image, Lines};
use crate::names;

#[derive(Debug, Clone, Default)]
pub struct Renames {
    names: HashMap<String, String>,
    /// The hashes of the files of the build, as the file says them: a program and its debug file can share the names.
    files: Vec<String>,
}

/// FNV-1a of 64 bits, which any compiler can work out in a few lines.
fn hash(file: &[u8]) -> u64 {
    file.iter().fold(0xcbf2_9ce4_8422_2325, |hash, &byte| (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3))
}

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_' || c == '$'
}

impl Renames {
    #[must_use]
    pub fn parse(text: &str) -> Self {
        let line = |line: &str| {
            let (symbol, name) = line.split_once(' ')?;
            let name = name.trim();
            (!symbol.is_empty() && symbol.chars().all(is_word) && !name.is_empty())
                .then(|| (symbol.to_owned(), name.to_owned()))
        };
        let files = text.lines().filter_map(|line| line.strip_prefix("# file ")).map(|hash| hash.trim().to_owned());
        Self { names: text.lines().filter_map(line).collect(), files: files.collect() }
    }

    /// Whether they are of the build with these bytes, as far as they say.
    #[must_use]
    pub fn is_of(&self, file: &[u8]) -> bool {
        let own = hash(file);
        self.files.is_empty() || self.files.iter().any(|one| u64::from_str_radix(one, 16) == Ok(own))
    }

    /// The name with each symbol in it replaced, also in generic arguments. The path before a symbol goes with it: the
    /// name to show has its own. `None` when there is none in it.
    #[must_use]
    pub fn name(&self, raw: &str) -> Option<String> {
        if self.names.is_empty() {
            return None;
        }
        let shown = names::display(raw);
        let mut out = String::with_capacity(shown.len());
        let mut found = false;
        let mut rest = shown.as_str();
        while !rest.is_empty() {
            let end = rest.find(|c| !is_word(c)).unwrap_or(rest.len());
            let (word, after) = rest.split_at_checked(end)?;
            if let Some(name) = self.names.get(word) {
                found = true;
                let path = out.trim_end_matches(|c| is_word(c) || c == ':').len();
                out.truncate(path);
                out.push_str(name);
            } else {
                out.push_str(word);
            }
            let mut chars = after.chars();
            out.extend(chars.next());
            rest = chars.as_str();
        }
        found.then_some(out)
    }

    /// Puts the names in the place of the symbols.
    pub fn apply(&self, image: &mut Image, lines: &mut Lines) {
        let functions = image.functions.iter_mut().filter_map(|f| f.name.as_mut());
        for name in functions.chain(image.names.values_mut()).chain(&mut lines.functions) {
            if let Some(shown) = self.name(name) {
                *name = shown;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Function;

    const FILE: &str = "#95bcb55490e63043 core/src/slice.way\n\
        __way_adt_271b22797c3d83c2 core::slice::Iter<u32>\r\n\
        __way_fn_45277a7930665dbd <alloc::vec::Vec<T> as core::ops::Deref>::deref::<u32>\n\
        __way_fn_45277a7930665dbd_7 v::main\n\
        nothing\n";

    #[test]
    fn symbols_are_replaced_wherever_they_stand() {
        let renames = Renames::parse(FILE);
        let name = |raw| renames.name(raw);
        assert_eq!(
            name("way_program::__way_fn_45277a7930665dbd").unwrap(),
            "<alloc::vec::Vec<T> as core::ops::Deref>::deref::<u32>"
        );
        assert_eq!(name("way_program::__way_fn_45277a7930665dbd_7::{closure#0}").unwrap(), "v::main::{closure#0}");
        assert_eq!(
            name("core::ptr::drop_in_place<way_program::__way_adt_271b22797c3d83c2>").unwrap(),
            "core::ptr::drop_in_place<core::slice::Iter<u32>>"
        );
        assert_eq!(name("_RNvCs1_11way_program27___way_fn_45277a7930665dbd_7").unwrap(), "v::main");
        assert_eq!(name("way_program::__way_fn_0000000000000000"), None);
        assert_eq!(name("nothing"), None);
        assert_eq!(Renames::default().name("v::main"), None);
    }

    #[test]
    fn the_build_that_they_are_of() {
        // The hash of "a", from the page of its authors.
        let renames = Renames::parse("# file af63dc4c8601ec8c\nf app::f\n");
        assert!(renames.is_of(b"a") && !renames.is_of(b"b"));
        assert_eq!(renames.name("f").as_deref(), Some("app::f"));
        assert!(Renames::parse(FILE).is_of(b"b"));
        assert!(Renames::parse("# file 0\n# file af63dc4c8601ec8c").is_of(b"a"));
        assert!(!Renames::parse("# file what").is_of(b"a"));
    }

    #[test]
    fn a_build_gets_the_names() {
        let raw = || "way_program::__way_fn_45277a7930665dbd_7".to_owned();
        let mut image = Image {
            functions: vec![Function { address: 1, size: 1, name: Some(raw()) }],
            names: [(1, raw()), (2, "memcpy".to_owned())].into(),
            ..Image::default()
        };
        let mut lines = Lines { functions: vec![raw()], ..Lines::default() };
        Renames::parse(FILE).apply(&mut image, &mut lines);
        assert_eq!(image.functions[0].name.as_deref(), Some("v::main"));
        assert_eq!((image.name_at(1), image.name_at(2)), (Some("v::main"), Some("memcpy")));
        assert_eq!(lines.functions, ["v::main"]);
    }
}
