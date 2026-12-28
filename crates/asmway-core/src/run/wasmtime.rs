//! Where the samples of a WebAssembly module that wasmtime runs are. The threads are stopped as for native programs, and
//! the module is compiled to a file beforehand, so that the machine code that runs is known: `wasmtime objdump
//! --addrmap` of the file says which offset in the module each part of it came from.

use std::collections::{BTreeMap, HashMap};

use crate::model::{Arch, Image};
use crate::run::calls::Paths;
use crate::run::eventpipe::Stop;
use crate::run::profile::Samples;
use crate::run::unwind::{At, Path, Table, Thread, Unwinder};

/// What stands for the machine code of wasmtime that is of no function of the module.
const OUTSIDE: &str = "wasm";
const PAGE: usize = 4096;
/// How much of a page is compared to find where the code was loaded.
const START: usize = 64;

/// The machine code of a compiled file: the `.text` of an ELF file of 64 bits.
fn text(file: &[u8]) -> Option<&[u8]> {
    let number = |at: usize, size: usize| {
        let mut bytes = [0; 8];
        bytes.get_mut(..size)?.copy_from_slice(file.get(at..at.checked_add(size)?)?);
        usize::try_from(u64::from_le_bytes(bytes)).ok()
    };
    if !file.starts_with(b"\x7fELF\x02\x01") {
        return None;
    }
    let (table, each, count, strings) = (number(0x28, 8)?, number(0x3a, 2)?, number(0x3c, 2)?, number(0x3e, 2)?);
    let header = |at: usize| table.checked_add(at.checked_mul(each)?);
    let names = number(header(strings)?.checked_add(24)?, 8)?;
    (0..count).find_map(|at| {
        let header = header(at)?;
        let name = file.get(names.checked_add(number(header, 4)?)?..)?;
        if !name.starts_with(b".text\0") {
            return None;
        }
        let start = number(header.checked_add(24)?, 8)?;
        file.get(start..start.checked_add(number(header.checked_add(32)?, 8)?)?)
    })
}

/// The address that the code of the file was loaded at: the one that the most copied pages agree on.
fn loaded(file: &[u8], copied: &BTreeMap<u64, Vec<u8>>) -> Option<u64> {
    let mut pages: HashMap<&[u8], u64> = HashMap::new();
    for (at, page) in text(file)?.chunks(PAGE).enumerate() {
        if let Some(start) = page.get(..START).filter(|start| start.iter().any(|&byte| byte != 0)) {
            pages.insert(start, (at * PAGE) as u64);
        }
    }
    let mut found: BTreeMap<u64, u32> = BTreeMap::new();
    for (&base, bytes) in copied {
        for (at, page) in bytes.chunks(PAGE).enumerate() {
            if let Some(offset) = page.get(..START).and_then(|start| pages.get(start))
                && let Some(base) = (base + (at * PAGE) as u64).checked_sub(*offset)
            {
                *found.entry(base).or_default() += 1;
            }
        }
    }
    found.into_iter().max_by_key(|&(_, count)| count).map(|(base, _)| base)
}

/// What `objdump` tells of the machine code.
#[derive(Default)]
struct Map {
    /// The offsets in the module by the offset in the code from which on they count.
    places: BTreeMap<u64, u64>,
    /// Where each function starts in the code.
    functions: Vec<u64>,
}

impl Map {
    fn read(objdump: &str, image: &Image) -> Option<Self> {
        let functions = &image.wasm.as_ref()?.functions;
        let mut map = Self::default();
        let mut last = 0;
        for line in objdump.lines() {
            let line = line.trim();
            if let Some((start, name)) = line.split_once(" wasm[0]::function[") {
                // Until the map says more, the code of a function is its start.
                let number: usize = name.split(']').next()?.parse().ok()?;
                last = u64::from_str_radix(start, 16).ok()?;
                map.places.insert(last, functions.get(number)?.1);
                map.functions.push(last);
            } else if let Some((_, offset)) = line.split_once("addrmap: 0x") {
                map.places.insert(last, u64::from_str_radix(offset.trim(), 16).ok()?);
            } else if let Some((address, _)) = line.split_once(':')
                && let Ok(address) = u64::from_str_radix(address, 16)
            {
                last = address;
            }
        }
        map.functions.sort_unstable();
        (!map.functions.is_empty()).then_some(map)
    }
}

/// What the watcher and wasmtime gave of one run.
pub struct Run<'a> {
    /// The compiled file, and what `objdump --addresses --addrmap` says of it.
    pub compiled: &'a [u8],
    pub objdump: &'a str,
    pub stops: &'a [Stop],
    /// Parts of the memory with code of no module, by their address.
    pub code: &'a BTreeMap<u64, Vec<u8>>,
}

