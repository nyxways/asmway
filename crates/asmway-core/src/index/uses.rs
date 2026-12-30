//! From the instructions, the data and the debug information to uses.

use super::{Index, Kind, Named, Source, Symbol, Use, UseKind};
use crate::a64;
use crate::bytecode::{self, Act};
use crate::load::LOWEST_FIXED;
use crate::model::{Arch, Class, Flow, Function, Image, Insn};
use crate::{isa, names, parallel};

pub(super) fn collect(index: &mut Index<'_>, named: &mut Named) {
    for file in 0..index.files.len() {
        let Some(source) = index.files.get(file).copied() else { continue };
        let first = index.uses.len();
        code(index, named, file, source.image);
        data(index, named, file, source.image);
        inlined(index, named, file, source);
        if let Some(own) = index.uses.get_mut(first..) {
            own.sort_by_key(|one| (one.address, one.kind));
        }
    }
}

/// In a damaged file every byte can be a start.
const MOST_STARTS: u32 = 1 << 12;

/// What the instructions of one function use: from where, which address and how.
struct Found {
    uses: Vec<(u64, u64, UseKind)>,
    unknown: u32,
}

fn code(index: &mut Index<'_>, named: &mut Named, file: usize, image: &Image) {
    let found = parallel::map(image.functions.len(), |at| image.functions.get(at).map(|function| of(image, function)));
    for (function, found) in image.functions.iter().zip(found) {
        let Some(found) = found else { continue };
        let from = index.at(file, function.address).map(|(symbol, _)| symbol);
        for (address, target, kind) in found.uses {
            add(index, named, image, Use { kind, file, address, from, to: None, target, called_at: None });
        }
        if let Some(from) = from {
            index.unknown.resize(index.unknown.len().max(from + 1), 0);
            if let Some(count) = index.unknown.get_mut(from) {
                *count += found.unknown;
            }
        }
    }
}

fn of(image: &Image, function: &Function) -> Found {
    let mut found = Found { uses: Vec::new(), unknown: 0 };
    let insns = isa::decode(image, function);
    for insn in &insns {
        found.add(image, function, insn);
    }
    if image.arch.is_bytecode() {
        handled(&mut found, image, function, &insns);
    }
    if image.arch.is_native() {
        for insn in unreached(image, function, &insns) {
            found.add(image, function, &insn);
        }
    }
    found
}

impl Found {
    fn add(&mut self, image: &Image, function: &Function, insn: &Insn) {
        match insn.flow {
            Flow::Call(Some(target))
            | Flow::LastCall(Some(target))
            | Flow::TailCall(Some(target))
            | Flow::TailBranch(target) => self.uses.push((insn.address, target, UseKind::Call)),
            _ => {
                // One through a table reads the table.
                if let Flow::Call(None) | Flow::LastCall(None) | Flow::TailCall(None) = insn.flow {
                    self.unknown += 1;
                }
                if let Some(target) = target(image, function, insn) {
                    let kind = match insn.facts.mem {
                        Some(mem) if mem.read && mem.write => UseKind::Update,
                        Some(mem) if mem.write => UseKind::Write,
                        Some(_) => UseKind::Read,
                        None => UseKind::Address,
                    };
                    self.uses.push((insn.address, target, kind));
                }
            }
        }
    }
}

/// The calls, fields and method addresses of the operations that no jump of the method leads to: its handlers.
fn handled(found: &mut Found, image: &Image, function: &Function, reached: &[Insn]) {
    for op in bytecode::ops(image, function) {
        if reached.binary_search_by_key(&op.address, |insn| insn.address).is_ok() {
            continue;
        }
        let used = match op.act {
            Act::Call { target: Some(target), .. } => Some((target, UseKind::Call)),
            Act::Field { address, write, .. } => Some((address, if write { UseKind::Write } else { UseKind::Read })),
            Act::MethodRef { address, .. } => Some((address, UseKind::Address)),
            _ => None,
        };
        found.uses.extend(used.map(|(target, kind)| (op.address, target, kind)));
    }
}

