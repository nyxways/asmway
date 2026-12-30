//! Functions that no table of the file has: small ones without a symbol, that call nothing and so need no unwind data.
//! Calls to them and pointers to them say where they start.

use std::collections::{BTreeMap, BTreeSet};
use std::ops::Range;

use crate::index::target;
use crate::model::{Arch, Class, Flow, Function, Image, Insn};
use crate::{isa, parallel};

/// The functions found by one round can lead to more.
const MOST_ROUNDS: usize = 16;

/// Adds them to the functions of the image. `parts` is code that belongs to a function which is somewhere else.
/// `jumps`: a jump to code of no function is a call too, as all parts of functions are known.
pub(super) fn add(image: &mut Image, parts: &[Range<u64>], jumps: bool) {
    let mut free: Vec<Free> = image.segments.iter().filter(|segment| segment.executable).map(Free::new).collect();
    let functions = image.functions.iter().map(|f| f.address..f.address.saturating_add(f.size.max(1)));
    let named = image.names.keys().map(|&address| address..address.saturating_add(1));
    for taken in functions.chain(named).chain(parts.iter().cloned()) {
        free.iter_mut().for_each(|free| free.take(&taken));
    }

    let mut wanted: BTreeSet<u64> =
        image.pointers.iter().filter_map(|&place| pointer(image, place)).filter(|&to| is_free(&free, to)).collect();
    // From where to where, as far as the bytes alone tell.
    let mut uses: Vec<(u64, u64)> = free.iter().flat_map(|free| free.uses(image)).collect();
    for _ in 0..MOST_ROUNDS {
        // The function that each comes from, when it is known already.
        let mut from: BTreeMap<u64, &Function> = BTreeMap::new();
        uses.retain(|&(place, _)| {
            let function = holder(&image.functions, place);
            from.extend(function.map(|function| (function.address, function)));
            function.is_none()
        });
        let from: Vec<&Function> = from.into_values().collect();
        let found = parallel::map(from.len(), |at| from.get(at).map(|function| used(image, function, jumps)));
        wanted.extend(found.into_iter().flatten().flatten().filter(|&to| is_free(&free, to)));

        let starts: Vec<u64> = std::mem::take(&mut wanted).into_iter().collect();
        let mut new = Vec::new();
        for (at, &address) in starts.iter().enumerate() {
            let Some(room) = free.iter().find_map(|free| free.room(address)) else { continue };
            let end = starts.get(at + 1).map_or(room, |&next| room.min(next));
            let size = size(image, &Function { address, size: end - address, name: None });
            new.extend(size.map(|size| Function { address, size, name: None }));
        }
        if new.is_empty() {
            break;
        }
        for function in &new {
            let taken = function.address..function.address.saturating_add(function.size);
            free.iter_mut().for_each(|free| free.take(&taken));
        }
        image.functions.extend(new);
        image.functions.sort_unstable_by_key(|function| function.address);
    }
}

/// Which bytes of a segment are in nothing that is known.
struct Free {
    start: u64,
    bytes: Vec<bool>,
}

impl Free {
    fn new(segment: &crate::model::Segment) -> Self {
        Self { start: segment.address, bytes: vec![true; segment.bytes.len()] }
    }

    fn offset(&self, address: u64) -> Option<usize> {
        usize::try_from(address.checked_sub(self.start)?).ok()
    }

    fn take(&mut self, taken: &Range<u64>) {
        let from = self.offset(taken.start.max(self.start)).unwrap_or(0).min(self.bytes.len());
        let to = self.offset(taken.end).unwrap_or(0).min(self.bytes.len());
        self.bytes.get_mut(from..to).unwrap_or_default().fill(false);
    }

    fn has(&self, address: u64) -> bool {
        self.offset(address).and_then(|at| self.bytes.get(at)).copied().unwrap_or(false)
    }

    /// The end of what is free from the address on.
    fn room(&self, address: u64) -> Option<u64> {
        let rest = self.bytes.get(self.offset(address)?..)?;
        let count = rest.iter().take_while(|free| **free).count();
        (count > 0).then(|| address.saturating_add(count as u64))
    }