/// The samples of the module `image`, by offset and as paths of calls. `modules` are the file names of those that
/// `unwinder` was given, by their numbers. `None`: the code of the compiled file was not found.
#[must_use]
pub fn read(
    run: &Run<'_>,
    image: &Image,
    mut unwinder: Unwinder,
    modules: &[(u64, String)],
) -> Option<(Samples, Paths)> {
    if image.arch != Arch::Wasm {
        return None;
    }
    let map = Map::read(run.objdump, image)?;
    let code = text(run.compiled)?;
    let base = loaded(run.compiled, run.code)?;
    // Each function is a module of its own, after those of the files. The last part is the code around them.
    let ends = map.functions.iter().skip(1).copied().chain([code.len() as u64]);
    let functions: Vec<(u64, u64)> = map.functions.iter().copied().zip(ends).filter(|(from, to)| from < to).collect();
    for (at, &(from, to)) in functions.iter().enumerate() {
        let bytes = usize::try_from(from).ok().zip(usize::try_from(to).ok()).and_then(|(from, to)| code.get(from..to));
        unwinder.add(modules.len() + at, base + from, to - from, bytes.map(Table::of_prologue));
    }
    let mut names = vec!["module".to_owned()];
    let number = |names: &mut Vec<String>, name: &str| {
        names.iter().position(|known| known == name).unwrap_or_else(|| {
            names.push(name.to_owned());
            names.len() - 1
        })
    };
    let mut samples = Samples::default();
    let mut found: BTreeMap<Vec<(usize, u64)>, (bool, u64)> = BTreeMap::new();
    for stop in run.stops {
        let thread = Thread { address: stop.address, registers: stop.registers, stack: &stop.stack };
        let path = unwinder.path(&thread);
        let mut places = Vec::new();
        for At { module, offset } in path.places {
            if let Some((_, name)) = modules.get(module) {
                places.push((number(&mut names, name), offset));
                continue;
            }
            let Some(&(from, _)) = functions.get(module - modules.len()) else { continue };
            if let Some((_, &offset)) = map.places.range(from..=from + offset).next_back() {
                places.push((0, offset));
            }
        }
        // What called the module is wasmtime, which says nothing about the module.
        if let Some(last) = places.iter().rposition(|&(module, _)| module == 0) {
            places.truncate(last + 1);
        }
        if places.is_empty() {
            places.push((number(&mut names, OUTSIDE), 0));
        }
        let one = found.entry(places).or_insert((path.whole, 0));
        one.1 += 1;
    }
    let mut paths = Paths::default();
    for (places, (_, count)) in found {
        match places.first() {
            Some(&(0, offset)) => *samples.at.entry(offset).or_default() += count,
            Some(&(module, _)) => *samples.elsewhere.entry(names.get(module)?.clone()).or_default() += count,
            None => {}
        }
        let places = places.into_iter().map(|(module, offset)| At { module, offset }).collect();
        let mut one = Paths::default();
        // The calls end where wasmtime called the module.
        one.add(&Path { places, whole: true, beyond: None }, Some(0), 0, &names);
        paths.merge_times(&one, count);
    }
    Some((samples, paths))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Wasm;

    /// An ELF file whose `.text` is two pages: `a` of `ret`s, and `b` 0x1000 behind it.
    fn compiled() -> Vec<u8> {
        let mut file = b"\x7fELF\x02\x01".to_vec();
        file.resize(0x40, 0);
        let names = b"\0.text\0";
        let text = vec![0xc3; 2 * PAGE];
        let (at_names, at_text) = (file.len(), file.len() + names.len());
        file.extend(names);
        file.extend(&text);
        let table = file.len();
        for (name, start, size) in [(0u32, at_names, names.len()), (1, at_text, text.len())] {
            let mut header = vec![0; 0x40];
            header[..4].copy_from_slice(&name.to_le_bytes());
            header[24..32].copy_from_slice(&(start as u64).to_le_bytes());
            header[32..40].copy_from_slice(&(size as u64).to_le_bytes());
            file.extend(header);
        }
        file[0x28..0x30].copy_from_slice(&(table as u64).to_le_bytes());
        (file[0x3a], file[0x3c], file[0x3e]) = (0x40, 2, 0);
        file
    }

    #[test]
    fn samples_are_put_on_offsets_of_the_module() {
        let wasm = Wasm { reached: Default::default(), types: Vec::new(), functions: vec![(0, 0x40), (0, 0x80)] };
        let image = Image { arch: Arch::Wasm, wasm: Some(wasm), ..Image::default() };
        let objdump = "00000000 wasm[0]::function[0]::a:\n       0: pushq %rbp\n       4: nop\n   \
                       ╰─╼ addrmap: 0x44\n00001000 wasm[0]::function[1]::b:\n      1000: nop\n";
        let code = [(0x5_0000, vec![0xc3; 2 * PAGE])].into();
        let stop = |address| Stop { address, registers: [0; 16], stack: Vec::new() };
        let stops = [stop(0x5_0006), stop(0x5_0004), stop(0x5_1000), stop(7)];
        let file = compiled();
        let run = Run { compiled: &file, objdump, stops: &stops, code: &code };
        let (samples, _) = read(&run, &image, Unwinder::default(), &[]).unwrap();
        assert_eq!(samples.at, [(0x44, 2), (0x80, 1)].into());
        assert_eq!(samples.elsewhere, [("wasm".to_owned(), 1)].into());
    }
}