/// Instructions that no path from the start of the function leads to, such as the cleanup that only the unwinder jumps to.
/// Between them can be tables, whose bytes look like any instruction. So of what follows from one address, only calls and
/// jumps to the start of a function count, and nothing where a byte is no instruction.
fn unreached(image: &Image, function: &Function, reached: &[Insn]) -> Vec<Insn> {
    let own = function.address..function.address.saturating_add(function.size);
    let is_start = |target: u64| {
        image.functions.binary_search_by_key(&target, |f| f.address).is_ok() || image.name_at(target).is_some()
    };
    let mut found: Vec<Insn> = Vec::new();
    gaps(image, function, reached, |insns| {
        let broken = insns.iter().any(|insn| insn.flow == Flow::Stop && insn.facts.class == Class::Other);
        found.extend(insns.into_iter().filter(|insn| {
            !broken
                && match insn.flow {
                    Flow::Call(target) | Flow::LastCall(target) => target.is_some_and(is_start),
                    Flow::TailCall(Some(target)) | Flow::TailBranch(target) => {
                        !own.contains(&target) && is_start(target)
                    }
                    _ => false,
                }
        }));
    });
    found
}

/// What the bytes between the reached instructions would be as instructions, those that follow from one address together.
pub(super) fn gaps(image: &Image, function: &Function, reached: &[Insn], mut each: impl FnMut(Vec<Insn>)) {
    let end = function.address.saturating_add(function.size);
    let mut next = function.address;
    let mut starts = 0;
    for stop in
        reached.iter().map(|insn| (insn.address, insn.address.saturating_add(insn.len.into()))).chain([(end, end)])
    {
        while next < stop.0 && starts < MOST_STARTS {
            starts += 1;
            // Its jumps to the rest of the function seem to leave it.
            let part = Function { address: next, size: stop.0 - next, name: None };
            let insns = isa::decode(image, &part);
            // One that jumps ahead leaves a hole, where the next part starts.
            for insn in &insns {
                if insn.address != next {
                    break;
                }
                next = next.saturating_add(insn.len.max(1).into());
            }
            next = next.max(part.address.saturating_add(1));
            each(insns);
        }
        next = next.max(stop.1);
    }
}

/// The address in the data or the code that the instruction uses, where it is the same in every run.
pub(crate) fn target(image: &Image, function: &Function, insn: &Insn) -> Option<u64> {
    let target = match image.arch {
        Arch::Wasm | Arch::Dxil | Arch::SpirV => return None,
        Arch::Jvm | Arch::Cil => match bytecode::op(image, function, insn.address)?.act {
            Act::Field { address, .. } | Act::MethodRef { address, .. } => address,
            _ => return None,
        },
        Arch::Aarch64 => a64::address_of(image, function, insn.address)?,
        Arch::X86_64 => match (insn.facts.mem, insn.facts.sets) {
            // With an index it is an element of what starts there.
            (Some(mem), _) if mem.base.is_none() => mem.disp.cast_unsigned(),
            (None, Some(sum)) if sum.base.is_none() && sum.index.is_none() => {
                let value = sum.disp.cast_unsigned();
                // A `lea` makes an address. A `mov` makes any number.
                if insn.facts.class != Class::IntAdd && !is_address(image, insn, value) {
                    return None;
                }
                value
            }
            _ => return None,
        },
    };
    // A jump table is a part of the function's own code.
    let own = function.address..function.address.saturating_add(function.size);
    (!own.contains(&target) || target == function.address).then_some(target)
}

/// Whether the constant in an instruction is an address: the linker was told to put one there, or the program is loaded
/// where it wants to be and something with a name starts there.
fn is_address(image: &Image, insn: &Insn, value: u64) -> bool {
    let first = image.pointers.partition_point(|&place| place < insn.address);
    let end = insn.address.saturating_add(insn.len.into());
    if image.pointers.get(first).is_some_and(|&place| place < end) {
        return true;
    }
    image.segments.first().is_some_and(|segment| segment.address >= LOWEST_FIXED)
        && (image.functions.binary_search_by_key(&value, |f| f.address).is_ok()
            || image.variables.binary_search_by_key(&value, |v| v.address).is_ok())
}