    /// Where the bytes look like a use of a free address, and that address. An instruction of x86-64 has the distance
    /// from its end in 4 bytes, wherever it starts.
    fn uses(&self, image: &Image) -> Vec<(u64, u64)> {
        let Some(code) = image.segments.iter().find(|segment| segment.address == self.start) else { return Vec::new() };
        let mut uses = Vec::new();
        let mut add = |at: usize, to: u64| {
            if self.has(to) {
                uses.push((self.start.saturating_add(at as u64), to));
            }
        };
        match image.arch {
            Arch::X86_64 => {
                for (at, bytes) in code.bytes.windows(4).enumerate() {
                    let distance = bytes.first_chunk().map_or(0, |bytes| i32::from_le_bytes(*bytes));
                    let end = self.start.wrapping_add(at as u64 + 4);
                    add(at, end.wrapping_add_signed(distance.into()));
                    // A jump with the distance in one byte.
                    if let &[0x70..=0x7f | 0xeb, distance, ..] = bytes {
                        add(at, (end - 2).wrapping_add_signed(distance.cast_signed().into()));
                    }
                }
            }
            Arch::Aarch64 => {
                for (at, word) in code.bytes.as_chunks::<4>().0.iter().enumerate() {
                    let word = u32::from_le_bytes(*word);
                    // bl
                    if word >> 26 == 0b10_0101 {
                        let distance = i64::from((word << 6).cast_signed() >> 6) * 4;
                        let here = self.start.wrapping_add(at as u64 * 4);
                        add(at * 4, here.wrapping_add_signed(distance));
                    }
                }
            }
            Arch::Wasm | Arch::Jvm | Arch::Cil | Arch::Dxil | Arch::SpirV => {}
        }
        uses
    }
}

fn is_free(free: &[Free], address: u64) -> bool {
    free.iter().any(|free| free.has(address))
}

/// The address that data holds.
fn pointer(image: &Image, place: u64) -> Option<u64> {
    let at = image.segments.partition_point(|segment| segment.address <= place).checked_sub(1)?;
    image.segments.get(at).filter(|segment| !segment.executable)?;
    Some(u64::from_le_bytes(*image.read(place, 8)?.first_chunk()?))
}

fn holder(functions: &[Function], address: u64) -> Option<&Function> {
    let at = functions.partition_point(|function| function.address <= address).checked_sub(1)?;
    functions.get(at).filter(|function| address - function.address < function.size)
}

/// The addresses that the function calls, or takes of code.
fn used(image: &Image, function: &Function, jumps: bool) -> Vec<u64> {
    let of = |insn: &Insn| match insn.flow {
        Flow::Call(to) | Flow::LastCall(to) => to,
        Flow::TailCall(to) if jumps => to,
        Flow::TailBranch(to) if jumps => Some(to),
        Flow::Next if insn.facts.mem.is_none() => target(image, function, insn),
        _ => None,
    };
    isa::decode(image, function).iter().filter_map(of).collect()
}

/// Up to the last instruction that can be reached. `None`: it is no code.
fn size(image: &Image, room: &Function) -> Option<u64> {
    let insns = isa::decode(image, room);
    let is_broken = |insn: &Insn| insn.flow == Flow::Stop && insn.facts.class == Class::Other;
    if insns.first()?.flow == Flow::Stop || insns.iter().any(is_broken) {
        return None;
    }
    let end = |insn: &Insn| insn.address.saturating_add(insn.len.into());
    // The next function, with the padding before it, that this one jumps to.
    let next = insns.windows(2).find_map(|pair| {
        let [one, next] = pair else { return None };
        let between = usize::try_from(next.address.checked_sub(end(one))?).ok()?;
        let bytes = image.read(end(one), between).filter(|_| image.arch == Arch::X86_64)?;
        let padding = bytes.iter().take_while(|&&byte| byte == 0xcc).count() as u64;
        (padding > 0 && end(one).saturating_add(padding).is_multiple_of(16)).then_some(one)
    });
    next.or(insns.last()).map(|last| end(last) - room.address)
}

