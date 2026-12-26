//! The names of variables, fields and types that a whole build gives, against `shown/expected.txt`. Written anew with
//! `ASMWAY_WRITE=1`, to be read as a diff before it is committed.
//!
//! WHY: only here, a linker and a compiler make the debug information. The names in it have forms that the records of the
//! other tests do not have.
#![cfg(windows)]

use std::fmt::Write;
use std::fs;
use std::path::Path;

use asmway_core::index::{Index, Source};
use asmway_core::load::Loaded;
use asmway_core::show::{self, Detail};
use asmway_core::{diff, fields, load, names, types};

#[test]
fn a_build_has_its_names() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let read = |name: &str| {
        let path = root.join("../../target/cases/shown").join(name);
        fs::read(&path).unwrap_or_else(|e| panic!("{}: {e}; run sh tools/build-cases.sh", path.display()))
    };
    let (file, debug) = (read("shown.dll"), read("shown.pdb"));
    let image = load::load(&file, Some(&debug)).unwrap();
    let lines = load::lines(&file, Some(&debug), &image).unwrap();
    let found = load::types(&file, Some(&debug), &image).unwrap();

    // Read at the same time, they are the same.
    let parts = load::parts(&file, Some(&debug), true).unwrap();
    assert!(parts == Loaded { image: image.clone(), lines: Ok(lines.clone()), types: Some(Ok(found.clone())) });

    let mut text = String::new();
    let mut functions: Vec<_> = image
        .functions
        .iter()
        .map(|function| (names::display(function.name.as_deref().unwrap_or_default()), function))
        .filter(|(name, _)| name.starts_with("shown::") || name == "kernel")
        .collect();
    functions.sort_by(|a, b| a.0.cmp(&b.0));
    for (name, function) in functions {
        let body = diff::body(&image, function);
        let named = fields::of(&image, function, &body.cfg, &found);
        writeln!(text, "{name}").unwrap();
        for local in found.locals.at(function.address) {
            writeln!(text, "  {}: {}", local.name, found.name(local.of)).unwrap();
        }
        let code = show::show(&image, function, &body, &lines, &named, Detail::Full);
        // Such as `[rsp+0x40=line.items.len]`: where it is depends on the compiler, what it is does not.
        for name in code.split('=').skip(1).filter_map(|rest| rest.split_once(']')).map(|(name, _)| name) {
            if !name.contains(['\n', ' ', '[']) {
                writeln!(text, "    {name}").unwrap();
            }
        }
    }
    text.push('\n');
    for line in types::list(&found, None).lines().filter(|line| line.starts_with("shown::")) {
        writeln!(text, "{line}").unwrap();
    }

    text.push('\n');
    let index = Index::of_names(vec![Source { name: "shown.dll", image: &image, lines: &lines }]);
    let all = [found];
    for field in ["shown::Line.items", "shown::Item.name.len", "shown::Fault.Bad.at"] {
        let (name, wanted) = types::seek_field(&all, field).unwrap().unwrap();
        writeln!(text, "{name}").unwrap();
        for (one, used) in index.field_uses(name, &all, &wanted).uses {
            let from = one.from.and_then(|at| index.symbols.get(at)).map_or("", |symbol| symbol.name.as_str());
            writeln!(text, "  {:?} {} in {from}", one.kind, used.unwrap_or_default()).unwrap();
        }
    }

    let path = root.join("tests/shown/expected.txt");
    if std::env::var_os("ASMWAY_WRITE").is_some() {
        fs::write(&path, &text).unwrap();
    }
    let expected = fs::read_to_string(&path).unwrap();
    let differs = text.lines().zip(expected.lines()).position(|(found, expected)| found != expected);
    assert!(text == expected, "line {} is another one, found:\n{text}", differs.map_or(0, |at| at + 1));
}
