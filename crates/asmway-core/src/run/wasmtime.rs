//! Samples of a WebAssembly module that wasmtime runs: its guest profiler gives places in the machine code that it made,
//! and `wasmtime objdump --addrmap` of that code says which offset in the module each of them came from.
//!
//! WHY: the guest profiler takes a sample where a function starts or a loop turns, so the share of a loop is told, but
//! not which of its instructions took the time.

use std::collections::{BTreeMap, HashMap};

use serde::Deserialize;

use crate::model::{Arch, Image};
use crate::run::calls::Paths;
use crate::run::profile::Samples;
use crate::run::unwind::{At, Path};

#[derive(Deserialize)]
struct Output {
    threads: Vec<Thread>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Thread {
    frame_table: FrameTable,
    stack_table: StackTable,
    samples: Stacks,
}

#[derive(Deserialize)]
struct FrameTable {
    address: Vec<Option<i64>>,
}

#[derive(Deserialize)]
struct StackTable {
    prefix: Vec<Option<usize>>,
    frame: Vec<usize>,
}

#[derive(Deserialize)]
struct Stacks {
    stack: Vec<Option<usize>>,
}

/// The offsets in the module by the address of the machine code that starts there.
fn places(objdump: &str, image: &Image) -> Option<BTreeMap<u64, u64>> {
    let functions = &image.wasm.as_ref()?.functions;
    let mut places = BTreeMap::new();
    let mut last = 0;
    for line in objdump.lines() {
        let line = line.trim();
        if let Some((start, name)) = line.split_once(" wasm[0]::function[") {
            // Until the map says more, the code of a function is its start.
            let number: usize = name.split(']').next()?.parse().ok()?;
            let start = u64::from_str_radix(start, 16).ok()?;
            places.insert(start, functions.get(number)?.1);
            last = start;
        } else if let Some((_, offset)) = line.split_once("addrmap: 0x") {
            places.insert(last, u64::from_str_radix(offset.trim(), 16).ok()?);
        } else if let Some((address, _)) = line.split_once(':')
            && let Ok(address) = u64::from_str_radix(address, 16)
        {
            last = address;
        }
    }
    (!places.is_empty()).then_some(places)
}

/// The check at the head of a loop is at its `loop`, which stands before the loop: its samples go to the first
/// instruction in it.
fn inside(image: &Image, offset: u64) -> u64 {
    // `loop` and what it gives, in one byte.
    match image.read(offset, 2) {
        Some([0x03, 0x40 | 0x7b..=0x7f]) => offset + 2,
        _ => offset,
    }
}

/// The samples of the module `image`, by offset and as paths of calls. `None`: the texts are not of those two.
#[must_use]
pub fn read(profile: &[u8], objdump: &str, image: &Image) -> Option<(Samples, Paths)> {
    if image.arch != Arch::Wasm {
        return None;
    }
    let output: Output = serde_json::from_slice(profile).ok()?;
    let places = places(objdump, image)?;
    let names = ["module".to_owned()];
    let (mut samples, mut paths) = (Samples::default(), Paths::default());
    for thread in &output.threads {
        let mut counts: HashMap<usize, u64> = HashMap::new();
        for &stack in thread.samples.stack.iter().flatten() {
            *counts.entry(stack).or_default() += 1;
        }
        let mut counts: Vec<_> = counts.into_iter().collect();
        counts.sort_unstable();
        for (stack, count) in counts {
            let mut found = Vec::new();
            let mut next = Some(stack);
            // A stack stands after the one that it is on top of.
            while let Some(at) = next {
                let address = thread.stack_table.frame.get(at).and_then(|&frame| thread.frame_table.address.get(frame));
                if let Some(address) = address.copied().flatten().and_then(|address| u64::try_from(address).ok()) {
                    // What a caller continues at is after its call.
                    let address = address.saturating_sub(u64::from(!found.is_empty()));
                    if let Some(offset) = places.range(..=address).next_back().map(|(_, &offset)| inside(image, offset))
                    {
                        found.push(At { module: 0, offset });
                    }
                }
                next = thread.stack_table.prefix.get(at).copied().flatten().filter(|&below| below < at);
            }
            let Some(&At { offset, .. }) = found.first() else { continue };
            *samples.at.entry(offset).or_default() += count;
            let mut one = Paths::default();
            one.add(&Path { places: found, whole: true, beyond: None }, Some(0), 0, &names);
            paths.merge_times(&one, count);
        }
    }
    Some((samples, paths))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Wasm;

    #[test]
    fn samples_are_put_on_offsets_of_the_module() {
        let wasm = Wasm { reached: Default::default(), types: Vec::new(), functions: vec![(0, 0x40), (0, 0x80)] };
        let image = Image { arch: Arch::Wasm, wasm: Some(wasm), ..Image::default() };
        let objdump = "00000000 wasm[0]::function[0]::a:\n       0: pushq %rbp\n       4: nop\n   \
                       ╰─╼ addrmap: 0x44\n00000010 wasm[0]::function[1]::b:\n      10: nop\n";
        // The second stack is `a` called from `b`.
        let profile = br#"{"threads":[{"frameTable":{"address":[6,16,null]},"stackTable":{"prefix":[null,0],
            "frame":[1,0]},"samples":{"stack":[1,1,0,null]}}]}"#;
        let (samples, _) = read(profile, objdump, &image).unwrap();
        assert_eq!(samples.at, [(0x44, 2), (0x80, 1)].into());
        assert!(read(profile, "", &image).is_none());
    }
}
