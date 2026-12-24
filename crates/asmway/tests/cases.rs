//! The findings of each case against `cases/<case>/expected.txt`, on the files that `tools/build-cases.sh` makes.

// WHY: clippy lets only functions marked #[test] do this, not their helpers.
#![allow(clippy::panic, clippy::expect_used)]

use std::fs;
use std::path::{Path, PathBuf};

use asmway_core::{diff, load, model::Image, report};

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn open(case: &str, side: &str) -> Image {
    let dir = root().join("target/cases").join(case).join(side);
    let read = |name: &str| {
        fs::read(dir.join(name)).unwrap_or_else(|e| panic!("{case}/{side}/{name}: {e}; run sh tools/build-cases.sh"))
    };
    load::load(&read("kernel.dll"), Some(&read("kernel.pdb"))).unwrap_or_else(|e| panic!("{case}/{side}: {e:?}"))
}

/// Instructions of `kernel` that can be reached, which tell whether the compiler still makes the code that was read.
fn size(image: &Image) -> usize {
    let kernel = image.functions.iter().find(|f| f.name.as_deref() == Some("kernel")).expect("no function kernel");
    diff::body(image, kernel).cfg.insns.len()
}

#[test]
fn cases_have_their_findings() {
    let mut names: Vec<_> = fs::read_dir(root().join("cases"))
        .unwrap()
        .map(|e| e.unwrap())
        .filter(|e| e.file_type().unwrap().is_dir())
        .map(|e| e.file_name().into_string().unwrap())
        .collect();
    names.sort();
    assert!(!names.is_empty());
    let mut wrong = String::new();
    for case in &names {
        let expected = fs::read_to_string(root().join("cases").join(case).join("expected.txt")).unwrap();
        let mut lines = expected.lines();
        let read_from = lines.next().unwrap_or_default().to_owned();
        let mut expected: Vec<&str> = lines.collect();
        expected.sort_unstable();

        let (old, new) = (open(case, "before"), open(case, "after"));
        let sizes = format!("instructions {} {}", size(&old), size(&new));
        let diffs = diff::diff(&old, &new);
        let kernel = diffs.iter().find(|d| d.new_name.as_deref() == Some("kernel")).expect("kernel is not paired");
        let mut found: Vec<String> = kernel.findings.iter().map(report::line).collect();
        found.sort_unstable();

        if sizes != read_from {
            wrong += &format!("\n{case}: the machine code is not the one that was read: {sizes}, not {read_from}\n");
        }
        if found != expected {
            wrong += &format!(
                "\n{case}\n  expected:\n    {}\n  found:\n    {}\n",
                expected.join("\n    "),
                found.join("\n    ")
            );
        }
    }
    assert!(wrong.is_empty(), "{wrong}");
}

/// Everything but the kernel is the same library code, so a finding there is a false one.
#[test]
fn the_same_file_has_no_findings() {
    let image = open("vec-growth", "before");
    assert_eq!(diff::diff(&image, &image).iter().map(|d| d.findings.len()).sum::<usize>(), 0);
}
