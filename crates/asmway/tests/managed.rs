//! JVM classes, on jars that are kept beside their sources: `javac -g --release 17` and `jar cf`.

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