#[cfg(test)]
mod tests {
    use iced_x86::code_asm::*;

    use super::*;
    use crate::model::Segment;

    const CODE: u64 = 0x1000;
    const DATA: u64 = 0x8000;

    /// `main` at the start, which a table has, and then code that none has, at multiples of 0x10.
    fn image(main: impl Fn(&mut CodeAssembler), rest: &[&[u8]]) -> Image {
        let mut a = CodeAssembler::new(64).unwrap();
        main(&mut a);
        let mut code = a.assemble(CODE).unwrap();
        let size = code.len() as u64;
        code.resize(0x40, 0xcc);
        for one in rest {
            code.extend(*one);
            code.resize(code.len().next_multiple_of(0x10), 0xcc);
        }
        Image {
            functions: vec![Function { address: CODE, size, name: Some("main".to_owned()) }],
            segments: vec![
                Segment { address: CODE, bytes: code, executable: true, writable: false },
                Segment { address: DATA, bytes: 0x1060_u64.to_le_bytes().to_vec(), executable: false, writable: false },
            ],
            ..Image::default()
        }
    }

    fn found(mut image: Image, parts: &[Range<u64>], jumps: bool) -> Vec<(u64, u64)> {
        add(&mut image, parts, jumps);
        image.functions.iter().skip(1).map(|function| (function.address, function.size)).collect()
    }

    /// mov eax, ecx; ret
    const LEAF: &[u8] = &[0x89, 0xc8, 0xc3];

    #[test]
    fn what_is_called_or_pointed_to() {
        // jmp 0x1070, from 0x1050
        let jump: &[u8] = &[0xe9, 0x1b, 0, 0, 0];
        let calls = |a: &mut CodeAssembler| {
            a.call(0x1040).unwrap();
            a.lea(rax, qword_ptr(0x1050)).unwrap();
            a.ret().unwrap();
        };
        let with_data = |mut image: Image| {
            image.pointers = vec![DATA];
            image
        };
        let all = [LEAF, jump, LEAF, LEAF, LEAF];
        // What only the second one leads to is found through it, and what nothing leads to is not.
        assert_eq!(
            found(with_data(image(calls, &all)), &[], true),
            [(0x1040, 3), (0x1050, 5), (0x1060, 3), (0x1070, 3)]
        );
        assert_eq!(found(image(calls, &all), &[], false), [(0x1040, 3), (0x1050, 5)]);
    }

    #[test]
    fn what_is_no_function() {
        let calls = |a: &mut CodeAssembler| {
            a.call(0x1040).unwrap();
            a.call(0x1050).unwrap();
            // The bytes of a call in the constant of another instruction.
            a.mov(rax, 0x0000_0044_e800_0000_i64).unwrap();
            a.ret().unwrap();
        };
        // Padding, and bytes that are no instruction.
        assert_eq!(found(image(calls, &[&[0xcc], &[0x06], LEAF]), &[], true), []);
        // A part of another function, and a name that is known.
        let main = |a: &mut CodeAssembler| {
            a.call(0x1040).unwrap();
            a.jmp(0x1050).unwrap();
        };
        assert_eq!(found(image(main, &[LEAF, LEAF]), std::slice::from_ref(&(0x1050..0x1053)), true), [(0x1040, 3)]);
        let mut named = image(main, &[LEAF, LEAF]);
        named.names.insert(0x1040, "import".to_owned());
        assert_eq!(found(named, &[], true), [(0x1050, 3)]);
    }

    #[test]
    fn a_call_of_aarch64() {
        let words = [0x9400_0002_u32, 0xd65f_03c0, 0x1100_0400, 0xd65f_03c0];
        let bytes = words.iter().flat_map(|word| word.to_le_bytes()).collect();
        let image = Image {
            arch: Arch::Aarch64,
            functions: vec![Function { address: CODE, size: 8, name: None }],
            segments: vec![Segment { address: CODE, bytes, executable: true, writable: false }],
            ..Image::default()
        };
        assert_eq!(found(image, &[], false), [(CODE + 8, 8)]);
    }
}
