//! The findings of each case against the answers in `cases/<case>/`, on the files that `tools/build-cases.sh` makes.

// WHY: clippy lets only functions marked #[test] do this, not their helpers.
#![allow(clippy::panic, clippy::expect_used)]

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use asmway_core::fields::Fields;
use asmway_core::model::{Image, Lines};
use asmway_core::show::{Detail, show};
use asmway_core::{diff, load, report};

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// What the cases are built for: the file with the answer, the build and what belongs to it.
const TARGETS: [(&str, &str, Option<&str>); 3] = [
    ("expected.txt", "kernel.dll", Some("kernel.pdb")),
    ("expected-a64.txt", "a64/kernel.o", None),
    ("expected-wasm.txt", "wasm/kernel.wasm", None),
];

fn open(case: &str, side: &str, file: &str, pdb: Option<&str>) -> (Image, Lines) {
    let dir = root().join("target/cases").join(case).join(side);
    let read = |name: &str| {
        fs::read(dir.join(name)).unwrap_or_else(|e| panic!("{case}/{side}/{name}: {e}; run sh tools/build-cases.sh"))
    };
    let (file_bytes, debug) = (read(file), pdb.map(read));
    let image = load::load(&file_bytes, debug.as_deref()).unwrap_or_else(|e| panic!("{case}/{side}/{file}: {e:?}"));
    let lines = load::lines(&file_bytes, debug.as_deref(), &image).expect("the lines cannot be read");
    (image, lines)
}

/// Instructions of `kernel` that can be reached, which tell whether the compiler still makes the code that was read.
fn size(image: &Image) -> usize {
    let kernel = image.functions.iter().find(|f| f.name.as_deref() == Some("kernel")).expect("no function kernel");
    diff::body(image, kernel).cfg.insns.len()
}

/// What is not as the answers of the case say.
fn differences(case: &str) -> String {
    let mut wrong = String::new();
    for (answer, file, pdb) in TARGETS {
        let dir = root().join("cases").join(case);
        // WHY: Rust for AArch64 needs a target that is not installed with the toolchain.
        if answer == "expected-a64.txt" && dir.join("before.rs").exists() {
            continue;
        }
        let path = dir.join(answer);
        let expected = fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        let mut lines = expected.lines();
        let read_from = lines.next().unwrap_or_default().to_owned();
        let mut expected: Vec<&str> = lines.collect();
        expected.sort_unstable();

        let (old, new) = (open(case, "before", file, pdb), open(case, "after", file, pdb));
        let case = format!("{case}, {file}");
        let sizes = format!("instructions {} {}", size(&old.0), size(&new.0));
        let diffs = diff::diff((&old.0, &old.1), (&new.0, &new.1));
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
    wrong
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
    let next = AtomicUsize::new(0);
    let work = || {
        std::iter::from_fn(|| names.get(next.fetch_add(1, Ordering::Relaxed))).map(|case| differences(case)).collect()
    };
    let wrong: String = std::thread::scope(|scope| {
        let threads: Vec<_> = (0..8).map(|_| scope.spawn(work)).collect();
        threads
            .into_iter()
            .map(|thread| thread.join().unwrap_or_else(|e| std::panic::resume_unwind(e)))
            .collect::<Vec<String>>()
    })
    .concat();
    assert!(wrong.is_empty(), "{wrong}");
}

#[test]
fn inlined_loops_have_lines_of_their_own() {
    let (image, lines) = open("dispatch-two-inlined-loops", "before", "kernel.dll", Some("kernel.pdb"));
    let kernel = image.functions.iter().find(|f| f.name.as_deref() == Some("kernel")).unwrap();
    let text = show(&image, kernel, &diff::body(&image, kernel), &lines, &Fields::new(), Detail::Outline);
    for place in ["before.rs:5 in kernel::sum_bytes", "before.rs:14 in kernel::count_above"] {
        assert!(text.contains(&format!("  {place}, inlined at before.rs:24")), "{text}");
    }
}

/// Everything but the kernel is the same library code, so a finding there is a false one.
#[test]
fn the_same_file_has_no_findings() {
    let (image, lines) = open("vec-growth", "before", "kernel.dll", Some("kernel.pdb"));
    assert_eq!(diff::diff((&image, &lines), (&image, &lines)).iter().map(|d| d.findings.len()).sum::<usize>(), 0);
}
