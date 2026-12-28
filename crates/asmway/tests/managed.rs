//! Bytecode, on builds that are kept beside their sources: `javac -g --release 17` and `jar cf`, and `dotnet build
//! -c Release` with an embedded PDB and `PathMap`.

use std::path::Path;
use std::process::Command;

fn asmway(args: &[&str]) -> std::io::Result<(Option<i32>, String)> {
    let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/managed");
    let output = Command::new(env!("CARGO_BIN_EXE_asmway")).args(args).current_dir(folder).output()?;
    Ok((output.status.code(), String::from_utf8_lossy(&output.stdout).into_owned()))
}

#[test]
fn boxing_and_an_allocation_that_appeared() {
    let (code, text) = asmway(&["diff", "before/box.jar", "after/box.jar"]).unwrap();
    assert_eq!(code, Some(1), "{text}");
    assert!(text.contains("+ 1 call to java.lang.Integer.valueOf(int) in the main loop"), "{text}");
    assert!(text.contains("+ 1 call to new java.util.ArrayList outside the loops"), "{text}");
    assert!(text.contains("Box.java:9"), "{text}");
}

#[test]
fn a_loop_with_the_names_of_its_variables() {
    let (code, text) = asmway(&["show", "after/box.jar", "Box.add", "--full"]).unwrap();
    assert_eq!(code, Some(0), "{text}");
    assert!(text.contains("leave if i >= values.length"), "{text}");
    assert!(text.contains("putstatic demo.Box.total"), "{text}");
}

#[test]
fn who_uses_a_field() {
    let (code, text) = asmway(&["refs", "after/box.jar", "Box.total"]).unwrap();
    assert_eq!(code, Some(0), "{text}");
    assert!(text.contains("read") && text.contains("write"), "{text}");
}

#[test]
fn boxing_that_appeared_in_an_assembly() {
    let (code, text) = asmway(&["diff", "before/box.dll", "after/box.dll"]).unwrap();
    assert_eq!(code, Some(1), "{text}");
    assert!(text.contains("+ 1 call to box System.Int32 in the main loop"), "{text}");
    assert!(text.contains("+ 1 call to new System.Collections.Generic.List<object> outside the loops"), "{text}");
    assert!(text.contains("Box.cs:12"), "{text}");
}

#[test]
fn an_assembly_with_the_names_of_its_variables() {
    let (code, text) = asmway(&["show", "after/box.dll", "Box.Add", "--full"]).unwrap();
    assert_eq!(code, Some(0), "{text}");
    assert!(text.contains("leave if i >= values.length"), "{text}");
    assert!(text.contains("stloc.0 seen"), "{text}");
}

#[test]
fn a_field_that_nothing_reads() {
    let (code, text) = asmway(&["unused", "unused/u.jar"]).unwrap();
    assert_eq!(code, Some(0), "{text}");
    for found in ["demo.U.never ", "demo.U.written ", "demo.U.dropped(int)"] {
        assert!(text.contains(found), "{text}");
    }
    for read in ["CONSTANT", "inherited", "demo.U.used"] {
        assert!(!text.contains(read), "{text}");
    }
}
