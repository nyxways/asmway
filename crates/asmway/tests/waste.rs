//! `asmway waste` on this test program itself.
#![cfg(all(any(windows, target_os = "linux"), target_arch = "x86_64"))]
// WHY: also what the tests share is only run by tests.
#![allow(clippy::unwrap_used)]

use std::hint::black_box;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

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

/// Another thread uses what this one makes.
#[inline(never)]
fn hands_over() -> u64 {
    let made: Vec<u64> = (0..64).map(|at| black_box(at) + 1).collect();
    std::thread::spawn(move || made.iter().sum()).join().unwrap()
}

#[test]
fn two_threads() {
    assert_eq!(hands_over(), 65 * 32);
}

/// Copies what it was given, and nothing uses the copy.
#[inline(never)]
fn copies(from: &[u64]) {
    let first = from.to_vec();
    let second = black_box(&first).clone();
    black_box(second.as_ptr());
}

#[test]
fn only_copied() {
    copies(&black_box([7; 32]));
}

const PLACE: usize = 64;

type Own = [AtomicU64; PLACE];

/// Memory of the program itself.
#[inline(never)]
extern "C" fn takes(_: usize, size: usize) -> &'static Own {
    static OWN: Own = [const { AtomicU64::new(0) }; PLACE];
    assert!(black_box(size) <= PLACE * 8);
    &OWN
}

#[inline(never)]
extern "C" fn gives(block: &Own) {
    black_box(block);
}

#[inline(never)]
fn uses_its_own() {
    let block = takes(black_box(1), black_box(80));
    for (at, place) in (0..).zip(block.iter().take(10)) {
        place.store(at, Ordering::Relaxed);
    }
    gives(block);
}

#[test]
fn own_allocator() {
    uses_its_own();
}

fn waste(function: &str, test: &str, options: &[&str]) -> String {
    let done = Command::new(env!("CARGO_BIN_EXE_asmway"))
        .arg("waste")
        .arg(std::env::current_exe().unwrap())
        .arg(function)
        .args(options)
        .args(["--", "--exact", test, "--test-threads=1"])
        .output()
        .unwrap();
    String::from_utf8(done.stdout).unwrap() + &String::from_utf8(done.stderr).unwrap()
}

#[test]
fn what_another_thread_reads() {
    let text = waste("waste::hands_over", "two_threads", &["--threads"]);
    let own = text.split("\n").find(|line| line.contains("waste.rs:") && line.contains(" 512 "));
    assert!(own.is_none() && text.starts_with("heap: ") && !text.contains("other threads"), "{text}");
}

#[test]
fn a_copy_of_a_copy() {
    let text = waste("waste::copies", "only_copied", &[]);
    assert!(text.starts_with("heap: 2 blocks, 512 bytes written, "), "{text}");
    assert!(text.contains(" 256     100.0 %  waste.rs:"), "{text}");
    // What was copied last is still in registers that can have a result.
    assert!(text.contains(" bytes only copied"), "{text}");
}

#[test]
fn an_allocator_by_name() {
    let text = waste("uses_its_own", "own_allocator", &["--alloc", "waste::takes:2", "--free", "waste::gives"]);
    assert!(text.starts_with("heap: 1 block, 80 bytes written, 80 of them never read\n"), "{text}");
}

#[test]
fn what_nothing_reads() {
    let text = waste("fills_two_blocks", "two_blocks", &[]);
    assert!(text.starts_with("heap: 2 blocks, 2,048 bytes written, 1,792 of them never read\n"), "{text}");
    assert!(text.contains(" 1,024     100.0 %  waste.rs:"), "{text}");
    assert!(text.contains("   768      75.0 %  waste.rs:"), "{text}");
    assert!(text.contains(" 1 of 1 block never read\n"), "{text}");
}
