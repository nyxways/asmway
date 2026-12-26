//! `asmway name --from` on two builds of a case that `tools/build-cases.sh` makes.

use std::fs;
use std::path::Path;
use std::process::Command;

#[test]
fn names_go_to_the_next_build() {
    let cases = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/cases/spill");
    let folder = Path::new(env!("CARGO_TARGET_TMPDIR")).join("carry");
    let _ = fs::remove_dir_all(&folder);
    fs::create_dir_all(&folder).unwrap();
    for (side, file) in [("before", "old.dll"), ("after", "new.dll")] {
        fs::copy(cases.join(side).join("kernel.dll"), folder.join(file)).unwrap();
    }
    let name = |args: &[&str]| {
        let done =
            Command::new(env!("CARGO_BIN_EXE_asmway")).arg("name").args(args).current_dir(&folder).output().unwrap();
        (done.status.success(), String::from_utf8(done.stdout).unwrap())
    };
    assert!(!name(&["new.dll", "--from", "old.dll"]).0);
    assert!(name(&["old.dll", "kernel", "sums", "--note", "the hot one"]).0);
    assert_eq!(name(&["new.dll", "--from", "old.dll"]), (true, "carried: 1\n".to_owned()));
    assert_eq!(fs::read_to_string(folder.join("new.notes")).unwrap(), "kernel  sums  the hot one\n");
    // Again, there is nothing left to do.
    assert_eq!(name(&["new.dll", "--from", "old.dll"]), (true, "carried: 0\n".to_owned()));
}
