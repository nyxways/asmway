//! `asmway waste` on this test program itself.
#![cfg(all(any(windows, target_os = "linux"), target_arch = "x86_64"))]

use std::hint::black_box;
use std::process::Command;

/// Fills a block that nothing reads, and one of which the first quarter is read.
#[inline(never)]
fn fills_two_blocks(count: usize) -> u64 {
    let mut lost = Vec::with_capacity(count);
    for at in 0..count {
        lost.push(at as u64);
    }
    black_box(lost.as_ptr());
    drop(lost);
    let mut read = Vec::with_capacity(count);
    for at in 0..count {
        read.push(black_box(at as u64));
    }
    black_box(&read).iter().take(count / 4).sum()
}

/// Also the program that the next test looks at.
#[test]
fn two_blocks() {
    assert_eq!(fills_two_blocks(128), (0..32).sum());
}

#[test]
fn what_nothing_reads() {
    let own = std::env::current_exe().unwrap();
    let done = Command::new(env!("CARGO_BIN_EXE_asmway"))
        .arg("waste")
        .arg(&own)
        .args(["fills_two_blocks", "--", "--exact", "two_blocks", "--test-threads=1"])
        .output()
        .unwrap();
    let (text, errors) = (String::from_utf8(done.stdout).unwrap(), String::from_utf8(done.stderr).unwrap());
    assert!(text.starts_with("heap: 2 blocks, 2,048 bytes written, 1,792 of them never read\n"), "{text}{errors}");
    assert!(text.contains(" 1,024     100.0 %  waste.rs:"), "{text}");
    assert!(text.contains("   768      75.0 %  waste.rs:"), "{text}");
    assert!(text.contains(" 1 of 1 block never read\n"), "{text}");
}