/// The addresses that data holds: tables of functions, pointers to other data.
fn data(index: &mut Index<'_>, named: &mut Named, file: usize, image: &Image) {
    for &address in &image.pointers {
        let at = image.segments.partition_point(|s| s.address <= address).checked_sub(1);
        if at.and_then(|at| image.segments.get(at)).is_none_or(|segment| segment.executable) {
            continue;
        }
        let Some(bytes) = image.read(address, 8).and_then(<[u8]>::first_chunk) else { continue };
        let from = index.at(file, address).map(|(symbol, _)| symbol);
        let (kind, target) = (UseKind::Address, u64::from_le_bytes(*bytes));
        add(index, named, image, Use { kind, file, address, from, to: None, target, called_at: None });
    }
}

/// Adds the use when its target is in the file or has a name.
fn add(index: &mut Index<'_>, named: &mut Named, image: &Image, mut one: Use) {
    if let Some((symbol, _)) = index.at(one.file, one.target) {
        one.to = Some(symbol);
    } else if let Some(raw) = image.name_at(one.target) {
        let symbol = outside(index, named, raw);
        one.to = Some(symbol);
        // What is read from a slot of the linker is the address of what it names, and nobody reads the bytes of a function.
        let is_function = index.symbols.get(symbol).is_some_and(|symbol| symbol.kind == Kind::Function);
        if one.kind == UseKind::Read && (is_function || image.read(one.target, 1).is_some()) {
            one.kind = UseKind::Address;
        }
    } else if image.read(one.target, 1).is_none() {
        return;
    }
    index.uses.push(one);
}

/// The symbol that a file names without having it: the definition in any of the files, or one from outside.
fn outside(index: &mut Index<'_>, named: &mut Named, raw: &str) -> usize {
    let plain = raw.strip_prefix("__imp_").unwrap_or(raw);
    // ELF writes the version of a symbol after it.
    let plain = plain.split_once('@').filter(|_| !plain.starts_with('?')).map_or(plain, |(name, _)| name);
    if let Some(known) = named.first(plain) {
        return known;
    }
    let name = names::display(plain);
    index.add(named, Symbol { kind: Kind::Outside, raw: Some(plain.to_owned()), name, plain: None, at: Vec::new() })
}

/// The copies of inlined functions, from the debug information. One for each place of the source that calls them.
fn inlined(index: &mut Index<'_>, named: &mut Named, file: usize, source: Source<'_>) {
    let lines = source.lines;
    // By `Lines::functions`.
    let mut symbols: Vec<Option<usize>> = vec![None; lines.functions.len()];
    let mut seen = std::collections::HashSet::new();
    for range in lines.ranges.iter() {
        let Some((from, _)) = index.at(file, range.address) else { continue };
        for (inner, outer) in range.frames.iter().zip(range.frames.iter().skip(1)) {
            let Some(function) = inner.function else { continue };
            let Some(raw) = lines.functions.get(function) else { continue };
            let called_at = outer.file.map(|at| (at, outer.line));
            if !seen.insert((from, function, called_at)) {
                continue;
            }
            let known = symbols.get(function).copied().flatten();
            let to = known.unwrap_or_else(|| {
                let name = names::display(raw);
                named.first(raw).or_else(|| named.shown.get(&name).copied()).unwrap_or_else(|| {
                    index.add(
                        named,
                        Symbol { kind: Kind::Inlined, raw: Some(raw.clone()), name, plain: None, at: Vec::new() },
                    )
                })
            });
            if let Some(symbol) = symbols.get_mut(function) {
                *symbol = Some(to);
            }
            index.uses.push(Use {
                kind: UseKind::Inlined,
                file,
                address: range.address,
                from: Some(from),
                to: Some(to),
                target: range.address,
                called_at,
            });
        }
    }
}
